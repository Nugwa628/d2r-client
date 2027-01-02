//! Place a deterministic edit between the two real phases of a local return.
use super::super::{LocalCharacter, OpenRun, SaveSink, Saves, final_save, open};
use super::{Look, ReturnScan};
use std::sync::Arc;

impl Saves {
    pub(in crate::realm_ui) fn split_return_for_test(
        &self,
        previous: &[LocalCharacter],
        selected: &LocalCharacter,
        sink: Arc<SaveSink>,
        after_listing: impl FnOnce(&[LocalCharacter]),
    ) -> (Vec<LocalCharacter>, Vec<Look>) {
        assert!(!crate::ruleset::d2r());
        assert!(final_save(!open::is_pending(&sink), &sink.report()));
        open::retire(&sink);
        let run = OpenRun {
            sink,
            selected: selected.clone(),
            hosted: None,
            edited: None,
        };
        let scan = ReturnScan::new(self, Some(&run));
        after_listing(scan.saves());
        scan.resolve(previous)
    }
}
