//! The attached network worker without a window: the live tests play through its presenter channel.
use super::*;
use crate::presentation::{Action, Snapshot};
use std::time::Instant;

pub(crate) struct HeadlessGame {
    slot: Slot<u8, (Presenter, Config), (AttachedNetworkOutcome, WorkerReport)>,
    presenter: Option<Presenter>,
    pub(crate) latest: Option<Snapshot>,
    ended: Option<AttachedNetworkOutcome>,
    attempts: u8,
}

const ID: u8 = 1;

impl HeadlessGame {
    pub(crate) fn join(ticket: GameTicket) -> Self {
        let mut slot = Slot::default();
        slot.start(ID, ticket, || {}, |ticket, control| {
            let mut report = WorkerReport { attempts: 0, startup_sent: false, cleanup: Cleanup::Complete };
            let outcome = run_attached(ticket, None, None, control, false, &mut report);
            (outcome, report)
        })
        .expect("start the network worker");
        Self { slot, presenter: None, latest: None, ended: None, attempts: 0 }
    }

    fn poll(&mut self) {
        match self.slot.poll(ID) {
            Some(Notice::Started { startup: (presenter, _), .. }) => self.presenter = Some(presenter),
            Some(Notice::Finished(joined)) => {
                self.ended = Some(joined.into_result().1.map_or(AttachedNetworkOutcome::Panicked, |(outcome, report)| {
                    self.attempts = report.attempts;
                    outcome
                }));
            }
            None => {}
        }
        if let Some(snapshot) = self.presenter.as_ref().and_then(|p| p.shared.take_latest()) {
            self.latest = Some(snapshot);
        }
    }

    /// Waits until `read` finds its value in the published game state.
    pub(crate) fn wait<T>(&mut self, what: &str, limit: Duration, mut read: impl FnMut(&Snapshot) -> Option<T>) -> T {
        let deadline = Instant::now() + limit;
        loop {
            self.poll();
            if let Some(found) = self.latest.as_ref().and_then(&mut read) {
                return found;
            }
            assert!(self.ended.is_none(), "{what}: the game ended after {} logon attempt(s): {:?}", self.attempts, self.ended);
            assert!(Instant::now() < deadline, "{what}: not seen in {limit:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(crate) fn act(&self, action: Action) {
        self.presenter.as_ref().expect("the game started").actions.send(action).expect("the game takes actions");
    }

    pub(crate) fn leave(mut self) -> AttachedNetworkOutcome {
        self.slot.request_stop(ID);
        self.outcome(Duration::from_secs(30))
    }

    pub(crate) fn outcome(&mut self, limit: Duration) -> AttachedNetworkOutcome {
        let deadline = Instant::now() + limit;
        while self.ended.is_none() {
            assert!(Instant::now() < deadline, "the network worker did not end in {limit:?}");
            self.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        self.ended.take().unwrap()
    }
}
