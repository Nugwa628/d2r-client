//! Native offline creation. The installed binding and the worker's single-use
//! permission must agree. Only a tagged, complete roster can finish a request.
use super::warlock_create::{Context, Identity, max_class_for_edition};
use super::warlock_create_flow::{CreateNew, Flow, Step};
use super::{
    CharacterRow, Cmd, CommittedReturn, Frontend, GameKey, Layouts, Modal, ReturnFence, ReturnTo, RosterTab, Screen,
    TextKey, Ui, worker,
};
use crate::warlock_writer::supports_profile;
use d2_gs::d2r::Profile;
use d2_save::d2r::game_version;
use std::collections::HashSet;

const CLASS: u8 = 7;

struct Pending {
    profile: Profile,
    generation: u64,
    name: String,
    class: u8,
    edition: u8,
}

#[derive(Default)]
pub(super) struct State {
    installed: Option<Profile>,
    highest: Option<u64>,
    token: Option<u64>,
    after_return: Option<(GameKey, u64)>,
    form: Option<Flow>,
    refreshing: Option<u64>,
    pending: Option<Pending>,
    submitted_enter: bool,
}

impl State {
    pub(super) fn bound(profile: Profile) -> Self {
        Self {
            installed: supports_profile(profile).then_some(profile),
            ..Self::default()
        }
    }

    pub(super) fn disconnected(&self) -> Self {
        Self {
            highest: self.highest,
            ..Self::default()
        }
    }

    pub(super) fn open(&self) -> bool {
        self.form.is_some()
    }

    pub(super) fn has_token(&self) -> bool {
        self.token.is_some()
    }

    pub(super) fn is_bound(&self) -> bool {
        self.installed.is_some()
    }

    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some() || self.refreshing.is_some()
    }

    // A held submit key must not turn into Play after a fast local save.
    pub(super) fn ignore_enter(&mut self, repeat: bool) -> bool {
        if !repeat {
            self.submitted_enter = self.open();
        }
        repeat && self.submitted_enter
    }
}

impl CreateNew for State {
    fn verified_writer_profile(&self) -> Option<Profile> {
        self.token?;
        self.installed
    }

    fn supports_no_replace(&self) -> bool {
        self.token.is_some() && !self.waiting()
    }

    fn try_enqueue_new(&mut self, identity: Identity<'_>) -> bool {
        let valid_class = max_class_for_edition(identity.profile, identity.edition).is_some_and(|max| identity.class <= max);
        if !self.supports_no_replace()
            || self.verified_writer_profile() != Some(identity.profile)
            || !valid_class
            || crate::warlock_writer::check_new_name(identity.name.as_bytes(), &[]).is_err()
        {
            return false;
        }
        let Some(generation) = self.token.take() else {
            return false;
        };
        self.pending = Some(Pending {
            profile: identity.profile,
            generation,
            name: identity.name.to_owned(),
            class: identity.class,
            edition: identity.edition,
        });
        true
    }
}

impl Cmd {
    pub(super) fn is_warlock(&self) -> bool {
        matches!(self, Self::CreateWarlock { .. } | Self::RefreshWarlocks { .. })
    }
}

impl Frontend {
    fn offline_warlock(&self) -> bool {
        self.warlock.installed.is_some()
            && self.select.tcpip.is_some()
            && self.select.roster() == RosterTab::Offline
            && self.login.is_none()
            && !self.exit
    }

    fn warlock_idle(&self) -> bool {
        self.offline_warlock()
            && !self.busy
            && !self.warlock.waiting()
            && !self.return_fence.in_use()
            && !self.stage_entry_blocked
            && !self.select.modal_open()
            && self.private_play.is_none()
            && self.joined.is_none()
            && self.tcpip_join.is_none()
            && self.notice.is_none()
            && self.queue.is_none()
            && self.join_wait.is_none()
            && self.rows.iter().map(|(row, _)| row).eq(&self.offline_rows)
    }

    fn leave_warlock_form(&mut self) {
        self.warlock.form = None;
        self.create.class = None;
        if self.screen == Screen::Create {
            self.screen = Screen::Select;
        }
    }

    pub(super) fn invalidate_warlock(&mut self) {
        if self.warlock.open() {
            self.leave_warlock_form();
        }
        self.warlock.token = None;
        self.warlock.after_return = None;
        if self.warlock.waiting() {
            self.warlock.pending = None;
            self.warlock.refreshing = None;
            self.busy = false;
            self.outbox.retain(|cmd| !cmd.is_warlock());
        }
        self.sync_tcpip_buttons();
    }

    pub(super) fn detach_warlock(&mut self) {
        self.invalidate_warlock();
        self.warlock = self.warlock.disconnected();
    }

    // A raw channel loss has no Closed message. Route it through the same
    // terminal path, after draining queued replies, only for this native worker.
    pub(super) fn offline_worker_lost(&self) -> Option<super::Reply> {
        (self.screen != Screen::Closed && self.offline_warlock() && !self.return_fence.in_use()).then(|| {
            super::Reply::Closed(
                "The offline worker stopped. Reopen the character list to check saved characters.".into(),
                worker::CloseCause::Other,
            )
        })
    }

    pub(super) fn next_worker_reply(&mut self, worker: &worker::Worker) -> Option<super::Reply> {
        use std::sync::mpsc::TryRecvError;
        match worker.replies.try_recv() {
            Ok(reply) => Some(reply),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.cancel_stage_choice();
                self.offline_worker_lost()
            }
        }
    }

    pub(super) fn refresh_warlocks(&mut self) -> bool {
        let Some(generation) = self.warlock.highest else {
            return false;
        };
        if self.screen != Screen::Select || self.warlock.open() || !self.warlock_idle() || !self.outbox.is_empty() {
            return false;
        }
        self.warlock.token = None;
        self.warlock.refreshing = Some(generation);
        self.send(Cmd::RefreshWarlocks { generation });
        true
    }

    pub(super) fn warlock_refreshed(
        &mut self,
        generation: u64,
        next: Option<u64>,
        result: Result<worker::WarlockRoster, String>,
    ) {
        if self.warlock.refreshing != Some(generation) {
            return;
        }
        self.warlock.refreshing = None;
        self.busy = false;
        if self.warlock.highest != Some(generation) {
            return;
        }
        let Some(next) = next.filter(|&id| id > generation) else {
            return;
        };
        self.warlock.highest = Some(next);
        if self.screen != Screen::Select || self.warlock.open() || !self.warlock_idle() {
            return;
        }
        let roster = match result {
            Err(reason) => {
                self.notice = Some(Modal::message(reason));
                return;
            }
            Ok(roster) => roster,
        };
        if Some(roster.profile) != self.warlock.installed || !consistent_rows(&roster.rows, &roster.looks) {
            self.notice = Some(Modal::message("Could not verify the refreshed offline roster."));
            return;
        }
        // Never select by the old position or promote a failed creation to success.
        self.select.selected = self.select.selected.and_then(|index| {
            let (old, _) = self.rows.get(index)?;
            roster
                .rows
                .iter()
                .position(|(row, _)| row.name == old.name && row.class == old.class)
        });
        self.chosen = None;
        self.offline_rows = roster.rows.iter().map(|(row, _)| row.clone()).collect();
        self.rows = roster.rows;
        self.looks = roster.looks;
        self.warlock.token = Some(next);
        self.sync_tcpip_buttons();
    }

    pub(super) fn warlock_ready(&mut self, generation: u64, profile: Option<Profile>) {
        if self.warlock.highest.is_some_and(|last| generation <= last) {
            return;
        }
        self.warlock.highest = Some(generation);
        // A superseded request still in the local outbox has no worker
        // reply coming. A dispatched request stays busy until its own reply.
        if self.warlock.open() || self.outbox.iter().any(Cmd::is_warlock) {
            self.invalidate_warlock();
        }
        self.warlock.token = None;
        self.warlock.after_return = None;
        if profile != self.warlock.installed || !self.offline_warlock() {
            return;
        }
        match &self.return_fence {
            ReturnFence::Idle if matches!(self.screen, Screen::Connecting | Screen::Select) => {
                self.warlock.token = Some(generation);
            }
            // GameReturned and its offer can share a drain. Stage only against
            // an accepted acknowledgement, never a game still awaiting one.
            ReturnFence::Returning {
                key,
                acknowledgement: Some(_),
            } if key.destination == ReturnTo::CharacterSelect => {
                self.warlock.after_return = Some((*key, generation));
            }
            _ => {}
        }
        self.sync_tcpip_buttons();
    }

    pub(super) fn commit_warlock_return(&mut self, committed: &CommittedReturn) {
        let Some((key, generation)) = self.warlock.after_return.take() else {
            return;
        };
        if committed.key() == (key.generation, key.destination)
            && self.warlock.highest == Some(generation)
            && self.offline_warlock()
            && self.screen == Screen::Select
            && !self.return_fence.in_use()
        {
            self.warlock.token = Some(generation);
            self.sync_tcpip_buttons();
        }
    }

    pub(super) fn draw_warlock_entry(&mut self, ui: &mut Ui<'_>, layouts: &Layouts) {
        if self.warlock.token.is_none() || !self.warlock_idle() {
            return;
        }
        let mut form = Flow::default();
        let assets = ui.assets;
        let ctx = Context {
            native: self.warlock.installed,
            select: &self.select,
            busy: false,
            rows: &self.offline_rows,
            strings: &assets.strings,
        };
        if form.draw_entry(ui, layouts, &ctx, Some(&self.warlock)) {
            self.create.class = None;
            self.warlock.form = Some(form);
            self.screen = Screen::Create;
        }
    }

    pub(super) fn draw_warlock_form(&mut self, ui: &mut Ui<'_>, layouts: &Layouts, keys: &[TextKey]) {
        let Some(mut form) = self.warlock.form.take() else {
            self.leave_warlock_form();
            return;
        };
        let assets = ui.assets;
        let ctx = Context {
            native: self.warlock.installed,
            select: &self.select,
            busy: !self.warlock_idle(),
            rows: &self.offline_rows,
            strings: &assets.strings,
        };
        match form.draw_form(ui, layouts, &ctx, Some(&mut self.warlock), keys) {
            Step::Editing(class) => {
                self.create.class = class;
                self.warlock.form = Some(form);
            }
            Step::Back | Step::Refused => self.leave_warlock_form(),
            Step::Queued => {
                self.leave_warlock_form();
                let Some(request) = &self.warlock.pending else { return };
                self.send(Cmd::CreateWarlock {
                    generation: request.generation,
                    profile: request.profile,
                    name: request.name.clone(),
                    class: request.class,
                    edition: request.edition,
                });
            }
        }
    }

    /// Test-driver helper: enqueue a new offline Warlock through the same local writer path
    /// as the creation form, without bypassing profile or roster checks.
    pub(super) fn try_auto_create_warlock(&mut self, name: &str) -> Result<bool, String> {
        if !self.warlock_idle() || self.warlock.token.is_none() {
            return Ok(false);
        }
        let Some(profile) = self.warlock.installed else {
            return Err("native Warlock writer profile is not bound".into());
        };
        let identity = Identity {
            profile,
            name,
            class: CLASS,
            edition: game_version::WARLOCK,
        };
        if !self.warlock.try_enqueue_new(identity) {
            return Err(format!("offline Warlock creation refused for {name:?}"));
        }
        let Some(request) = &self.warlock.pending else {
            return Ok(false);
        };
        self.busy = true;
        self.send(Cmd::CreateWarlock {
            generation: request.generation,
            profile: request.profile,
            name: request.name.clone(),
            class: CLASS,
            edition: game_version::WARLOCK,
        });
        Ok(true)
    }

    pub(super) fn warlock_created(&mut self, generation: u64, result: Result<worker::CreatedWarlock, String>) {
        let Some(request) = self.warlock.pending.take_if(|request| request.generation == generation) else {
            return;
        };
        self.busy = false;
        if self.warlock.highest != Some(generation)
            || self.screen != Screen::Select
            || self.warlock.open()
            || !self.warlock_idle()
        {
            return;
        }
        let created = match result {
            Err(reason) => {
                self.notice = Some(Modal::message(format!(
                    "{reason} Close this message and press F5 to refresh."
                )));
                return;
            }
            Ok(created) => created,
        };
        let Some(index) = verified_selection(&created, &request.name, request.class, request.edition, &self.rows) else {
            self.notice = Some(Modal::message(
                "Could not verify the new character in the offline roster. Close this message and press F5 to refresh.",
            ));
            return;
        };
        self.offline_rows = created.rows.iter().map(|(row, _)| row.clone()).collect();
        self.rows = created.rows;
        self.looks = created.looks;
        self.chosen = None;
        self.select.selected = Some(index);
        self.sync_tcpip_buttons();
    }
}

fn consistent_rows(rows: &[(CharacterRow, u8)], looks: &[worker::Look]) -> bool {
    let mut names = HashSet::new();
    rows.len() == looks.len()
        && rows.iter().zip(looks).all(|((row, _), look)| {
            row.name == look.name && row.class == look.class && names.insert(row.name.to_lowercase())
        })
}

fn verified_selection(
    created: &worker::CreatedWarlock,
    draft: &str,
    class: u8,
    edition: u8,
    previous: &[(CharacterRow, u8)],
) -> Option<usize> {
    if created.name != draft || !consistent_rows(&created.rows, &created.looks) {
        return None;
    }
    let expected_expansion = edition != game_version::CLASSIC;
    let mut selected = None;
    for (index, (row, difficulty)) in created.rows.iter().enumerate() {
        if row.name == draft {
            if row.class != class
                || row.level != 1
                || row.expansion != expected_expansion
                || row.hardcore
                || row.dead
                || row.ladder
                || *difficulty != 0
            {
                return None;
            }
            selected = Some(index);
        }
    }
    // The local worker reconciles a single addition. Never let a partial
    // refresh remove, reorder or replace an existing row.
    let index = selected?;
    created.rows[..index]
        .iter()
        .chain(&created.rows[index + 1..])
        .eq(previous)
        .then_some(index)
}

#[cfg(test)]
mod tests {
    use super::super::{CreateEvent, GameGeneration, GameTicket, JoinedGame, NewCharacter, Reply, SelectEvent};
    use super::*;
    use d2_gs::d2r::ALL_CAPABILITIES;

    const PROFILE: Profile = Profile::new(93847, ALL_CAPABILITIES);
    const DRAFT: &str = "Ash_Veil";

    fn row(name: &str, class: u8) -> (CharacterRow, u8) {
        (
            CharacterRow {
                name: name.into(),
                class,
                level: 1,
                expansion: true,
                ..Default::default()
            },
            0,
        )
    }

    fn look(name: &str, class: u8) -> worker::Look {
        worker::Look {
            name: name.into(),
            class,
            appearance: [0xff; 11],
            colors: [0xff; 11],
            worn: Vec::new(),
            native_terror: None,
            confirmed_act: None,
        }
    }

    fn created() -> worker::CreatedWarlock {
        worker::CreatedWarlock {
            name: DRAFT.into(),
            rows: vec![row("Amber", 1), row(DRAFT, CLASS)],
            looks: vec![look("Amber", 1), look(DRAFT, CLASS)],
        }
    }

    fn native() -> Frontend {
        let mut f = Frontend::tcpip(false, 4000);
        f.warlock = State::bound(PROFILE);
        f.reply(Reply::Looks(vec![look("Amber", 1)]));
        f.reply(Reply::Characters(vec![row("Amber", 1)]));
        f.select.selected = Some(0);
        f
    }

    fn ready(f: &mut Frontend, generation: u64, profile: Option<Profile>) {
        f.reply(Reply::WarlockReady { generation, profile });
    }

    fn draft() -> Identity<'static> {
        Identity {
            profile: PROFILE,
            name: DRAFT,
            class: CLASS,
            edition: 3,
        }
    }

    fn pending() -> Frontend {
        let mut f = native();
        ready(&mut f, 8, Some(PROFILE));
        assert!(f.warlock.try_enqueue_new(draft()));
        f.busy = true;
        assert!(!f.warlock.try_enqueue_new(draft()));
        f
    }

    fn unchanged(f: &Frontend) {
        assert_eq!(f.rows, [row("Amber", 1)]);
        assert_eq!(f.offline_rows, [row("Amber", 1).0]);
        assert_eq!(f.looks.len(), 1);
        assert_eq!(f.select_stage_input(), Some(("Amber", None)));
        assert_eq!(f.select.selected, Some(0));
        assert!(f.private_play.is_none() && f.outbox.is_empty());
    }

    #[test]
    fn invalid_direct_identity_cannot_spend_the_worker_offer() {
        let mut f = native();
        ready(&mut f, 8, Some(PROFILE));
        for name in ["CoN", "AUX.Ash", "nUl", "PRN.A", "COM1", "LPT\u{b3}", "H\u{e9}ro"] {
            assert!(!f.warlock.try_enqueue_new(Identity { name, ..draft() }));
            assert_eq!(f.warlock.token, Some(8));
            assert!(!f.warlock.waiting());
        }
        assert!(f.warlock.try_enqueue_new(Identity {
            name: "Ash.CoN",
            ..draft()
        }));
        let pending = f.warlock.pending.as_ref().unwrap();
        assert_eq!((pending.generation, pending.name.as_str()), (8, "Ash.CoN"));
        assert_eq!(f.warlock.token, None);
    }

    #[test]
    fn only_a_bound_local_worker_can_offer_the_exact_starter() {
        let unsupported = Profile {
            build: 95033,
            ..PROFILE
        };
        let mut realm = Frontend::default();
        realm.reply(Reply::Characters(Vec::new()));
        ready(&mut realm, 1, Some(PROFILE));
        assert_eq!(realm.warlock.token, None);
        realm.on_select(SelectEvent::Create);
        assert_eq!(realm.screen, Screen::Create);
        let create = || {
            CreateEvent::Create(NewCharacter {
                name: "Amber".into(),
                class: 1,
                hardcore: false,
                ladder: false,
                expansion: true,
                rotw: false,
            })
        };
        realm.on_create(create());
        assert!(matches!(realm.outbox.as_slice(), [Cmd::CreateCharacter(_)]));

        let mut f = Frontend::tcpip(false, 4000);
        f.reply(Reply::Characters(Vec::new()));
        ready(&mut f, 1, Some(PROFILE));
        assert_eq!(f.warlock.token, None);
        assert!(!f.warlock.try_enqueue_new(draft()));
        f.warlock = State::bound(unsupported);
        ready(&mut f, 2, Some(PROFILE));
        assert_eq!(f.warlock.token, None);
        f.warlock = State::bound(PROFILE);
        ready(&mut f, 3, Some(unsupported));
        ready(&mut f, 3, Some(PROFILE));
        ready(&mut f, 2, Some(PROFILE));
        assert_eq!(f.warlock.token, None);
        ready(&mut f, 4, Some(PROFILE));
        for id in [
            Identity { class: 8, ..draft() },
            Identity { edition: 2, ..draft() },
            Identity { class: 5, edition: 1, ..draft() },
            Identity { edition: 0, ..draft() },
            Identity { edition: 4, ..draft() },
            Identity {
                profile: unsupported,
                ..draft()
            },
        ] {
            assert!(!f.warlock.try_enqueue_new(id));
        }
        assert_eq!(f.warlock.token, Some(4));
    }

    #[test]
    fn only_pending_result_commits_a_complete_roster_once_without_play() {
        let mut f = pending();
        f.reply(Reply::WarlockCreated {
            generation: 7,
            result: Ok(created()),
        });
        f.reply(Reply::WarlockCreated {
            generation: 9,
            result: Err("stale".into()),
        });
        f.reply(Reply::Looks(Vec::new()));
        f.reply(Reply::Characters(Vec::new()));
        assert!(f.busy && f.notice.is_none());
        unchanged(&f);
        f.reply(Reply::WarlockCreated {
            generation: 8,
            result: Ok(created()),
        });
        assert!(!f.busy && !f.warlock.waiting());
        assert_eq!(f.rows, created().rows);
        assert_eq!(f.offline_rows, [row("Amber", 1).0, row(DRAFT, CLASS).0]);
        assert_eq!(f.select.selected, Some(1));
        assert_eq!(f.select_stage_input(), Some((DRAFT, None)));
        assert_eq!(f.screen, Screen::Select);
        assert!(f.private_play.is_none() && f.outbox.is_empty());
        f.reply(Reply::WarlockCreated {
            generation: 8,
            result: Err("late".into()),
        });
        assert!(f.notice.is_none());
        ready(&mut f, 8, Some(PROFILE));
        assert_eq!(f.warlock.token, None);
        ready(&mut f, 9, Some(PROFILE));
        assert_eq!(f.warlock.token, Some(9));
    }

    #[test]
    fn duplicate_torn_or_mismatched_results_never_replace_the_roster() {
        for reason in ["duplicate character", "save roots changed"] {
            let mut f = pending();
            f.reply(Reply::WarlockCreated {
                generation: 8,
                result: Err(reason.into()),
            });
            assert!(!f.busy && f.notice.is_some());
            ready(&mut f, 8, Some(PROFILE));
            assert_eq!(f.warlock.token, None);
            unchanged(&f);
        }
        for corrupt in 0..7 {
            let mut f = pending();
            let mut saved = created();
            match corrupt {
                0 => saved.name = DRAFT.to_lowercase(),
                1 => saved.looks.clear(),
                2 => saved.looks.swap(0, 1),
                3 => {
                    saved.rows.push(row("ash_veil", CLASS));
                    saved.looks.push(look("ash_veil", CLASS));
                }
                4 => {
                    saved.rows[1].0.class = 6;
                    saved.looks[1].class = 6;
                }
                5 => saved.rows[1].0.level = 2,
                _ => {
                    saved.rows.remove(0);
                    saved.looks.remove(0);
                }
            }
            f.reply(Reply::WarlockCreated {
                generation: 8,
                result: Ok(saved),
            });
            assert!(!f.busy && f.notice.is_some());
            unchanged(&f);
        }
    }

    fn refresh_reply(generation: u64, next: u64) -> Reply {
        Reply::WarlockRefreshed {
            generation,
            next: Some(next),
            result: Ok(worker::WarlockRoster {
                profile: PROFILE,
                rows: vec![row("Abe", 3), row("Amber", 1)],
                looks: vec![look("Abe", 3), look("Amber", 1)],
            }),
        }
    }

    #[test]
    fn offers_refresh_and_submission_must_match_the_bound_build() {
        for (build, other) in [(93847, 95032), (95032, 93847)] {
            let profile = Profile::new(build, ALL_CAPABILITIES);
            let wrong = Profile::new(other, ALL_CAPABILITIES);
            let mut f = native();
            f.warlock = State::bound(profile);
            ready(&mut f, 1, Some(wrong));
            assert_eq!(f.warlock.token, None);
            ready(&mut f, 2, Some(profile));
            assert_eq!(f.warlock.token, Some(2));
            assert!(!f.warlock.try_enqueue_new(Identity { profile: wrong, ..draft() }));
            for (id, received) in [(2, wrong), (3, profile)] {
                assert!(f.refresh_warlocks());
                assert!(matches!(f.outbox.pop(), Some(Cmd::RefreshWarlocks { generation }) if generation == id));
                let mut reply = refresh_reply(id, id + 1);
                let Reply::WarlockRefreshed {
                    result: Ok(roster), ..
                } = &mut reply else {
                    unreachable!()
                };
                roster.profile = received;
                f.reply(reply);
                if received != profile {
                    unchanged(&f);
                    assert!(f.warlock.token.is_none() && f.notice.is_some());
                    f.notice = None;
                }
            }
            assert_eq!(f.warlock.token, Some(4));
            assert_eq!(f.select.selected, Some(1));
            assert!(f.warlock.try_enqueue_new(Identity { profile, ..draft() }));
            assert_eq!(f.warlock.pending.as_ref().unwrap().profile, profile);
        }
    }

    #[test]
    fn disabled_generation_rescans_once_without_replaying_creation() {
        let mut f = pending();
        f.reply(Reply::WarlockCreated {
            generation: 8,
            result: Err("changed".into()),
        });
        ready(&mut f, 9, None);
        assert!(!f.refresh_warlocks(), "the notice owns input");
        f.notice = None;
        assert!(f.refresh_warlocks());
        assert!(!f.refresh_warlocks() && f.busy && f.warlock.waiting());
        assert!(matches!(f.outbox.pop(), Some(Cmd::RefreshWarlocks { generation: 9 })));
        f.reply(Reply::Looks(vec![]));
        f.reply(Reply::Characters(vec![]));
        f.reply(refresh_reply(8, 10));
        f.reply(Reply::WarlockCreated {
            generation: 8,
            result: Ok(created()),
        });
        assert!(f.busy && f.warlock.waiting());
        unchanged(&f);
        f.reply(refresh_reply(9, 10));
        assert_eq!(f.select.selected, Some(1));
        assert_eq!(f.select_stage_input(), Some(("Amber", None)));
        assert_eq!(f.warlock.token, Some(10));
        assert!(f.warlock_idle() && f.outbox.is_empty());
        f.reply(refresh_reply(9, 11));
        assert_eq!(f.warlock.highest, Some(10));
        assert!(f.warlock.try_enqueue_new(draft()));
        assert!(!f.refresh_warlocks());
    }

    #[test]
    fn failed_duplicate_or_superseded_refresh_cannot_grant_creation() {
        for case in 0..4 {
            let mut f = native();
            ready(&mut f, 8, Some(PROFILE));
            assert!(f.refresh_warlocks());
            assert!(f.warlock.token.is_none());
            f.outbox.clear();
            let mut r = refresh_reply(8, 9);
            let Reply::WarlockRefreshed { result, .. } = &mut r else {
                unreachable!()
            };
            match case {
                0 => *result = Err("unavailable".into()),
                1 => {
                    let roster = result.as_mut().unwrap();
                    roster.rows.push(row("AMBER", 2));
                    roster.looks.push(look("AMBER", 2));
                }
                2 => result.as_mut().unwrap().looks.clear(),
                _ => ready(&mut f, 10, None),
            }
            f.reply(r);
            unchanged(&f);
            assert!(!f.busy && !f.warlock.waiting() && f.warlock.token.is_none());
            assert!(f.notice.is_some() || case == 3);
            f.notice = None;
            assert!(f.refresh_warlocks());
            ready(&mut f, 11, None);
            assert!(!f.busy && !f.warlock.waiting() && f.outbox.is_empty());
        }
        let mut f = Frontend::tcpip(false, 4000);
        f.reply(Reply::Characters(vec![]));
        ready(&mut f, 1, None);
        assert!(!f.refresh_warlocks());
    }

    #[test]
    fn worker_loss_drains_first_and_ends_pending_creation_or_refresh() {
        use std::sync::mpsc;
        let (commands, receiver) = mpsc::channel();
        let (sender, replies) = mpsc::channel();
        let worker = worker::Worker {
            commands,
            replies,
            thread: None,
        };
        let mut f = pending();
        assert!(f.next_worker_reply(&worker).is_none());
        assert!(f.busy);
        sender.send(Reply::Status("queued".into())).unwrap();
        drop(sender);
        let queued = f.next_worker_reply(&worker).unwrap();
        f.reply(queued);
        assert_eq!(f.status, "queued");
        let closed = f.next_worker_reply(&worker).unwrap();
        f.reply(closed);
        assert_eq!(f.screen, Screen::Closed);
        assert!(!f.busy && !f.warlock.waiting() && f.next_worker_reply(&worker).is_none());
        assert!(Frontend::tcpip(false, 4000).next_worker_reply(&worker).is_none());
        assert!(Frontend::default().next_worker_reply(&worker).is_none());

        let mut f = native();
        ready(&mut f, 8, None);
        assert!(f.refresh_warlocks());
        drop(receiver);
        let cmd = f.outbox.pop().unwrap();
        assert!(cmd.is_warlock() && worker.commands.send(cmd).is_err());
        let lost = f.offline_worker_lost().unwrap();
        f.reply(lost);
        f.reply(refresh_reply(8, 9));
        assert_eq!(f.screen, Screen::Closed);
        assert!(!f.busy && !f.warlock.waiting() && f.outbox.is_empty());
    }

    #[test]
    fn profile_loss_and_replacement_fence_late_results_and_readiness() {
        let mut f = pending();
        ready(&mut f, 9, None);
        ready(&mut f, 8, Some(PROFILE));
        assert!(f.busy && f.warlock.token.is_none());
        f.reply(Reply::WarlockCreated {
            generation: 8,
            result: Ok(created()),
        });
        assert!(!f.busy);
        unchanged(&f);

        let mut f = pending();
        f.outbox.push(Cmd::CreateWarlock {
            generation: 8,
            profile: PROFILE,
            name: DRAFT.into(),
            class: CLASS,
            edition: 3,
        });
        ready(&mut f, 9, None);
        assert!(!f.busy && !f.warlock.waiting());
        unchanged(&f);

        let mut f = pending();
        f.detach_warlock();
        f.reply(Reply::WarlockCreated {
            generation: 8,
            result: Ok(created()),
        });
        ready(&mut f, 8, Some(PROFILE));
        assert_eq!(f.warlock.highest, Some(8));
        assert!(!f.busy && f.warlock.installed.is_none() && f.warlock.token.is_none());
        unchanged(&f);

        let mut f = pending();
        f.tcpip_join = Some((super::super::JoinPanel::new(""), "Amber".into()));
        f.reply(Reply::WarlockCreated {
            generation: 8,
            result: Ok(created()),
        });
        assert!(!f.busy);
        unchanged(&f);
    }

    #[test]
    fn joined_invalidates_and_same_batch_return_waits_for_commit() {
        let mut f = native();
        ready(&mut f, 8, Some(PROFILE));
        let generation = GameGeneration::fixture(5);
        let destination = ReturnTo::CharacterSelect;
        f.reply(Reply::Joined(JoinedGame {
            generation,
            destination,
            timing: None,
            ticket: GameTicket {
                address: std::net::Ipv4Addr::LOCALHOST,
                port: 4000,
                game_hash: 1,
                game_token: 2,
                game_name: String::new(),
                character: Some(("Amber".into(), 1)),
            },
            #[cfg(d2r_world_host)]
            direct_named_join: false,
        }));
        assert_eq!(f.warlock.token, None);
        assert!(!f.refresh_warlocks() && f.offline_worker_lost().is_none());
        f.game_ended(generation, true);
        ready(&mut f, 8, Some(PROFILE));
        assert_eq!(f.warlock.token, None);
        f.reply(Reply::GameReturned(worker::ReturnedGame::fixture(
            GameGeneration::fixture(6),
            destination,
            Vec::new(),
            Vec::new(),
        )));
        ready(&mut f, 9, Some(PROFILE));
        assert!(f.warlock.after_return.is_none() && f.warlock.token.is_none());
        assert!(f.finish_worker_batch().is_none());
        f.reply(Reply::GameReturned(worker::ReturnedGame::fixture(
            generation,
            destination,
            vec![look("Amber", 1)],
            vec![row("Amber", 1)],
        )));
        ready(&mut f, 10, Some(PROFILE));
        ready(&mut f, 9, None);
        assert!(f.warlock.token.is_none() && f.warlock.after_return.is_some());
        assert!(!f.warlock_idle());
        assert!(!f.refresh_warlocks() && f.offline_worker_lost().is_none());
        f.finish_worker_batch().expect("committed character select");
        assert!(f.warlock_idle() && f.warlock.after_return.is_none());
        assert_eq!(f.warlock.token, Some(10));
        assert!(f.warlock.try_enqueue_new(draft()));
        f.busy = true;
        f.reply(Reply::WarlockCreated {
            generation: 8,
            result: Ok(created()),
        });
        assert!(f.busy && f.warlock.waiting());
        assert_eq!(f.rows, [row("Amber", 1)]);
    }

    #[test]
    #[ignore = "requires installed native character layouts, fonts and strings (D2R_GAME_FILES)"]
    fn installed_frontend_only_submits_a_fresh_valid_warlock() {
        use d2r_ui::{
            assets::{Assets, GameReader},
            frontend::tree,
            text::Fonts,
            ui::{Input, UiState},
        };
        d2r_assets::gamefiles::require();
        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let layouts = Layouts::load(&assets).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();
        let mut click = |f: &mut Frontend, target: &str, text: &str| {
            let layout = if target == "CreateCharacter" {
                &layouts.select
            } else {
                &layouts.create
            };
            let cursor = {
                let mut measure = UiState::default();
                let input = Input::default();
                let ui = Ui::new(&assets, &mut fonts, &input, &mut measure, 1920, 1080);
                let r = tree::rect(&ui, layout.get(target).unwrap(), [0.; 2]);
                assert!(r.w > 0. && r.h > 0., "{target}");
                [r.x + r.w * 0.5, r.y + r.h * 0.5]
            };
            for down in [true, false] {
                let input = Input {
                    cursor,
                    down,
                    pressed: down,
                    released: !down,
                    dt: 1. / 60.,
                    ..Default::default()
                };
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
                let edits: Vec<_> = (if down { text } else { "" }).chars().map(TextKey::Char).collect();
                f.draw(&mut ui, &layouts, &edits);
                let _ = ui.finish();
            }
        };
        let mut f = native();
        click(&mut f, "CreateCharacter", "");
        assert_eq!(f.screen, Screen::Select);
        ready(&mut f, 7, Some(PROFILE));
        click(&mut f, "CreateCharacter", "");
        assert!(f.warlock.open());
        click(&mut f, "Warlock", "");
        assert_eq!(f.create.class, Some(CLASS));
        click(&mut f, "ToGame", "aMBER");
        assert!(f.outbox.is_empty() && f.warlock.open());
        ready(&mut f, 8, None);
        assert_eq!((f.screen, f.create.class), (Screen::Select, None));
        click(&mut f, "CreateCharacter", "");
        assert!(!f.warlock.open());
        ready(&mut f, 9, Some(PROFILE));
        click(&mut f, "CreateCharacter", "");
        click(&mut f, "Warlock", "");
        click(&mut f, "ToGame", "A1b");
        assert!(f.outbox.is_empty() && f.warlock.open());
        click(&mut f, "ToMainMenu", "");
        assert_eq!(f.screen, Screen::Select);
        click(&mut f, "CreateCharacter", "");
        click(&mut f, "Warlock", "");
        assert!(!f.warlock.ignore_enter(false));
        click(&mut f, "ToGame", DRAFT);
        assert!(f.busy && f.warlock.waiting() && f.warlock.token.is_none());
        assert_eq!((f.screen, f.create.class), (Screen::Select, None));
        assert!(matches!(f.outbox.as_slice(),
            [Cmd::CreateWarlock { generation: 9, profile, name, class: 7, edition: 3 }] if *profile == PROFILE && name == DRAFT));
        f.outbox.clear();
        f.reply(Reply::WarlockCreated {
            generation: 9,
            result: Ok(created()),
        });
        assert!(f.warlock.ignore_enter(true));
        assert!(!f.warlock.ignore_enter(false));
        assert_eq!(f.select_stage_input(), Some((DRAFT, None)));
        assert!(f.outbox.is_empty() && !f.busy);
    }
}
