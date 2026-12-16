//! The Quest Log converts `crate::quest_view::QuestLogState` into the shared
//! `d2r_ui::quest_log_panel::progress::QuestLogClient` and passes confirmed `QuestProgress` to the panel.
//! D2R parity is unconfirmed.
//!
//! Rules:
//! - One client state per game session: it resets when the snapshot drops the quests, when the character or the
//!   difficulty changes, or when the revision goes back (a new world).
//! - The panel's open state is fed first (`open_log(tab)` / `close_log`), then the server's quest messages.
//! - Ordered feed (collide `QuestLogState::events`): every 0x52 / 0x5D / 0x50 / 0x29 / player 0x28 with a `seq`
//!   above the last applied one is applied in arrival order, so several updates in one snapshot (two Den counts, a
//!   0x50 between them, a 0x52 after a 0x5D) keep the server's order. A 0x5D reads the Den word of the last 0x28
//!   before it (the snapshot's record until the feed brought one). A repeated message is applied again.
//!   HOST LIMIT: an open / close edge is applied before the snapshot's events, not between them.
//! - After a history gap, replay only sequenced events, including the latest 0x52 if it had already
//!   left the history. An open log asks for a refresh if the gap extends past the list or may
//!   have lost a count or tomb offset. The per-id summaries cannot establish order across a gap.
//! - Snapshots without an ordered feed retain the summary-only compatibility path.
//! - A 0x5D that arrives while the log is closed is dropped by the client (`QuestLogClient::apply_5d`). Its quest
//!   stays stale, and shows no page, until a new 0x52 or an open-log 0x5D of that quest.
//! - Quest data request: on the log's closed -> open edge the presenter asks once for
//!   [`super::Action::RequestQuestData`] (`take_request`). The game state owner sends client 0x40 (1 byte), one at
//!   a time: a request made while an earlier 0x40 still waits for its 0x52 sends nothing (collide
//!   `QuestViews::request_quest_data`).
//!   - The server answers 0x40 with the 0x28 record, optional 0x50 type 1 values and 0x52 list. Without the request the log
//!     has no record and stays empty.
//!   - Also refresh after an NPC quest message (client 0x31). `quest_text_shown` turns a shown NPC
//!     quest text into [`super::Action::NpcQuestMessage`]; the game state owner writes the 0x31 and then the 0x40
//!     through the same dedup (collide `QuestViews::quest_message`).
//!   - After a new 0x52 that arrives while the log is open, the quest a closed-log 0x5D highlighted on the current
//!     tab is selected (`take_selection`).
//! - NPC quest texts (`npc_texts`, collide `QuestLogState::npc_texts`): the texts the NPC's last 0x27 offered,
//!   each a (menu, string id) row; the string id is the D2R string table `id` (installed `vo.json`, e.g. 64
//!   `A1Q1InitAkara`). Drawing the dialog text, its speech and the menu kinds is UNRESOLVED (ui); when a text has
//!   been shown, `quest_text_shown` asks once for its 0x31.
//! - The game quest flags (0x29, `QuestLogState::game_record`) and the game type (`QuestLogState::multiplayer`, from
//!   the established session mode) are passed to the panel as they are; None stays None.
//! - Unconfirmed inputs stay None:
//!   - the game quest flags until the server sent a 0x29, and the game type while the session mode is unknown;
//!   - whether the player is dead, which only affects the alert; the alert display is UNRESOLVED and not drawn.
//!
//!   Pages that need these inputs stay blank (ui `progress` module note).

use std::sync::Arc;

use d2r_ui::quest_log_panel::progress::{QuestLogClient, QuestProgress, StatusWrite};
use d2r_ui::quest_log_panel::{LogQuest, QuestRecord};
use d2_gs::quest_status::{QuestEventKind, QuestLogStatus, QuestStatusMessage, QuestTextOffer, QuestValues};

use crate::quest_view::QuestLogState;

/// The game session the client state belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    character: String,
    difficulty: u8,
}

#[derive(Default)]
pub struct QuestPresenter {
    session: Option<Session>,
    client: QuestLogClient,
    /// the last snapshot seen (change key and diff base)
    last: Option<Arc<QuestLogState>>,
    /// the player's record in the panel's type
    record: Option<QuestRecord>,
    /// the game's quest flags (0x29) in the panel's type; None until the server sent them
    game: Option<QuestRecord>,
    /// the game type from the established session mode (collide `ClientWorld::multiplayer`); None = unknown
    multiplayer: Option<bool>,
    /// the last feed `seq` applied (0: none)
    applied: u64,
    /// the Den of Evil word of the last 0x28 the feed applied; None until one
    den_word: Option<u16>,
    /// quest record indices whose status was dropped (log closed)
    stale: Vec<u8>,
    log_open: bool,
    /// a quest to select after a 0x52 answered while the log was open
    selection: Option<LogQuest>,
    /// the log opened or lost updates since the last `take_request`: ask for the quest data (client 0x40)
    request: bool,
    /// shown NPC quest texts whose client 0x31 request waits for `take_quest_messages`, in shown order
    messages: Vec<super::Action>,
}

impl QuestPresenter {
    /// Feeds this frame's snapshot quests and the panel's open state and tab (module rules).
    pub fn update(&mut self, quests: Option<&Arc<QuestLogState>>, log_open: bool, tab: usize) {
        let act = u8::try_from(tab).unwrap_or(u8::MAX);
        if log_open != self.log_open {
            self.log_open = log_open;
            if log_open {
                // The highlight is kept for the 0x52 answer (`take_selection`), which the 0x40 asks for.
                let _ = self.client.open_log(act);
                self.request = true;
            } else {
                self.client.close_log();
            }
        }
        let Some(q) = quests else {
            self.reset(log_open, act);
            return;
        };
        if self.last.as_ref().is_some_and(|l| Arc::ptr_eq(l, q)) {
            return;
        }
        let session = Session { character: q.character.clone(), difficulty: q.difficulty };
        if self.session.as_ref() != Some(&session) || self.last.as_ref().is_some_and(|l| q.revision < l.revision) {
            self.reset(log_open, act);
            self.session = Some(session);
        }
        let last = self.last.take();
        let prev = last.as_deref();
        self.record = q.record.as_ref().and_then(|r| QuestRecord::from_bytes(&r.bytes));
        self.game = q.game_record.as_ref().and_then(|r| QuestRecord::from_bytes(&r.bytes));
        self.multiplayer = q.multiplayer;
        let applied = self.applied;
        if let Some(first) = q.first_seq {
            if first > applied + 1 {
                // With a retained 0x28 we cannot know the record preceding it. Otherwise the
                // snapshot's record was current throughout the retained suffix.
                self.den_word = if q.events.iter().any(|e| matches!(e.kind, QuestEventKind::Record28(_))) {
                    None
                } else {
                    self.record.as_ref().and_then(|r| r.word(1))
                };
                // A list immediately before the suffix also covers the entire missing interval.
                let covered = q.events.iter().any(|e| e.seq >= first - 1 && matches!(e.kind, QuestEventKind::Status52(_)));
                if log_open && (!covered || missing_log_values(q)) {
                    self.request = true;
                }
            }
            for e in q.events.iter().filter(|e| e.seq > applied) {
                match &e.kind {
                    QuestEventKind::Status52(status) => self.on_52(status, log_open, act),
                    QuestEventKind::Status5D(m) => {
                        self.on_5d(m, self.den_word);
                    }
                    QuestEventKind::Values50(v) => self.on_50(v),
                    QuestEventKind::Record28(r) => self.den_word = r.word(1),
                    QuestEventKind::GameFlags29(_) => {}
                }
            }
        } else {
            if let Some(status) = q.status.filter(|s| prev.and_then(|p| p.status) != Some(*s)) {
                self.on_52(&status, log_open, act);
            }
            let den_word = self.record.as_ref().and_then(|r| r.word(1));
            for m in changed(&q.messages, prev.map(|p| p.messages.as_slice()), |m: &QuestStatusMessage| m.quest_id) {
                self.on_5d(m, den_word);
            }
            for v in changed(&q.values, prev.map(|p| p.values.as_slice()), |v: &QuestValues| v.quest_id) {
                self.on_50(v);
            }
            self.den_word = den_word;
        }
        self.applied = q.events.last().map_or(self.applied, |e| e.seq);
        self.last = Some(q.clone());
    }

    fn on_52(&mut self, status: &QuestLogStatus, log_open: bool, act: u8) {
        self.client.apply_52(&status.status);
        self.stale.clear();
        // The window consumes one selection after the entire snapshot. A second list
        // still updates statuses, but the first list has already consumed the highlight.
        if log_open && let Some(quest) = self.client.take_highlight(act) {
            self.selection = Some(quest);
        }
    }

    fn on_5d(&mut self, m: &QuestStatusMessage, den_word: Option<u16>) {
        match self.client.apply_5d_status(m.quest_id, m.flags, m.state, m.count, den_word, false) {
            StatusWrite::Deferred(record) if !self.stale.contains(&record) => self.stale.push(record),
            StatusWrite::Written(record) => self.stale.retain(|&r| r != record),
            StatusWrite::Deferred(_) | StatusWrite::Unchanged => {}
        }
    }

    fn on_50(&mut self, v: &QuestValues) {
        let words: [u16; 6] = std::array::from_fn(|i| v.word(i).unwrap_or(0));
        self.client.apply_50(v.quest_id, words);
    }

    fn reset(&mut self, log_open: bool, act: u8) {
        *self = QuestPresenter { log_open, request: self.request, ..QuestPresenter::default() };
        if log_open {
            let _ = self.client.open_log(act);
        }
    }

    /// One quest data request for an open edge or an uncovered gap while open.
    pub fn take_request(&mut self) -> Option<super::Action> {
        std::mem::take(&mut self.request).then_some(super::Action::RequestQuestData)
    }

    /// The quest to select after a 0x52 answered an open log (once).
    pub fn take_selection(&mut self) -> Option<LogQuest> {
        self.selection.take()
    }

    /// True while an unread closed-log 0x5D quest update should display the HUD `!` badge.
    pub fn alert_visible(&self) -> bool {
        self.client.alert_visible()
    }

    /// `(act_index, LogQuest)` of the unread quest update so clicking the HUD `!` alert
    /// opens Quest Log directly to that act and quest tile.
    pub fn alert_target(&self) -> Option<(usize, LogQuest)> {
        self.client.first_highlight().map(|(act, q)| (usize::from(act), q))
    }

    /// Clears the unread Quest Alert badge and pending highlights once viewed.
    pub fn clear_alert(&mut self) {
        self.client.clear_alert();
    }

    /// Feed a synthetic 0x5D while the log is closed to test the HUD alert and its dismissal on navigation.
    pub fn trigger_alert_for_test(&mut self, quest_id: u8) {
        let _ = self.client.apply_5d_status(quest_id, 0, 2, 0, self.den_word, false);
    }

    /// The panel's progress: Some once the player's record (0x28) has arrived.
    pub fn progress(&self) -> Option<QuestProgress<'_>> {
        Some(QuestProgress {
            player: self.record.as_ref()?,
            game: self.game.as_ref(),
            client: &self.client,
            multiplayer: self.multiplayer,
            stale: &self.stale,
        })
    }

    /// The quest texts of the NPC dialog (module rules); None when no 0x27 offers texts.
    pub(super) fn npc_texts(&self) -> Option<&QuestTextOffer> {
        self.last.as_ref()?.npc_texts.as_ref()
    }

    /// NPC quest text `string_id` of `npc` has been shown: queues the request for its client 0x31, once per text of
    /// the current offer, and returns it; None for a text the offer does not list, already answered or already
    /// queued. The game state owner checks it again against the world's offer (collide `QuestTextState::confirm`).
    pub fn quest_text_shown(&mut self, npc: u32, string_id: u16) -> Option<super::Action> {
        let offer = self.npc_texts()?;
        let action = super::Action::NpcQuestMessage { npc, offer: offer.offer, message: string_id };
        let new = offer.unit == npc
            && offer.texts.iter().any(|t| matches!(t.menu, 0 | 2) && t.string_id == string_id)
            && !offer.answered.contains(&string_id);
        (new && !self.messages.contains(&action)).then(|| {
            self.messages.push(action);
            action
        })
    }

    /// The queued NPC quest message requests (client 0x31), in shown order; the window sends them after
    /// `take_request`.
    pub fn take_quest_messages(&mut self) -> Vec<super::Action> {
        std::mem::take(&mut self.messages)
    }
}

/// A 0x52 restores statuses only. A 0x40 can also return type 1 (Den, tomb, Rescue).
/// A retained type 1 replaces all three fields, while type 13 replaces only the tomb.
/// Use summaries only to identify possible losses, never as ordered values.
fn missing_log_values(q: &QuestLogState) -> bool {
    let retained = |id: u16| {
        q.events.iter().any(|e| matches!(&e.kind, QuestEventKind::Values50(v) if v.quest_id == id))
    };
    !retained(1) && q.values.iter().any(|v| match v.quest_id {
        1 => true,
        13 => !retained(13),
        _ => false,
    })
}

/// The entries of `now` that are new or differ from `before` (same key), in `now`'s order.
fn changed<'a, T: PartialEq, K: PartialEq>(now: &'a [T], before: Option<&'a [T]>, key: impl Fn(&T) -> K) -> impl Iterator<Item = &'a T> {
    let before: Vec<&T> = before.map(|b| b.iter().collect()).unwrap_or_default();
    now.iter().filter(move |n| !before.iter().any(|b| key(*b) == key(*n) && **b == **n))
}

#[cfg(test)]
mod tests {
    //! AUTHORED fixtures (the snapshot shape of `crate::quest_view`), no game data.
    use super::*;
    use d2r_ui::quest_log_panel::progress::{DEN_ONE_LEFT, PageText, TOMB_RECORD, TRUE_TOMB_TEXT};
    use d2_gs::quest_record::QuestRecord as WireRecord;
    use d2_gs::quest_status::QuestLogStatus;

    fn wire(words: &[(u8, u16)]) -> WireRecord {
        let mut b = [0u8; 96];
        for &(q, w) in words {
            b[usize::from(q) * 2..usize::from(q) * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }
        WireRecord::from_bytes(&b).unwrap()
    }

    fn status(pairs: &[(usize, u8)]) -> QuestLogStatus {
        let mut s = QuestLogStatus { status: [0; 41] };
        for &(i, v) in pairs {
            s.status[i] = v;
        }
        s
    }

    fn state(record: Option<WireRecord>, st: Option<QuestLogStatus>, messages: Vec<QuestStatusMessage>, values: Vec<QuestValues>, revision: u32) -> Arc<QuestLogState> {
        Arc::new(QuestLogState {
            character: "Sage".into(), difficulty: 0, record, status: st, messages, values,
            game_record: None, events: Vec::new(), first_seq: None, multiplayer: None, npc_texts: None, revision,
        })
    }

    fn msg(quest_id: u8, flags: u8, state: u8, count: u16) -> QuestStatusMessage {
        QuestStatusMessage { quest_id, flags, state, count }
    }

    fn key(p: &QuestPresenter, record: u8) -> Option<&'static str> {
        p.progress().and_then(|g| g.page(record)).and_then(|p| p.key())
    }

    #[test]
    fn progress_needs_the_player_record() {
        let mut p = QuestPresenter::default();
        p.update(None, false, 0);
        assert!(p.progress().is_none());
        p.update(Some(&state(None, Some(status(&[])), vec![], vec![], 1)), false, 0);
        assert!(p.progress().is_none(), "no 0x28 yet");
        p.update(Some(&state(Some(wire(&[])), Some(status(&[])), vec![], vec![], 2)), false, 0);
        assert!(p.progress().is_some());
    }

    fn apply_frame(world: &mut crate::world::ClientWorld, frame: &[u8]) {
        let (event, consumed) = d2_gs::d2gs::decode_world(frame).unwrap().unwrap();
        assert_eq!(consumed, frame.len());
        world.apply(&event);
    }

    fn player_record(world: &mut crate::world::ClientWorld, words: &[(u8, u16)]) {
        let mut frame = vec![0x28, 6, 0, 0, 0, 0, 0];
        frame.extend_from_slice(&wire(words).bytes);
        apply_frame(world, &frame);
    }

    fn quest_values(world: &mut crate::world::ClientWorld, kind: u16, words: [u16; 3]) {
        let mut frame = [0; 15];
        frame[0] = 0x50;
        frame[1..3].copy_from_slice(&kind.to_le_bytes());
        for (pair, word) in frame[3..].chunks_exact_mut(2).zip(words) {
            pair.copy_from_slice(&word.to_le_bytes());
        }
        apply_frame(world, &frame);
    }

    #[test]
    fn all_quest_chains_route_closed_alerts_and_open_updates_to_their_log_records() {
        use crate::quest_view::QuestViews;
        use crate::world::ClientWorld;

        // First chain ID, first player record and number of quests in each act.
        let acts = [(1u8, 1u8, 6u8), (8, 9, 6), (15, 17, 6), (22, 25, 3), (31, 35, 6)];
        let mut index = 0u8;
        for (tab, (first_chain, first_record, count)) in acts.into_iter().enumerate() {
            for offset in 0..count {
                let chain = first_chain + offset;
                let record = first_record + offset;
                let mut world = ClientWorld::new("Sage");
                world.set_difficulty(0);
                player_record(&mut world, &[(7, 1), (15, 1), (23, 1), (26, 1)]);
                let mut views = QuestViews::default();
                let mut p = QuestPresenter::default();
                apply_frame(&mut world, &[0x5D, chain, 0, 2, 0, 0]);
                p.update(views.publish(&world).as_ref(), false, tab);
                assert!(p.alert_visible(), "chain {chain}");
                let (act, target) = p.alert_target().unwrap();
                assert_eq!((act, target.log_index, target.record), (tab, index, record));
                assert_eq!(p.stale, [record]);
                assert_eq!(p.client.status(record), 0);

                let mut list = [0; 42];
                list[0] = 0x52;
                list[1 + usize::from(record)] = 2;
                apply_frame(&mut world, &list);
                apply_frame(&mut world, &[0x5D, chain, 0, 3, 0, 0]);
                p.update(views.publish(&world).as_ref(), true, tab);
                assert_eq!(p.take_selection(), Some(target));
                assert!(!p.alert_visible() && p.stale.is_empty());
                assert_eq!(p.client.status(record), 3);
                if chain != record {
                    assert_eq!(p.client.status(chain), 0);
                }
                index += 1;
            }
        }
        assert_eq!(index, 27);
    }

    #[test]
    fn zoo_monster_values_leave_the_rescue_page_and_count_intact() {
        use d2r_ui::quest_log_panel::progress::{SOLDIERS_LEFT, SOLDIERS_RECORD, THANK_YOU};

        let mut world = crate::world::ClientWorld::new("Sage");
        world.set_difficulty(0);
        let mut views = crate::quest_view::QuestViews::default();
        let mut p = QuestPresenter::default();
        let mut flags = [0; 97];
        flags[0] = 0x29;
        apply_frame(&mut world, &flags);
        player_record(&mut world, &[]);
        quest_values(&mut world, 1, [4, 3, 15]);
        let mut list = [0; 42];
        list[0] = 0x52;
        list[1 + usize::from(SOLDIERS_RECORD)] = 2;
        apply_frame(&mut world, &list);
        let page = |p: &QuestPresenter| p.progress().unwrap().page(SOLDIERS_RECORD).unwrap().text;
        let remaining = |count| PageText::Count { key: Some(SOLDIERS_LEFT), count };
        p.update(views.publish(&world).as_ref(), true, 4);
        assert_eq!(page(&p), remaining(15));

        apply_frame(&mut world, &[0x5D, 32, 0x20, 2, 9, 0]);
        apply_frame(&mut world, &[0x5D, 32, 0, 2, 6, 0]);
        apply_frame(&mut world, &[0x5D, 36, 0, 3, 0, 0]);
        for monster in [0x0201, 0] {
            quest_values(&mut world, 36, [monster, 0, 0]);
            let snapshot = views.publish(&world).unwrap();
            let zoo = snapshot.values.iter().find(|v| v.quest_id == 36).unwrap();
            assert_eq!(zoo.word(0), Some(monster));
            p.update(Some(&snapshot), true, 4);
            assert_eq!(page(&p), remaining(9));
            assert_eq!((p.client.status(36), p.client.status(40)), (2, 3));
        }
        apply_frame(&mut world, &[0x5D, 32, 0x20, 2, 0, 0]);
        p.update(views.publish(&world).as_ref(), true, 4);
        assert_eq!(page(&p), PageText::Key(THANK_YOU));
    }

    #[test]
    fn tomb_only_and_combined_values_follow_wire_order() {
        let mut world = crate::world::ClientWorld::new("Sage");
        world.set_difficulty(0);
        let mut views = crate::quest_view::QuestViews::default();
        let mut p = QuestPresenter::default();
        player_record(&mut world, &[(12, 1)]);
        let mut list = [0; 42];
        list[0] = 0x52;
        list[1 + usize::from(TOMB_RECORD)] = 1;
        apply_frame(&mut world, &list);
        let read = |p: &QuestPresenter| (p.client.den(), p.progress().unwrap().tomb_symbol_frame(TOMB_RECORD), p.client.soldiers());
        quest_values(&mut world, 13, [6, 0, 0]);
        p.update(views.publish(&world).as_ref(), true, 1);
        assert_eq!(read(&p), (None, Some(6), None));
        quest_values(&mut world, 1, [4, 3, 15]);
        quest_values(&mut world, 13, [0, 0, 0]);
        p.update(views.publish(&world).as_ref(), true, 1);
        assert_eq!(read(&p), (Some(4), Some(0), Some(15)));
        quest_values(&mut world, 13, [6, 0, 0]);
        quest_values(&mut world, 1, [2, 5, 9]);
        p.update(views.publish(&world).as_ref(), true, 1);
        assert_eq!(read(&p), (Some(2), Some(5), Some(9)));
    }

    #[test]
    fn meshif_travel_needs_the_tombs_grant_and_act_three_needs_its_own_access_record() {
        use crate::quest_view::QuestViews;
        use crate::wire::npc_rows::{town_rows, travel_level};
        use crate::world::ClientWorld;
        use d2_gs::npc_menu::MenuEntry;

        let mut world = ClientWorld::new("Sage");
        world.set_difficulty(1);
        let mut views = QuestViews::default();
        let mut p = QuestPresenter::default();
        let sail = |w: &ClientWorld| town_rows(210, w.npc_menu_record.as_ref(), false, 1, 0).travel;
        // Chain 13 writes the status of record 14. Type 13 supplies a symbol only.
        player_record(&mut world, &[(7, 1), (12, 1), (13, 1), (14, 2)]);
        apply_frame(&mut world, &[0x5D, 13, 0, 3, 0, 0]);
        quest_values(&mut world, 13, [6, 0, 0]);
        p.update(views.publish(&world).as_ref(), true, 1);
        assert_eq!((p.client.status(14), p.client.tomb_offset()), (3, Some(6)));
        assert_eq!(sail(&world), None);
        assert!(!p.progress().unwrap().act_unlocked(2));

        player_record(&mut world, &[(7, 1), (12, 1), (13, 1), (14, 1)]);
        p.update(views.publish(&world).as_ref(), true, 1);
        assert_eq!(sail(&world), Some(MenuEntry::SailEast));
        assert_eq!(travel_level(210, sail(&world).unwrap()), Some(75));
        assert!(!p.progress().unwrap().act_unlocked(2));
        player_record(&mut world, &[(7, 1), (12, 1), (13, 1), (14, 1), (15, 1)]);
        p.update(views.publish(&world).as_ref(), true, 1);
        assert!(p.progress().unwrap().act_unlocked(2));
    }

    #[test]
    fn quest_rejoin_restores_act_access_only_from_new_confirmations() {
        use crate::quest_view::QuestViews;
        use crate::wire::npc_rows::town_rows;
        use crate::world::ClientWorld;
        use d2_gs::npc_menu::MenuEntry;
        use d2r_ui::quest_log_panel::QuestLogView;

        let east = |w: &ClientWorld| town_rows(155, w.npc_menu_record.as_ref(), true, w.quest_difficulty().unwrap(), 0).travel;
        // Check the tabs from Act I so the current level cannot itself unlock Act II.
        let tab = |p: &QuestPresenter| QuestLogView {
            gated: true, current_act: Some(0), progress: p.progress(), ..Default::default()
        }.clamp_tab(4);
        let mut p = QuestPresenter::default();
        let mut first = ClientWorld::new("Sage");
        first.set_difficulty(0);
        player_record(&mut first, &[(6, 0x1001), (7, 0x2001)]);
        p.update(QuestViews::default().publish(&first).as_ref(), true, 0);
        assert_eq!((east(&first), tab(&p)), (Some(MenuEntry::GoEast), 1));

        let mut joined = ClientWorld::new("Sage");
        joined.set_difficulty(0);
        let mut views = QuestViews::default();
        p.update(views.publish(&joined).as_ref(), false, 0);
        assert!(p.progress().is_none());
        assert_eq!((east(&joined), tab(&p)), (None, 0));
        // Game flags alone grant neither the player's log tab nor forward travel.
        let mut game = vec![0x29];
        game.extend_from_slice(&wire(&[(6, 1), (7, 1)]).bytes);
        apply_frame(&mut joined, &game);
        let flags = views.publish(&joined).unwrap();
        assert_eq!(flags.game_record.as_ref().unwrap().word(7), Some(1));
        p.update(Some(&flags), true, 0);
        assert!(p.progress().is_none());
        assert_eq!((east(&joined), tab(&p)), (None, 0));

        // The NPC record can offer travel, but only the player's record unlocks the tab.
        let mut npc = vec![0x28, 1, 7, 0, 0, 0, 0];
        npc.extend_from_slice(&wire(&[(6, 1), (7, 1)]).bytes);
        apply_frame(&mut joined, &npc);
        p.update(views.publish(&joined).as_ref(), true, 0);
        assert_eq!((east(&joined), tab(&p)), (Some(MenuEntry::GoEast), 0));
        player_record(&mut joined, &[(6, 1), (7, 1)]);
        p.update(views.publish(&joined).as_ref(), true, 0);
        assert_eq!(p.progress().unwrap().player.word(7), Some(1));
        assert_eq!((east(&joined), tab(&p)), (Some(MenuEntry::GoEast), 1));

        joined.set_difficulty(1);
        assert_eq!(east(&joined), None);
        player_record(&mut joined, &[(6, 2), (7, 0x2000)]);
        p.update(views.publish(&joined).as_ref(), true, 0);
        assert_eq!((east(&joined), tab(&p)), (None, 0), "pending reward and goal without grant");
    }

    #[test]
    fn quest_rejoin_den_grant_and_repeat_records_never_credit_skill_points_locally() {
        use crate::quest_view::QuestViews;
        use crate::world::ClientWorld;
        use d2_gs::skill_packets::stat::SKILL_POINTS;
        use d2r_ui::quest_log_panel::progress::Display;

        let points = |w: &ClientWorld| (w.skills.skill_points(), w.hud.attributes.get(&u16::from(SKILL_POINTS)).copied());
        let mut p = QuestPresenter::default();
        let mut views = QuestViews::default();
        let mut first = ClientWorld::new("Sage");
        first.set_difficulty(0);
        apply_frame(&mut first, &[0x1D, SKILL_POINTS, 2]);
        player_record(&mut first, &[(1, 0x8006)]);
        p.update(views.publish(&first).as_ref(), true, 0);
        assert_eq!(p.progress().unwrap().display(1), Display::Active);
        assert_eq!(points(&first), (Some(2), Some(2)));
        player_record(&mut first, &[(1, 0x8001)]);
        p.update(views.publish(&first).as_ref(), true, 0);
        assert_eq!(p.progress().unwrap().display(1), Display::Completed);
        assert_eq!(points(&first), (Some(2), Some(2)), "quest flags cannot award a point");
        apply_frame(&mut first, &[0x1D, SKILL_POINTS, 3]);
        player_record(&mut first, &[(1, 0x8001)]);
        assert_eq!(points(&first), (Some(3), Some(3)));

        let mut joined = ClientWorld::new("Sage");
        joined.set_difficulty(0);
        let mut views = QuestViews::default();
        p.update(views.publish(&joined).as_ref(), false, 0);
        assert!(p.progress().is_none());
        player_record(&mut joined, &[(1, 0x8001)]);
        p.update(views.publish(&joined).as_ref(), true, 0);
        assert_eq!(p.progress().unwrap().display(1), Display::Completed);
        assert_eq!(points(&joined), (None, None), "no balance confirmed in this game");
        apply_frame(&mut joined, &[0x1D, SKILL_POINTS, 3]);
        player_record(&mut joined, &[(1, 0x8001)]);
        assert_eq!(points(&joined), (Some(3), Some(3)));
    }

    /// The game's quest flags (0x29) and the game type reach the page rule. A quest another player
    /// finished in this game (game word bit 13, the player's word clear, status 0) shows the thank-you text only once
    /// both are known; the realm session gives the multi player text. AUTHORED fixture.
    #[test]
    fn game_flags_and_game_type_reach_the_thank_you_page() {
        use d2r_ui::quest_log_panel::progress::{DEN_RECORD, THANK_YOU_MULTI};
        let mut p = QuestPresenter::default();
        let base = state(Some(wire(&[])), Some(status(&[])), vec![], vec![], 1);
        p.update(Some(&base), false, 0);
        assert_eq!(key(&p, DEN_RECORD), None, "no 0x29 yet");
        let with = |game: Option<WireRecord>, multiplayer: Option<bool>, revision: u32| {
            Arc::new(QuestLogState { game_record: game, multiplayer, revision, ..(*base).clone() })
        };
        let game = wire(&[(DEN_RECORD, 1 << 13)]);
        p.update(Some(&with(Some(game.clone()), None, 2)), false, 0);
        assert!(p.progress().is_some_and(|g| g.game.is_some()));
        assert_eq!(key(&p, DEN_RECORD), None, "the game type is still unknown: nothing is guessed");
        p.update(Some(&with(Some(game), Some(true), 3)), false, 0);
        assert_eq!(key(&p, DEN_RECORD), Some(THANK_YOU_MULTI));
    }

    #[test]
    fn a_den_count_cannot_read_a_player_record_from_later_in_the_feed() {
        use d2_gs::quest_status::QuestEvent;

        let mut p = QuestPresenter::default();
        let record = wire(&[(1, 1 << 2)]);
        let base = state(Some(record.clone()), None, vec![], vec![], 2);
        let snapshot = Arc::new(QuestLogState {
            events: vec![
                QuestEvent { seq: 1, kind: QuestEventKind::Status5D(msg(1, 0x20, 3, 4)) },
                QuestEvent { seq: 2, kind: QuestEventKind::Record28(record) },
            ],
            first_seq: Some(1),
            ..(*base).clone()
        });
        p.update(Some(&snapshot), true, 0);
        assert_eq!(p.client.den(), None);
    }

    /// Several quest updates in one snapshot are applied in arrival order from the feed. The Den count
    /// of a 0x50 followed by a 0x5D ends at the 0x5D's count (the per-quest summary would apply the 0x50 last), and
    /// a 0x5D reads the 0x28 that came before it (reward pending after the first count: the second count is
    /// ignored). A gap still retains the ordered suffix. AUTHORED fixture (layouts of collide's feed).
    #[test]
    fn simultaneous_updates_keep_the_arrival_order() {
        use d2_gs::quest_status::QuestEvent;
        let ev = |seq: u64, kind: QuestEventKind| QuestEvent { seq, kind };
        let mut den50 = [0u8; 12];
        den50[0] = 5;
        let values = QuestValues { quest_id: 1, payload: den50 };
        let started = wire(&[(1, 1 << 2)]);
        let pending = wire(&[(1, 1 << 1)]);
        let feed = |events: Vec<QuestEvent>, record: WireRecord, revision: u32| {
            let first_seq = events.first().map(|e| e.seq);
            Arc::new(QuestLogState { events, first_seq, ..(*state(Some(record), Some(status(&[(1, 2)])), vec![], vec![], revision)).clone() })
        };
        let mut p = QuestPresenter::default();
        let one = vec![
            ev(1, QuestEventKind::Record28(started.clone())),
            ev(2, QuestEventKind::Status52(status(&[(1, 2)]))),
            ev(3, QuestEventKind::Values50(values)),
            ev(4, QuestEventKind::Status5D(msg(1, 0x20, 3, 3))),
        ];
        p.update(Some(&feed(one.clone(), started.clone(), 4)), true, 0);
        assert_eq!(p.client.den(), Some(3), "the 0x5D after the 0x50 wins");
        let mut two = one.clone();
        two.push(ev(5, QuestEventKind::Record28(pending.clone())));
        two.push(ev(6, QuestEventKind::Status5D(msg(1, 0x20, 3, 2))));
        p.update(Some(&feed(two, pending.clone(), 6)), true, 0);
        assert_eq!(p.client.den(), Some(3), "the second count came after the reward pending record: ignored");
        assert_eq!(p.applied, 6);
        // A gap (events 7..=9 dropped from the bounded history): the retained list is applied in order.
        let gap = vec![ev(10, QuestEventKind::Status52(status(&[(1, 4)])))];
        let s = feed(gap, pending, 10);
        let s = Arc::new(QuestLogState { status: Some(status(&[(1, 4)])), ..(*s).clone() });
        p.update(Some(&s), true, 0);
        assert_eq!((p.client.status(1), p.applied), (4, 10));
    }

    mod history_gap {
        use super::*;
        use crate::presentation::Action;
        use crate::quest_view::QuestViews;
        use crate::world::ClientWorld;
        use d2_gs::quest_status::QUEST_EVENT_HISTORY;

        fn game() -> ClientWorld {
            let mut world = ClientWorld::new("Sage");
            world.set_difficulty(0);
            player_record(&mut world, &[(1, 4)]);
            world
        }

        fn advance(world: &mut ClientWorld, n: usize) {
            let mut flags = [0; 97];
            flags[0] = 0x29;
            for _ in 0..n {
                apply_frame(world, &flags);
            }
        }

        fn list(world: &mut ClientWorld, cain: u8) {
            let mut frame = [0; 42];
            frame[0] = 0x52;
            frame[1 + 4] = cain;
            apply_frame(world, &frame);
        }

        #[test]
        fn evicted_chain_cannot_override_a_new_list_or_raise_an_alert() {
            let mut world = game();
            apply_frame(&mut world, &[0x5D, 4, 0, 2, 0, 0]);
            advance(&mut world, QUEST_EVENT_HISTORY);
            list(&mut world, 3);
            let mut views = QuestViews::default();
            let snapshot = views.publish(&world).unwrap();
            assert_eq!(snapshot.messages, [msg(4, 0, 2, 0)]);
            for open in [true, false] {
                let mut p = QuestPresenter::default();
                p.update(Some(&snapshot), open, 0);
                assert_eq!(p.client.status(4), 3);
                assert!(p.stale.is_empty() && !p.alert_visible());
                assert_eq!(p.applied, world.quests.last_seq());
            }
            // A later retained write to that chain still wins over the list.
            apply_frame(&mut world, &[0x5D, 4, 0, 4, 0, 0]);
            let mut p = QuestPresenter::default();
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!(p.client.status(4), 4);
        }

        #[test]
        fn two_lists_in_one_snapshot_select_the_highlight_once_and_keep_the_final_status() {
            for last in [2, 3] {
                let mut world = game();
                let mut views = QuestViews::default();
                let mut p = QuestPresenter::default();
                apply_frame(&mut world, &[0x5D, 4, 0, 2, 0, 0]);
                p.update(views.publish(&world).as_ref(), false, 0);
                let target = p.alert_target().unwrap().1;
                p.update(views.publish(&world).as_ref(), true, 0);
                assert_eq!(p.take_request(), Some(Action::RequestQuestData));
                list(&mut world, 2);
                list(&mut world, last);
                p.update(views.publish(&world).as_ref(), true, 0);
                assert_eq!(p.client.status(4), last);
                assert_eq!(p.take_selection(), Some(target));
                assert_eq!(p.take_selection(), None);
                assert_eq!(p.alert_target(), None);
                list(&mut world, 4);
                p.update(views.publish(&world).as_ref(), true, 0);
                assert_eq!((p.client.status(4), p.take_selection(), p.take_request()), (4, None, None));
            }
        }

        #[test]
        fn identical_refresh_clears_a_deferred_page_even_after_eviction() {
            for evicted in [false, true] {
                let mut world = game();
                let mut views = QuestViews::default();
                let mut p = QuestPresenter::default();
                list(&mut world, 3);
                apply_frame(&mut world, &[0x5D, 4, 0, 2, 0, 0]);
                p.update(views.publish(&world).as_ref(), false, 0);
                assert_eq!(p.stale, [4]);
                p.update(views.publish(&world).as_ref(), true, 0);
                assert_eq!(p.take_request(), Some(Action::RequestQuestData));
                if !evicted {
                    advance(&mut world, QUEST_EVENT_HISTORY);
                }
                list(&mut world, 3);
                if evicted {
                    advance(&mut world, QUEST_EVENT_HISTORY);
                }
                let answer = views.publish(&world).unwrap();
                p.update(Some(&answer), true, 0);
                assert!(p.stale.is_empty());
                assert_eq!(p.take_selection().map(|q| q.record), Some(4));
                p.update(Some(&answer), true, 0);
                assert_eq!((p.take_selection(), p.take_request()), (None, None));
            }
        }

        #[test]
        fn exact_history_is_contiguous_and_an_uncovered_gap_requests_once() {
            let mut world = game();
            let mut views = QuestViews::default();
            let mut p = QuestPresenter::default();
            list(&mut world, 2);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!(p.take_request(), Some(Action::RequestQuestData));
            apply_frame(&mut world, &[0x5D, 4, 0, 3, 0, 0]);
            advance(&mut world, QUEST_EVENT_HISTORY - 1);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!((p.client.status(4), p.take_request()), (3, None));
            // An old list must not undo the applied update. The missing chain has no known order.
            apply_frame(&mut world, &[0x5D, 4, 0, 5, 0, 0]);
            advance(&mut world, QUEST_EVENT_HISTORY);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!((p.client.status(4), p.take_request()), (3, Some(Action::RequestQuestData)));
            advance(&mut world, 1);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!(p.take_request(), None);
            list(&mut world, 4);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!(p.client.status(4), 4);

            // A rejoin under the same name and difficulty restarts the sequence.
            world = game();
            list(&mut world, 1);
            let mut views = QuestViews::default();
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!((p.applied, p.client.status(4)), (2, 1));
            world.set_difficulty(1);
            player_record(&mut world, &[]);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!((p.applied, p.client.status(4), p.take_request()), (1, 0, None));
            p.update(None, false, 0);
            assert_eq!(p.applied, 0);
            assert!(p.progress().is_none());
        }

        #[test]
        fn evicted_zoo_value_does_not_request_a_count_refresh() {
            let mut world = game();
            let mut views = QuestViews::default();
            let mut p = QuestPresenter::default();
            p.update(views.publish(&world).as_ref(), true, 4);
            assert_eq!(p.take_request(), Some(Action::RequestQuestData));
            quest_values(&mut world, 36, [0x0201, 0, 0]);
            advance(&mut world, QUEST_EVENT_HISTORY);
            list(&mut world, 2);
            p.update(views.publish(&world).as_ref(), true, 4);
            assert_eq!((p.client.soldiers(), p.take_request()), (None, None));
        }

        #[test]
        fn evicted_non_log_values_do_not_refresh_a_covered_gap() {
            for id in [2, 4, 23, 0x0101, 0x010d] {
                let mut world = game();
                let mut views = QuestViews::default();
                let mut p = QuestPresenter::default();
                p.update(views.publish(&world).as_ref(), true, 0);
                assert_eq!(p.take_request(), Some(Action::RequestQuestData));
                quest_values(&mut world, id, [0; 3]);
                advance(&mut world, QUEST_EVENT_HISTORY);
                list(&mut world, 2);
                p.update(views.publish(&world).as_ref(), true, 0);
                assert_eq!(p.take_request(), None, "evicted type {id}");
                assert_eq!(p.client.status(4), 2);
                assert_eq!(p.client.stone_order(), None);
            }
        }

        #[test]
        fn gap_refresh_distinguishes_combined_counts_from_tomb_only_values() {
            let empty = (None, None, None);
            let tomb = (None, Some(6), None);
            let all = (Some(3), Some(5), Some(12));
            for (lost, kept, refresh, expected) in [
                (13, None, true, empty),
                (13, Some(13), false, tomb),
                (13, Some(1), false, all),
                (1, None, true, empty),
                (1, Some(13), true, tomb),
                (1, Some(1), false, all),
            ] {
                let mut world = game();
                player_record(&mut world, &[(1, 4), (12, 1)]);
                let mut views = QuestViews::default();
                let mut p = QuestPresenter::default();
                p.update(views.publish(&world).as_ref(), true, 1);
                assert_eq!(p.take_request(), Some(Action::RequestQuestData));
                quest_values(&mut world, lost, [4, 0, 0]);
                advance(&mut world, QUEST_EVENT_HISTORY);
                if let Some(id) = kept {
                    quest_values(&mut world, id, if id == 1 { [3, 5, 12] } else { [6, 0, 0] });
                }
                list(&mut world, 2);
                let snapshot = views.publish(&world).unwrap();
                p.update(Some(&snapshot), true, 1);
                assert_eq!(p.take_request(), refresh.then_some(Action::RequestQuestData), "lost {lost}, kept {kept:?}");
                assert_eq!((p.client.den(), p.client.tomb_offset(), p.client.soldiers()), expected);
                p.update(Some(&snapshot), true, 1);
                assert_eq!(p.take_request(), None);
            }
        }

        #[test]
        fn gap_refresh_waits_for_open_and_still_requires_a_covering_list() {
            let mut world = game();
            let mut views = QuestViews::default();
            let mut p = QuestPresenter::default();
            p.update(views.publish(&world).as_ref(), false, 0);
            quest_values(&mut world, 1, [4, 5, 12]);
            advance(&mut world, QUEST_EVENT_HISTORY);
            list(&mut world, 2);
            let closed = views.publish(&world).unwrap();
            p.update(Some(&closed), false, 0);
            assert_eq!(p.take_request(), None);
            p.update(Some(&closed), true, 0);
            assert_eq!(p.take_request(), Some(Action::RequestQuestData));
            assert_eq!(p.client.den(), None);

            // A new count cannot recover a status change lost after that list.
            apply_frame(&mut world, &[0x5D, 4, 0, 3, 0, 0]);
            advance(&mut world, QUEST_EVENT_HISTORY);
            quest_values(&mut world, 1, [3, 5, 12]);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!(p.take_request(), Some(Action::RequestQuestData));
            assert_eq!((p.client.den(), p.client.status(4)), (Some(3), 2));
        }

        #[test]
        fn recovered_counts_use_only_the_preceding_player_record() {
            let mut world = game();
            advance(&mut world, QUEST_EVENT_HISTORY);
            apply_frame(&mut world, &[0x5D, 1, 0x20, 3, 4, 0]);
            player_record(&mut world, &[(1, 4)]);
            let mut views = QuestViews::default();
            let mut p = QuestPresenter::default();
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!(p.client.den(), None);
            // Once no 0x28 remains in the suffix, the current record predates every retained count.
            advance(&mut world, QUEST_EVENT_HISTORY);
            let mut values = [0; 15];
            values[..4].copy_from_slice(&[0x50, 1, 0, 5]);
            apply_frame(&mut world, &values);
            apply_frame(&mut world, &[0x5D, 1, 0x20, 3, 2, 0]);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!(p.client.den(), Some(2));
            assert_eq!(p.take_request(), Some(Action::RequestQuestData));
            // An unsequenced value must not overwrite a newer count, even with a retained list.
            values[3] = 4;
            apply_frame(&mut world, &values);
            advance(&mut world, QUEST_EVENT_HISTORY);
            list(&mut world, 2);
            apply_frame(&mut world, &[0x5D, 1, 0x20, 3, 1, 0]);
            p.update(views.publish(&world).as_ref(), true, 0);
            assert_eq!((p.client.den(), p.take_request()), (Some(1), Some(Action::RequestQuestData)));
        }
    }

    /// A shown text from the current 0x27 offer requests 0x31 once. Use Akara's Den of Evil intro (64) and a dummy GUID.
    #[test]
    fn a_shown_npc_quest_text_asks_for_its_quest_message() {
        use super::super::Action;
        use d2_gs::quest_status::{QuestText, QuestTextOffer};
        let offer = |answered: Vec<u16>| QuestTextOffer { unit_type: 1, unit: 31, offer: 1, texts: vec![QuestText { menu: 0, string_id: 64 }], answered };
        let mut p = QuestPresenter::default();
        assert_eq!(p.quest_text_shown(31, 64), None, "no snapshot");
        let base = state(Some(wire(&[])), None, vec![], vec![], 1);
        p.update(Some(&Arc::new(QuestLogState { npc_texts: Some(offer(vec![])), ..(*base).clone() })), false, 0);
        assert_eq!(p.npc_texts().map(|o| o.texts.len()), Some(1));
        assert_eq!(p.quest_text_shown(31, 64), Some(Action::NpcQuestMessage { npc: 31, offer: 1, message: 64 }));
        assert_eq!((p.quest_text_shown(32, 64), p.quest_text_shown(31, 65)), (None, None), "another NPC, another text");
        assert_eq!(p.quest_text_shown(31, 64), None, "already queued");
        assert_eq!(p.take_quest_messages(), vec![Action::NpcQuestMessage { npc: 31, offer: 1, message: 64 }]);
        assert_eq!(p.take_quest_messages(), vec![], "drained once");
        p.update(Some(&Arc::new(QuestLogState { npc_texts: Some(offer(vec![64])), revision: 2, ..(*base).clone() })), false, 0);
        assert_eq!(p.quest_text_shown(31, 64), None, "already answered");
        assert_eq!(p.take_quest_messages(), vec![]);
    }

    #[test]
    fn den_count_and_closed_log_staleness() {
        let mut p = QuestPresenter::default();
        let rec = Some(wire(&[(1, 1 << 12)]));
        p.update(Some(&state(rec.clone(), Some(status(&[(1, 2)])), vec![], vec![], 1)), true, 0);
        // the Den direct write with the count (log open)
        let s2 = state(rec.clone(), Some(status(&[(1, 2)])), vec![msg(1, 0x20, 4, 3)], vec![], 2);
        p.update(Some(&s2), true, 0);
        let page = p.progress().unwrap().page(1).unwrap();
        assert_eq!(page.text, PageText::Count { key: Some("qstsa1q14"), count: 3 });
        let s3 = state(rec.clone(), Some(status(&[(1, 2)])), vec![msg(1, 0x20, 4, 1)], vec![], 3);
        p.update(Some(&s3), true, 0);
        assert_eq!(key(&p, 1), Some(DEN_ONE_LEFT));
        // log closed: a status change of another quest is dropped, its page hidden; the Den stays shown
        p.update(Some(&s3), false, 0);
        let s4 = state(rec.clone(), Some(status(&[(1, 2)])), vec![msg(1, 0x20, 4, 1), msg(2, 0, 2, 0)], vec![], 4);
        p.update(Some(&s4), false, 0);
        assert_eq!((p.stale.as_slice(), key(&p, 2), key(&p, 1)), ([2u8].as_slice(), None, Some(DEN_ONE_LEFT)));
        // a new 0x52 clears it (answer to 0x40 on open), with the highlight selected
        let s5 = state(rec.clone(), Some(status(&[(1, 4), (2, 2)])), s4.messages.clone(), vec![], 5);
        p.update(Some(&s5), true, 0);
        assert!(p.stale.is_empty());
        assert_eq!(p.take_selection().map(|q| q.record), Some(2));
        assert_eq!(p.take_selection(), None);
    }

    #[test]
    fn effect_only_updates_keep_a_deferred_page_hidden_until_fresh_status() {
        let mut p = QuestPresenter::default();
        let record = Some(wire(&[(1, 1 << 2)]));
        let listed = Some(status(&[(1, 2)]));
        p.update(Some(&state(record.clone(), listed, vec![], vec![], 1)), true, 0);
        assert_eq!(key(&p, 1), Some("qstsa1q12"));
        p.update(Some(&state(record.clone(), listed, vec![msg(1, 0, 5, 0)], vec![], 2)), false, 0);
        for (revision, flags) in [(3, 0x01), (4, 0x02), (5, 0x10)] {
            p.update(Some(&state(record.clone(), listed, vec![msg(1, flags, 5, 0)], vec![], revision)), true, 0);
            assert_eq!(key(&p, 1), None);
        }

        // A direct count write can refresh the Den with the log closed. The 0x5D's nominal quest ID is 2.
        let snapshot = state(record, listed, vec![msg(2, 0x20, 4, 1)], vec![], 6);
        p.update(Some(&snapshot), false, 0);
        p.update(Some(&snapshot), true, 0);
        assert_eq!(key(&p, 1), Some(DEN_ONE_LEFT));
    }

    #[test]
    fn installed_quest_log_draws_the_confirmed_den_transition() {
        use crate::quest_view::QuestViews;
        use crate::world::ClientWorld;
        use d2r_ui::assets::{Assets, Files, GameReader};
        use d2r_ui::draw::{Rect, Tex};
        use d2r_ui::quest_log_panel::{DEFAULT_LANGUAGE, QuestLogLayout, QuestLogPanel, QuestLogView, QuestNames, Variant};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, Ui, UiState};
        use d2_gs::d2gs::decode_world;

        let reader = GameReader::new().expect("the installed game files");
        let names = QuestNames::load(|path| reader.read(path), DEFAULT_LANGUAGE).unwrap();
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut frames = Vec::new();
        let mut player = [0u8; 103];
        player[..2].copy_from_slice(&[0x28, 6]);
        player[9] = 1 << 2;
        frames.push((player.to_vec(), true, None));
        let mut in_den = [0u8; 42];
        in_den[..3].copy_from_slice(&[0x52, 0, 2]);
        frames.push((in_den.to_vec(), true, Some("qstsa1q12")));
        frames.push((vec![0x5D, 1, 0, 5, 0, 0], false, None));
        frames.push((vec![0x5D, 1, 0x01, 5, 0, 0], true, None));
        let mut cleared = [0u8; 42];
        cleared[..3].copy_from_slice(&[0x52, 0, 5]);
        frames.push((cleared.to_vec(), true, Some("qstsa1q15")));

        let layouts = [Variant::Original, Variant::Expansion].map(|v| QuestLogLayout::load(&assets, v).unwrap());
        let mut panels = layouts.each_ref().map(|layout| {
            let mut panel = QuestLogPanel::default();
            assert!(panel.select(layout, 0));
            panel
        });
        let mut world = ClientWorld::new("Sage");
        world.set_difficulty(0);
        let mut views = QuestViews::default();
        let mut presenter = QuestPresenter::default();
        let input = Input::default();
        let mut state = UiState::default();
        for (index, (bytes, open, expected_key)) in frames.into_iter().enumerate() {
            let (event, consumed) = decode_world(&bytes).unwrap().unwrap();
            assert_eq!(consumed, bytes.len());
            world.apply(&event);
            let snapshot = views.publish(&world);
            presenter.update(snapshot.as_ref(), open, 0);
            let progress = presenter.progress().unwrap();
            let page = progress.page(1);
            assert_eq!(page.as_ref().and_then(|p| p.key()), expected_key);
            for (layout, panel) in layouts.iter().zip(&mut panels) {
                panel.set_open(open);
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
                let origin = QuestLogPanel::origin(&ui, layout);
                let rect = layout.long_description.rect;
                let description = Rect::new(origin[0] + ui.px(rect.x), origin[1] + ui.px(rect.y), ui.px(rect.w), ui.px(rect.h));
                if let Some(page) = &page {
                    let text = page.text(&names, &assets).unwrap();
                    assert_eq!(Some(text.as_str()), expected_key.and_then(|key| names.text(key)));
                }
                let view = QuestLogView { progress: Some(progress), ..QuestLogView::default() };
                assert_eq!(panel.draw(&mut ui, layout, &names, &view), None);
                let (drawn, _, _) = ui.finish();
                let has_description = drawn.quads.iter().any(|q| {
                    matches!(q.tex, Tex::Glyphs)
                        && description.contains([q.dst[0] + q.dst[2] * 0.5, q.dst[1] + q.dst[3] * 0.5])
                });
                assert_eq!(has_description, expected_key.is_some(), "frame {index}");
            }
        }
        assert_eq!(presenter.take_selection().map(|q| q.record), Some(1));
    }

    #[test]
    fn each_log_open_asks_once_for_the_quest_data() {
        use super::super::Action;
        let mut p = QuestPresenter::default();
        p.update(None, false, 0);
        assert_eq!(p.take_request(), None, "a closed log asks nothing");
        // opening before any quest state (nothing has answered yet): one request, kept across the session reset
        p.update(None, true, 0);
        assert_eq!(p.take_request(), Some(Action::RequestQuestData));
        assert_eq!(p.take_request(), None);
        // staying open while the 0x28 / 0x52 answer arrives asks nothing more, and the answer fills the log
        p.update(Some(&state(Some(wire(&[])), Some(status(&[])), vec![], vec![], 1)), true, 0);
        assert_eq!((p.take_request(), p.progress().is_some()), (None, true));
        // close and reopen: a new request; the open edge in the same update as a new session keeps it
        p.update(None, false, 0);
        let other = Arc::new(QuestLogState { difficulty: 2, ..(*state(None, None, vec![], vec![], 1)).clone() });
        p.update(Some(&other), true, 0);
        assert_eq!(p.take_request(), Some(Action::RequestQuestData));
        // the client message itself: one byte, 0x40
        let mut frame = Vec::new();
        d2_gs::d2gs::Command::RequestQuestData.write(&mut frame).unwrap();
        assert_eq!(frame, [0x40]);
    }

    #[test]
    fn tomb_offset_from_50_and_reset_per_session() {
        let mut p = QuestPresenter::default();
        let rec = Some(wire(&[(12, 1)]));
        let mut payload = [0u8; 12];
        payload[2] = 5;
        let s1 = state(rec.clone(), Some(status(&[(usize::from(TOMB_RECORD), 1)])), vec![], vec![QuestValues { quest_id: 1, payload }], 2);
        p.update(Some(&s1), true, 1);
        let g = p.progress().unwrap();
        assert_eq!(g.page(TOMB_RECORD).and_then(|p| p.key()), Some(TRUE_TOMB_TEXT));
        assert_eq!(g.tomb_symbol_frame(TOMB_RECORD), Some(5));
        // another difficulty: a new session, nothing of the old one
        let s2 = Arc::new(QuestLogState { difficulty: 1, status: None, values: vec![], ..(*s1).clone() });
        p.update(Some(&s2), true, 1);
        assert_eq!(p.progress().unwrap().tomb_symbol_frame(TOMB_RECORD), None);
        p.update(None, true, 1);
        assert!(p.progress().is_none());
    }
}
