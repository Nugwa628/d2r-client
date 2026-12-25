//! The local player's skill states (server messages 0xA7 / 0xA8 / 0xA9 / 0xAA) for the world host's
//! state overlays.
//!
//! The server owns every state. The client presents a state skill's
//! overlay when it sends the cast (`casts`, the 1.14d server does not echo the caster's own cast). This module
//! ends that overlay when the server ends the state: an `Off`, or an `All` list without it. Nothing here starts,
//! extends or ends a state on its own.
//!
//! State to skill: the installed skills.txt `aurastate` column (a states.txt `state` name) of each row, resolved to the
//! states.txt row id (`*ID` checked). Sorceress rows on host 3.3.93847: Frozen Armor 40, Blaze 46, Shiver Armor 50,
//! Enchant 52, Thunder Storm 57, Energy Shield 58, Chilling Armor 60. A state named by several rows ends them all
//! (the host ends only what runs). Confirmed Shout, Battle Orders and Battle Command retire through the recipient feed.
//!
//! Debounce hypothesis. A recast while the state is up may reach the client as
//! an `Off` followed by an `On` of the same state in the same server frame. Ending the overlay at that `Off` would end
//! the recast the client just presented, so an `Off` is only handed over when the state is still off
//! [`SETTLE_MS`] later. A state that is up when the client joins (no press) is not drawn (UNRESOLVED: the state
//! overlay without a cast).
//! Off switch: `D2R_CLIENT_STATE_FX=0` (no state ends handed over; the overlays run their own life).

use std::collections::{BTreeMap, BTreeSet};

use crate::casts::SKILLS;

pub const ENV: &str = "D2R_CLIENT_STATE_FX";
/// An `Off` waits this long for an `On` of the same state before it ends the overlay (one game frame is 40 ms).
pub const SETTLE_MS: u64 = 120;

pub fn on() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

/// states.txt row id -> the skills.txt rows whose `aurastate` names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateSkills {
    by_state: BTreeMap<u16, Vec<u16>>,
    names: BTreeMap<u16, String>,
    recipient_warcries: BTreeSet<(u16, u16)>,
}

fn table(text: &str, file: &str) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    let header = lines.next().ok_or(format!("{file}: empty"))?.split('\t').map(|h| h.trim().to_string()).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(|c| c.trim().to_string()).collect()).collect();
    Ok((header, rows))
}

impl StateSkills {
    pub fn parse(skills: &str, states: &str) -> Result<Self, String> {
        let (sh, srows) = table(states, "states.txt")?;
        let scol = |n: &str| sh.iter().position(|h| h == n).ok_or_else(|| format!("states.txt: no column {n}"));
        let (sname, sid) = (scol("state")?, scol("*ID")?);
        let mut ids = BTreeMap::new();
        for (index, r) in srows.iter().enumerate() {
            let cell = |c: usize| r.get(c).map_or("", String::as_str);
            if cell(sid) != index.to_string() {
                return Err(format!("states.txt row {index}: *ID {:?} is not the row index", cell(sid)));
            }
            if let Ok(id) = u16::try_from(index) {
                ids.insert(cell(sname).to_string(), id);
            }
        }
        let (kh, krows) = table(skills, "skills.txt")?;
        let kcol = |n: &str| kh.iter().position(|h| h == n).ok_or_else(|| format!("skills.txt: no column {n}"));
        let (kid, aura) = (kcol("*Id")?, kcol("aurastate")?);
        let mut out = Self::default();
        for (index, r) in krows.iter().enumerate() {
            let cell = |c: usize| r.get(c).map_or("", String::as_str);
            if cell(kid) != index.to_string() {
                return Err(format!("skills.txt row {index}: *Id {:?} is not the row index", cell(kid)));
            }
            let name = cell(aura);
            if name.is_empty() {
                continue;
            }
            let (Some(&state), Ok(skill)) = (ids.get(name), u16::try_from(index)) else { continue };
            // Only confirmed party warcries with matching local and recipient rows
            // use the recipient feed instead of the skill-wide end.
            #[cfg(feature = "world")]
            if matches!((skill, state, name), (138, 26, "shout") | (149, 32, "battleorders") | (155, 51, "battlecommand"))
                && kcol("auratargetstate").is_ok_and(|col| cell(col) == name)
                && d2r_render::world_frame::warcry_recipients::witnessed(0, state)
                && d2r_render::classfx::barbarian_warcries::confirmed_cast(u32::from(skill))
            {
                out.recipient_warcries.insert((state, skill));
            }
            out.by_state.entry(state).or_default().push(skill);
            out.names.insert(state, name.to_string());
        }
        Ok(out)
    }

    pub fn load(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<Self, String> {
        Self::parse(&String::from_utf8_lossy(&read(SKILLS)?), &String::from_utf8_lossy(&read(crate::character_stats::STATES)?))
    }

    pub fn skills(&self, state: u16) -> &[u16] {
        self.by_state.get(&state).map_or(&[], Vec::as_slice)
    }

    pub fn name(&self, state: u16) -> &str {
        self.names.get(&state).map_or("?", String::as_str)
    }

    fn states(&self) -> impl Iterator<Item = u16> + '_ {
        self.by_state.keys().copied()
    }
}

/// One console line and the skills whose overlay ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateEnd {
    pub state: u16,
    pub skills: Vec<u16>,
    pub line: String,
}

/// The watched states of the local player.
#[derive(Debug, Default)]
pub struct StateWatch {
    skills: StateSkills,
    /// Watched states the server holds up (after the last observation).
    up: BTreeSet<u16>,
    /// Watched states that went off at this time (ms) and were not set again yet.
    off_since: BTreeMap<u16, u64>,
}

impl StateWatch {
    pub fn new(skills: StateSkills) -> Self {
        Self { skills, ..Self::default() }
    }

    /// After a player state message: `has(state)` is the player's confirmed presence, None while unknown (before its
    /// 0xAA or after a lost message: nothing changes). Returns the console lines of the changes.
    pub fn observe(&mut self, now_ms: u64, has: impl Fn(u16) -> Option<bool>) -> Vec<String> {
        let mut lines = Vec::new();
        let watched: Vec<u16> = self.skills.states().collect();
        for state in watched {
            let Some(now_up) = has(state) else { continue };
            let was_up = self.up.contains(&state);
            if now_up && !was_up {
                self.up.insert(state);
                let settled = self.off_since.remove(&state).is_some();
                lines.push(format!(
                    "states: state {} ({state}) on at {now_ms} ms (skill {:?}){}",
                    self.skills.name(state),
                    self.skills.skills(state),
                    if settled { ", set again before its off settled: the overlay stays" } else { "" }
                ));
            } else if !now_up && was_up {
                self.up.remove(&state);
                self.off_since.insert(state, now_ms);
                lines.push(format!("states: state {} ({state}) off at {now_ms} ms", self.skills.name(state)));
            }
        }
        lines
    }

    /// States that stayed off for [`SETTLE_MS`] and any remaining skill-wide ends.
    pub fn settle(&mut self, now_ms: u64) -> Vec<StateEnd> {
        let due: Vec<u16> = self.off_since.iter().filter(|&(_, &t)| now_ms.saturating_sub(t) >= SETTLE_MS).map(|(&s, _)| s).collect();
        due.into_iter()
            .map(|state| {
                self.off_since.remove(&state);
                // A skill-only stop also hits other recipients and the independent castoverlay.
                // The confirmed feed already retires the cleared activation by recipient and revision.
                let skills: Vec<_> = self.skills.skills(state).iter().copied()
                    .filter(|&skill| !self.skills.recipient_warcries.contains(&(state, skill)))
                    .collect();
                let name = self.skills.name(state);
                let line = if skills.is_empty() {
                    format!("states: state {name} ({state}) stayed off: recipient owns the overlay")
                } else {
                    format!("states: state {name} ({state}) stayed off: ending the overlay of skill {skills:?}")
                };
                StateEnd { state, skills, line }
            })
            .collect()
    }

    /// druid-recast 1212: the skills whose state the server holds up now, an `Off` that has not settled yet included
    /// (a recast may reach the client as `Off` + `On`); for the host's state lifetime.
    pub fn held_skills(&self) -> Vec<u16> {
        self.up.iter().chain(self.off_since.keys()).flat_map(|&s| self.skills.skills(s).iter().copied()).collect()
    }

    /// A new local player (0x59): its states start unknown.
    pub fn reset(&mut self) {
        self.up.clear();
        self.off_since.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Authored rows: the installed names and ids of host 3.3.93847 (read 2026-11-28) for Frozen Armor (skill 40,
    /// state 10) and Thunder Storm (skill 57, state 38); other rows blank.
    fn tables() -> (String, String) {
        let mut skills = String::from("skill\t*Id\taurastate\n");
        for id in 0..=57 {
            let aura = match id {
                40 => "frozenarmor",
                57 => "thunderstorm",
                _ => "",
            };
            skills.push_str(&format!("s{id}\t{id}\t{aura}\n"));
        }
        let mut states = String::from("state\t*ID\n");
        for id in 0..=38 {
            let name = match id {
                10 => "frozenarmor".to_string(),
                38 => "thunderstorm".to_string(),
                _ => format!("st{id}"),
            };
            states.push_str(&format!("{name}\t{id}\n"));
        }
        (skills, states)
    }

    #[test]
    fn aurastate_names_resolve_to_states_txt_rows() {
        let (k, s) = tables();
        let t = StateSkills::parse(&k, &s).unwrap();
        assert_eq!(t.skills(10), &[40]);
        assert_eq!(t.skills(38), &[57]);
        assert!(t.skills(11).is_empty());
        assert!(StateSkills::parse(&k.replace("s3\t3\t", "s3\t4\t"), &s).is_err(), "*Id must be the row");
    }

    /// An off ends the overlay only when it stays off; an off then on (recast) keeps it; unknown changes nothing.
    #[test]
    fn an_off_ends_the_overlay_only_once_it_settles() {
        let (k, s) = tables();
        let mut w = StateWatch::new(StateSkills::parse(&k, &s).unwrap());
        let up = |set: &'static [u16]| move |st: u16| Some(set.contains(&st));
        assert_eq!(w.observe(0, up(&[10])).len(), 1, "frozen armor on");
        assert!(w.observe(10, |_| None).is_empty(), "unknown: no change");
        assert_eq!(w.observe(1000, up(&[])).len(), 1, "off");
        assert!(w.observe(1040, up(&[10]))[0].contains("stays"), "set again in the same frame");
        assert!(w.settle(2000).is_empty(), "the recast keeps the overlay");
        w.observe(3000, up(&[]));
        assert!(w.settle(3000 + SETTLE_MS - 1).is_empty(), "not settled yet");
        let ends = w.settle(3000 + SETTLE_MS);
        assert_eq!(ends.len(), 1);
        assert_eq!((ends[0].state, ends[0].skills.clone()), (10, vec![40]));
        assert!(w.settle(9999).is_empty(), "once");
    }

    const TARGETS: [&str; 3] = ["shout", "battleorders", "battlecommand"];

    fn warcries(targets: [&str; 3]) -> StateSkills {
        let mut skills = String::from("skill\t*Id\taurastate\tauratargetstate\n");
        let mut states = String::from("state\t*ID\n");
        for id in 0..=155 {
            let (name, recipient) = match id {
                138 => ("shout", targets[0]),
                149 => ("battleorders", targets[1]),
                155 => ("battlecommand", targets[2]),
                _ => ("", ""),
            };
            skills.push_str(&format!("s{id}\t{id}\t{name}\t{recipient}\n"));
        }
        for id in 0..=51 {
            let name = match id {
                26 => "shout",
                32 => "battleorders",
                51 => "battlecommand",
                _ => "",
            };
            states.push_str(&format!("{name}\t{id}\n"));
        }
        StateSkills::parse(&skills, &states).unwrap()
    }

    #[cfg(feature = "world")]
    use d2r_render::world_frame::warcry_recipients::{Activation, Consumer, Draw, Feed, Recipient, Update};

    #[cfg(feature = "world")]
    #[derive(Default)]
    struct Trace {
        starts: Vec<(Activation, u64, bool)>,
        retired: Vec<(Activation, u64)>,
    }

    #[cfg(feature = "world")]
    impl Draw for Trace {
        type Pose = ();
        fn pose(&self, _: Recipient) -> Option<()> { Some(()) }
        fn start(&mut self, a: Activation, rev: u64, _: (), onset: bool) -> bool {
            self.starts.push((a, rev, onset));
            true
        }
        fn follow(&mut self, _: Recipient, _: ()) {}
        fn retire(&mut self, a: Activation, rev: u64) { self.retired.push((a, rev)); }
    }

    #[cfg(feature = "world")]
    #[test]
    fn shout_clear_retires_only_the_confirmed_recipient() {
        let hero = Recipient::Local { id: 1, assignment: 1 };
        let ally = Recipient::OtherPlayer { id: 2, generation: 1 };
        let (mut feed, mut consumer, mut trace) = (Feed::default(), Consumer::default(), Trace::default());
        let mut watch = StateWatch::new(warcries(TARGETS));
        let observe = |watch: &mut StateWatch, feed: &Feed, now| {
            watch.observe(now, |s| Some(feed.snapshot().any(|a| a.recipient == hero && a.state == s)));
        };
        for owner in [ally, hero] {
            feed.observe(owner.unit(), Some(owner), Update::Set(26));
            consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
        }
        observe(&mut watch, &feed, 0);
        let (a, ar, _) = trace.starts[0];
        let (h, hr, _) = trace.starts[1];
        assert_eq!((a.recipient, h.recipient), (ally, hero));

        feed.observe(hero.unit(), Some(hero), Update::Clear(26));
        observe(&mut watch, &feed, 1000);
        consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
        assert_eq!(trace.retired, [(h, hr)], "retire immediately on the recipient feed");
        assert!(watch.settle(1000 + SETTLE_MS - 1).is_empty());
        assert_eq!(watch.held_skills(), [138]);
        let ends = watch.settle(1000 + SETTLE_MS);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].state, 26);
        assert!(ends[0].skills.is_empty(), "no delayed skill-wide stop");
        assert!(watch.held_skills().is_empty());
        assert!(watch.settle(2000).is_empty());

        assert_eq!(feed.snapshot().collect::<Vec<_>>(), [a], "ally keeps the original activation");
        feed.observe(ally.unit(), Some(ally), Update::Baseline(&[]));
        consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
        assert_eq!(trace.retired, [(h, hr), (a, ar)]);
        assert_eq!(trace.starts, [(a, ar, true), (h, hr, true)], "one onset per activation");
    }

    #[test]
    fn shout_filter_preserves_shared_rows_other_warcries_and_fallback() {
        let pairs = [(26, 138), (32, 149), (51, 155)];
        for (index, (state, _)) in pairs.into_iter().enumerate() {
            for target in [TARGETS[index], "", TARGETS[(index + 1) % 3]] {
                let mut targets = TARGETS;
                targets[index] = target;
                let mut rows = warcries(targets);
                rows.by_state.get_mut(&state).unwrap().push(999); // unrelated skill on the same row
                let mut watch = StateWatch::new(rows);
                watch.observe(0, |_| Some(true));
                watch.observe(1, |_| Some(false));
                let ends = watch.settle(1 + SETTLE_MS);
                assert_eq!(ends.len(), pairs.len());
                for (end, (id, skill)) in ends.iter().zip(pairs) {
                    let mut expected = Vec::new();
                    if !cfg!(feature = "world") || (id == state && target != TARGETS[index]) {
                        expected.push(skill);
                    }
                    if id == state {
                        expected.push(999);
                    }
                    assert_eq!((end.state, &end.skills), (id, &expected), "skill {skill} target {target:?}");
                }
            }
        }
    }

    #[cfg(feature = "world")]
    #[test]
    fn orders_and_command_clear_only_the_local_activation() {
        let local = Recipient::Local { id: 1, assignment: 1 };
        let ally = Recipient::OtherPlayer { id: 2, generation: 1 };
        let second = Recipient::OtherPlayer { id: 3, generation: 1 };
        for (state, skill, other) in [(32, 149, 51), (51, 155, 32)] {
            let (mut feed, mut consumer, mut trace) = (Feed::default(), Consumer::default(), Trace::default());
            let mut watch = StateWatch::new(warcries(TARGETS));
            for owner in [local, ally, second] {
                feed.observe(owner.unit(), Some(owner), Update::Set(state));
            }
            feed.observe(ally.unit(), Some(ally), Update::Set(other));
            consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
            watch.observe(0, |s| Some(s == state));
            let (own, rev, _) = trace.starts[0];
            assert_eq!(own.recipient, local);
            let peers: Vec<_> = feed.snapshot().filter(|a| a.recipient != local).collect();
            assert_eq!(peers.len(), 3);

            feed.observe(local.unit(), Some(local), Update::Clear(state));
            watch.observe(1, |_| Some(false));
            consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
            assert_eq!(trace.retired, [(own, rev)]);
            assert_eq!(watch.held_skills(), [skill]);
            let ends = watch.settle(1 + SETTLE_MS);
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0].state, state);
            assert!(ends[0].skills.is_empty(), "a skill-wide end would also stop the peers");
            assert!(watch.held_skills().is_empty());

            // A repeated set and a replacement baseline keep both peer revisions.
            feed.observe(second.unit(), Some(second), Update::Set(state));
            feed.observe(ally.unit(), Some(ally), Update::Baseline(&[other, state]));
            consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
            assert_eq!(feed.snapshot().collect::<Vec<_>>(), peers);
            assert_eq!(trace.starts.len(), 4);
            assert_eq!(trace.retired, [(own, rev)]);
        }
    }

    #[cfg(feature = "world")]
    #[test]
    fn warcry_reapply_disconnect_and_cleanup_preserve_revision_scope() {
        let local = Recipient::Local { id: 1, assignment: 1 };
        let peer = Recipient::OtherPlayer { id: 2, generation: 1 };
        for state in [32, 51] {
            let (mut feed, mut consumer, mut trace) = (Feed::default(), Consumer::default(), Trace::default());
            let mut watch = StateWatch::new(warcries(TARGETS));
            for owner in [local, peer] {
                feed.observe(owner.unit(), Some(owner), Update::Set(state));
            }
            watch.observe(0, |s| Some(s == state));
            consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
            let (first, old_rev, _) = trace.starts[0];
            let (ally, ally_rev, _) = trace.starts[1];
            assert_eq!((first.recipient, ally.recipient), (local, peer));

            feed.observe(local.unit(), Some(local), Update::Clear(state));
            watch.observe(40, |_| Some(false));
            feed.observe(local.unit(), Some(local), Update::Set(state));
            watch.observe(80, |s| Some(s == state));
            consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
            let (next, new_rev, onset) = trace.starts[2];
            assert_eq!((next.recipient, next.state), (local, state));
            assert!(onset && next.revision != first.revision && new_rev != old_rev);
            consumer.withhold_start(first, old_rev, true, &mut trace);
            assert!(watch.settle(40 + SETTLE_MS).is_empty());
            assert_eq!(trace.retired, [(first, old_rev)]);

            // Losing the local caster's assignment cannot revoke the peer's confirmed buff.
            feed.retain_current(|owner| owner != local);
            watch.reset();
            consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
            assert_eq!(feed.snapshot().collect::<Vec<_>>(), [ally]);
            assert_eq!(trace.retired, [(first, old_rev), (next, new_rev)]);
            assert!(watch.held_skills().is_empty() && watch.settle(1000).is_empty());

            feed.reset();
            consumer.sync(&feed.snapshot().collect::<Vec<_>>(), &mut trace);
            consumer.reset(&mut trace);
            assert_eq!(trace.retired, [(first, old_rev), (next, new_rev), (ally, ally_rev)]);
            assert_eq!(trace.starts.len(), 3);
        }
    }

    /// druid-recast 1212: the held skills follow the server's state, an unsettled off still holds it.
    #[test]
    fn held_skills_follow_the_server_state_until_the_off_settles() {
        let (k, s) = tables();
        let mut w = StateWatch::new(StateSkills::parse(&k, &s).unwrap());
        let up = |set: &'static [u16]| move |st: u16| Some(set.contains(&st));
        assert!(w.held_skills().is_empty());
        w.observe(0, up(&[38]));
        assert_eq!(w.held_skills(), vec![57]);
        w.observe(500, up(&[]));
        assert_eq!(w.held_skills(), vec![57], "off, not settled: still held");
        w.observe(520, up(&[38]));
        assert_eq!(w.held_skills(), vec![57], "recast");
        w.observe(1000, up(&[]));
        assert_eq!(w.settle(1000 + SETTLE_MS).len(), 1);
        assert!(w.held_skills().is_empty(), "settled off");
    }
}
