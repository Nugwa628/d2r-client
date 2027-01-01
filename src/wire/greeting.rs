//! clientwire W2.2: the classic NPC greeting flags and the client 0x4D they send (`WireCommand::NpcGreeting`,
//! catalogue `PlayNpcMessage`).
//!
//! [`SPEECH_NPCS`] has 46 entries, including two for 0x101. Each starts eligible for a greeting.
//! Packet 0x91 marks all entries matching any of its 12 valid monstats ids as updated.
//!
//! When 0x28 opens an interaction, assume the last 0x27 for that NPC holds its message list.
//! A cursor item ends the interaction. A type 0 message takes priority as quest dialogue.
//! A type 1 message consumes the greeting in mode 1 without sending 0x4D (fallback entry 0).
//! Otherwise skip side NPCs and repeated opens of the current interaction. Assume listed town
//! NPCs are interactive, since this path does not check the monstats `interact` flag.
//!
//! Use the first matching entry. An update selects the return greeting (mode 2) and clears the
//! update flag. Consume greeting eligibility once per game (reset timing unconfirmed).
//! An unlisted NPC uses mode 0. For a class with a return sound, mode 2 sends its monstats id
//! in 0x4D after starting the sound so the server can clear the intro flag.
//!
//! The window uses positional sound for Act I return greetings. [`Greeting`] exposes the mode for diagnostics.

use std::collections::BTreeSet;

/// NPC classes in speech table order.
pub const SPEECH_NPCS: [u16; 46] = [
    0x94, 0x9a, 0x92, 0x93, 0x96, 0x9b, 0x14b, 0x10a, 0x198, 0xaf, 0xb0, 0xb1, 0xc7, 0xc8, 0xc6, 0xc9, 0xca, 0xb2, 0xd2,
    0x109, 0xf4, 0xf5, 0xf6, 0xfb, 0xfc, 0xfd, 0xfe, 0xff, 0x196, 0x101, 0x108, 0x129, 0x16f, 0x195, 0x101, 0x1ff, 0x200,
    0x201, 0x202, 0x203, 0x209, 0x208, 0x20f, 0x219, 0x21a, 0x21b,
];

/// Sorted NPC classes with greeting sounds.
pub const GREETING_CLASSES: [u16; 35] = [
    0x92, 0x93, 0x94, 0x96, 0x9a, 0x9b, 0xaf, 0xb0, 0xb1, 0xb2, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xf4, 0xf5, 0xf6,
    0xfb, 0xfc, 0xfd, 0xfe, 0xff, 0x101, 0x109, 0x129, 0x195, 0x1ff, 0x200, 0x201, 0x202, 0x203, 0x208, 0x209,
];

/// `inline_NPC_IsInteractableSideNpc`: Cain, Drehya, the three Ancient statues, Tyrael, Navi, two act 2 guards,
/// Tyrael (act 4), act 2 guard 2, Izual's ghost, Malachai.
pub const SIDE_NPCS: [u16; 13] = [146, 527, 537, 538, 539, 521, 266, 378, 251, 377, 331, 406, 408];

/// The greeting the classic client starts at an interaction (module notes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Greeting {
    pub class: u16,
    /// 0 for a normal greeting, 1 for dialogue, 2 for a return greeting.
    pub mode: u8,
}

/// Installed `sounds.txt` greeting rows across Acts I–V town NPCs.
/// `mode == 2` selects the return greeting (falling back to the normal greeting for NPCs without a return row);
/// `mode == 0 | 1` selects the standard greeting group (the mixer picks variants from `Group Size`).
pub(crate) fn greeting_sound_for_class(class: u16, mode: u8) -> Option<&'static str> {
    let is_return = mode == 2;
    Some(match class {
        // Act I
        146 | 244 | 245 | 246 | 265 | 520 => "cain_greeting_1",
        147 => if is_return { "gheed_greeting_return_hd" } else { "gheed_greeting_1" },
        148 => if is_return { "akara_greeting_return_hd" } else { "akara_greeting_1" },
        150 => if is_return { "kashya_greeting_return_hd" } else { "kashya_greeting_1" },
        154 => if is_return { "charsi_greeting_return_hd" } else { "charsi_greeting_1" },
        155 | 175 => if is_return { "warriv_greeting_return_hd" } else { "warriv_greeting_time_1" },
        // Act II
        176 => if is_return { "atma_greeting_return" } else { "atma_greeting_1" },
        177 => if is_return { "drognan_greeting_return" } else { "drognan_greeting_1" },
        178 => if is_return { "fara_greeting_return" } else { "fara_greeting_1" },
        198 => if is_return { "greiz_greeting_return" } else { "greiz_greeting_1" },
        199 => "elzix_greeting_1",
        200 => if is_return { "geglash_greeting_return" } else { "geglash_greeting_1" },
        201 => if is_return { "jerhyn_greeting_return" } else { "jerhyn_greeting_1" },
        202 => if is_return { "lysander_greeting_return" } else { "lysander_greeting_1" },
        210 | 264 => if is_return { "meshif_greeting_return" } else { "meshif_greeting_1" },
        // Act III
        252 => if is_return { "asheara_greeting_return" } else { "asheara_greeting_1" },
        253 => if is_return { "hratli_greeting_return" } else { "hratli_greeting_1" },
        254 => if is_return { "alkor_greeting_return" } else { "alkor_greeting_1" },
        255 => if is_return { "ormus_greeting_return" } else { "ormus_greeting_1" },
        297 => if is_return { "natalya_greeting_return" } else { "natalya_greeting_1" },
        // Act IV (`jamella_old_greeting_1` carries real audio; `jamella_young_greeting_1` points at `none.flac`)
        257 => "halbu_greeting_1",
        // Tyrael (class 251) has a greeting row.
        251 | 367 | 521 => "tyrael_greeting_1",
        405 => "jamella_old_greeting_1",
        // Act V
        511 => if is_return { "larzuk_greeting_return" } else { "larzuk_greeting_1" },
        512 => if is_return { "anya_greeting_return" } else { "anya_greeting_1" },
        513 => if is_return { "malah_greeting_return" } else { "malah_greeting_1" },
        514 => if is_return { "nihlathak_greeting_return" } else { "nihlathak_greeting_1" },
        515 => if is_return { "qualkehk_greeting_return" } else { "qualkehk_greeting_1" },
        _ => return None,
    })
}

/// Installed `sounds.txt` rows for ordinary, inactive and three time-of-day greetings.
/// Rows redirect to HD audio. Missing entries use `None`. Warriv and Act V NPCs lack plain greetings,
/// while Halbu and Jamella lack time-of-day rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GreetingSet {
    /// All Cain classes share record 4.
    pub entry: u8,
    pub greeting: Option<&'static str>,
    pub inactive: Option<&'static str>,
    pub time: Option<[&'static str; 3]>,
}

macro_rules! set {
    ($entry:expr, $g:expr, $i:expr, $t:expr) => {
        GreetingSet { entry: $entry, greeting: $g, inactive: $i, time: $t }
    };
    (@full $entry:expr, $n:literal) => {
        GreetingSet {
            entry: $entry,
            greeting: Some(concat!($n, "_greeting_1")),
            inactive: Some(concat!($n, "_greeting_inactive_1")),
            time: Some([concat!($n, "_greeting_time_1"), concat!($n, "_greeting_time_2"), concat!($n, "_greeting_time_3")]),
        }
    };
    (@nogreet $entry:expr, $n:literal) => {
        GreetingSet {
            entry: $entry,
            greeting: None,
            inactive: Some(concat!($n, "_greeting_inactive_1")),
            time: Some([concat!($n, "_greeting_time_1"), concat!($n, "_greeting_time_2"), concat!($n, "_greeting_time_3")]),
        }
    };
}

/// Select the greeting set by class. Act IV Tyrael (367) uses record 22 by client policy.
pub(crate) fn greeting_set(class: u16) -> Option<GreetingSet> {
    Some(match class {
        0x94 => set!(@full 0, "akara"),
        0xfe => set!(@full 1, "alkor"),
        0xfc => set!(@full 2, "asheara"),
        0xb0 => set!(@full 3, "atma"),
        0x92 | 0xf4 | 0xf5 | 0xf6 | 0x109 | 0x208 => set!(@full 4, "cain"),
        0x9a => set!(@full 5, "charsi"),
        0xb1 => set!(@full 6, "drognan"),
        199 => set!(@full 7, "elzix"),
        0xb2 => set!(@full 8, "fara"),
        200 => set!(@full 9, "geglash"),
        0x93 => set!(@full 10, "gheed"),
        0xc6 => set!(@full 11, "greiz"),
        0x101 => set!(12, Some("halbu_greeting_1"), Some("halbu_greeting_inactive_1"), None),
        0xfd => set!(@full 13, "hratli"),
        0x195 => set!(14, Some("jamella_old_greeting_1"), Some("jamella_old_greeting_inactive_1"), None),
        0xc9 => set!(@full 16, "jerhyn"),
        0x96 => set!(@full 17, "kashya"),
        0xca => set!(@full 18, "lysander"),
        0xd2 => set!(@full 19, "meshif"),
        0x129 => set!(@full 20, "natalya"),
        0xff => set!(@full 21, "ormus"),
        // Skip Tyrael’s time-of-day rows because the installed audio files are missing.
        0xfb | 0x209 | 367 => set!(22, Some("tyrael_greeting_1"), Some("tyrael_greeting_inactive_1"), None),
        0x9b | 0xaf => set!(@nogreet 23, "warriv"),
        0x200 => set!(@nogreet 24, "anya"),
        0x203 => set!(@nogreet 25, "qualkehk"),
        0x201 => set!(@nogreet 26, "malah"),
        0x1ff => set!(@nogreet 27, "larzuk"),
        0x202 => set!(@nogreet 28, "nihlathak"),
        _ => return None,
    })
}

/// Map the 0x53 cycle index to morning (1), day (2 or 3) or evening (otherwise).
pub(crate) fn time_row(cycle_index: i32) -> usize {
    match cycle_index {
        1 => 0,
        2 | 3 => 1,
        _ => 2,
    }
}

/// Mode 0 opens the menu. Mode 1 covers dialogue and mercenaries. Start with the normal greeting,
/// giving an available inactive row a 1 in 2 chance in mode 0. Prefer a time-of-day row if no
/// greeting was selected or with probability 1 in 3. Retry repeated single rows for up to 20 passes.
/// The mixer handles repeats within groups. Mode 2 uses [`greeting_sound_for_class`].
pub(crate) fn select_greeting(
    class: u16,
    mode: u8,
    cycle_index: i32,
    last: Option<&'static str>,
    single: impl Fn(&str) -> bool,
    mut roll: impl FnMut(u32) -> u32,
) -> Option<&'static str> {
    if mode == 2 {
        return greeting_sound_for_class(class, 2);
    }
    let set = greeting_set(class)?;
    let mut pick = None;
    for _ in 0..20 {
        let mut row = set.greeting;
        if mode == 0 && set.inactive.is_some() && roll(2) == 0 {
            row = set.inactive;
        }
        if let Some(time) = set.time
            && (row.is_none() || roll(3) == 0)
        {
            row = Some(time[time_row(cycle_index)]);
        }
        pick = row;
        match row {
            Some(r) if Some(r) == last && single(r) => continue,
            _ => break,
        }
    }
    pick
}

/// Per-record last choice and random input for [`select_greeting`].
#[derive(Clone, Debug, Default)]
pub struct GreetingPicks {
    last: std::collections::BTreeMap<u8, &'static str>,
    state: u64,
}

impl GreetingPicks {
    /// Draw from 0..n using xorshift64 seeded from the clock.
    fn roll(&mut self, n: u32) -> u32 {
        if self.state == 0 {
            self.state = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9e37_79b9_7f4a_7c15, |d| d.as_nanos() as u64) | 1;
        }
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        if n == 0 { 0 } else { (x % u64::from(n)) as u32 }
    }

    /// The row of one greeting; records it as the record's last pick.
    pub(crate) fn pick(&mut self, class: u16, mode: u8, cycle_index: i32, single: impl Fn(&str) -> bool) -> Option<&'static str> {
        let entry = greeting_set(class).map(|s| s.entry);
        let last = entry.and_then(|e| self.last.get(&e).copied());
        let row = select_greeting(class, mode, cycle_index, last, single, |n| self.roll(n));
        if let (Some(e), Some(r)) = (entry, row) {
            self.last.insert(e, r);
        }
        row
    }
}

/// Click-to-open greeting row for any town NPC across Acts I–V (mode 0).
pub fn click_greeting_row(class: u16) -> Option<&'static str> {
    greeting_sound_for_class(class, 0)
}

impl Greeting {
    /// Installed greeting sound row across Acts I–V for modes 0, 1 and 2.
    pub(crate) fn sound_row(self) -> Option<&'static str> {
        greeting_sound_for_class(self.class, self.mode)
    }
}

/// One confirmed town menu generation owns a pending greeting and its positional voice.
pub struct WindowCue {
    actor: crate::monster_view::ActorKey,
    opened: u32,
    pending: bool,
    pub voice: Option<u64>,
}

impl WindowCue {
    pub fn new(actor: crate::monster_view::ActorKey, opened: u32) -> Self {
        Self { actor, opened, pending: true, voice: None }
    }

    pub fn is_current(&self, actor: Option<crate::monster_view::ActorKey>, opened: u32) -> bool {
        actor == Some(self.actor) && opened == self.opened
    }

    pub fn confirm(&mut self, info: &d2_gs::quest_record::QuestInfo) -> bool {
        if !self.pending || info.unit_type != d2_gs::npc_menu::UNIT_MONSTER || info.unit_guid != self.actor.id.0 {
            return false;
        }
        self.pending = false;
        true
    }
}

/// What one 0x28 asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GreetingStep {
    pub greeting: Option<Greeting>,
    /// The 0x4D class to send.
    pub send: Option<u16>,
}

/// The facts the 0x28 rule reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interaction {
    pub class: u16,
    pub cursor_item: bool,
    /// The last 0x27 of this NPC has a message of type 0 / of type 1.
    pub message_type0: bool,
    pub message_type1: bool,
    /// This NPC is already the interacted one.
    pub same_npc: bool,
}

/// Updated and greeted entries by speech table index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Greetings {
    updated: BTreeSet<usize>,
    greeted: BTreeSet<usize>,
}

impl Greetings {
    /// 0x91: every entry of each id.
    pub fn mark_updated(&mut self, ids: &[u16]) {
        for (i, id) in SPEECH_NPCS.iter().enumerate() {
            if ids.contains(id) {
                self.updated.insert(i);
            }
        }
    }

    /// Process 0x28 for a known NPC.
    pub fn on_interaction(&mut self, at: Interaction) -> GreetingStep {
        if at.cursor_item || at.message_type0 {
            return GreetingStep::default();
        }
        let first = SPEECH_NPCS.iter().position(|&id| id == at.class);
        let has_row = GREETING_CLASSES.binary_search(&at.class).is_ok();
        if at.message_type1 {
            self.greeted.insert(first.unwrap_or(0));
            return GreetingStep { greeting: has_row.then_some(Greeting { class: at.class, mode: 1 }), send: None };
        }
        if SIDE_NPCS.contains(&at.class) || at.same_npc {
            return GreetingStep::default();
        }
        let mut mode = 0;
        if let Some(i) = first {
            if self.updated.remove(&i) {
                mode = 2;
            }
            if !self.greeted.insert(i) {
                return GreetingStep::default();
            }
        }
        if !has_row {
            return GreetingStep::default();
        }
        GreetingStep { greeting: Some(Greeting { class: at.class, mode }), send: (mode == 2).then_some(at.class) }
    }
}

/// S2C 0x2C event 0x12 on unit type 1 plays the approaching quest NPC's mode 1 greeting
/// on the local player. The event targets the player the NPC approaches.
/// The expected repeat interval after arrival is 61 updates of 20 frames each at 25 Hz.
/// Retail timing remains unconfirmed.
pub const NPC_APPROACH_GREETING_EVENT: u16 = 0x12;
/// Countdown after an approach greeting.
pub const APPROACH_GREETING_COUNTER: u32 = 0x3C;
/// Game frames between updates after arrival.
pub const APPROACH_GREETING_THINK_FRAMES: u32 = 0x14;

/// Game frames between two approach greetings: the greeting think plus 60 counting thinks.
pub const fn approach_greeting_period_frames() -> u32 {
    (APPROACH_GREETING_COUNTER + 1) * APPROACH_GREETING_THINK_FRAMES
}

/// Mode 1 approach greeting for an NPC class.
pub fn approach_greeting_row(class: u16) -> Option<&'static str> {
    greeting_sound_for_class(class, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(class: u16) -> Interaction {
        Interaction { class, cursor_item: false, message_type0: false, message_type1: false, same_npc: false }
    }

    #[test]
    fn wire_greeting_follows_the_classic_flags() {
        assert!(GREETING_CLASSES.windows(2).all(|w| w[0] < w[1]));
        let mut g = Greetings::default();
        // Akara (0x94): first menu open greets in mode 0, the second open is silent.
        assert_eq!(g.on_interaction(at(0x94)), GreetingStep { greeting: Some(Greeting { class: 0x94, mode: 0 }), send: None });
        assert_eq!(g.on_interaction(at(0x94)), GreetingStep::default());
        // Charsi (0x9a) updated by 0x91 before the first open: the return greeting and 0x4D once.
        g.mark_updated(&[0x9a]);
        assert_eq!(g.on_interaction(at(0x9a)), GreetingStep { greeting: Some(Greeting { class: 0x9a, mode: 2 }), send: Some(0x9a) });
        g.mark_updated(&[0x9a]);
        // After the first greeting the flag stays cleared: the update is consumed without a greeting.
        assert_eq!(g.on_interaction(at(0x9a)), GreetingStep::default());
        assert_eq!(g.on_interaction(at(0x9a)), GreetingStep::default());
        // Cain (0x92) is a side NPC: no menu greeting; a cursor item or a type 0 message: nothing, flags unchanged.
        g.mark_updated(&[0x93]);
        assert_eq!(g.on_interaction(at(0x92)), GreetingStep::default());
        assert_eq!(g.on_interaction(Interaction { cursor_item: true, ..at(0x93) }), GreetingStep::default());
        assert_eq!(g.on_interaction(Interaction { message_type0: true, ..at(0x93) }), GreetingStep::default());
        // A type 1 message: mode 1, no 0x4D, and the entry's greeting is spent.
        assert_eq!(g.on_interaction(Interaction { message_type1: true, ..at(0x93) }), GreetingStep { greeting: Some(Greeting { class: 0x93, mode: 1 }), send: None });
        assert_eq!(g.on_interaction(at(0x93)), GreetingStep::default());
        // The same NPC again, and a class without a speech entry or greeting row.
        let mut h = Greetings::default();
        assert_eq!(h.on_interaction(Interaction { same_npc: true, ..at(0x96) }), GreetingStep::default());
        assert_eq!(h.on_interaction(at(0x14b)), GreetingStep::default());
        // 0x101 has two entries: 0x91 marks both, the open uses the first.
        h.mark_updated(&[0x101]);
        assert_eq!(h.on_interaction(at(0x101)).send, Some(0x101));
        assert_eq!(h.updated.len(), 1);
    }

    #[test]
    fn greeting_selection_follows_sound_select_npc_greeting() {
        let rolls = |seq: &'static [u32]| {
            let mut i = 0;
            move |n: u32| {
                let r = seq[i % seq.len()] % n;
                i += 1;
                r
            }
        };
        let multi = |_: &str| false;
        // Akara (0x94) mode 0: roll(2) != 0 keeps the greeting, roll(3) != 0 keeps it.
        assert_eq!(select_greeting(0x94, 0, 2, None, multi, rolls(&[1, 1])), Some("akara_greeting_1"));
        // roll(2) == 0: the inactive row; roll(3) != 0 keeps it.
        assert_eq!(select_greeting(0x94, 0, 2, None, multi, rolls(&[0, 1])), Some("akara_greeting_inactive_1"));
        // roll(3) == 0: the time-of-day row of the cycle index (1 morning, 2 and 3 day, 0 / 4 / 5 evening).
        for (cycle, row) in [(1, "akara_greeting_time_1"), (2, "akara_greeting_time_2"), (3, "akara_greeting_time_2"), (0, "akara_greeting_time_3"), (4, "akara_greeting_time_3"), (5, "akara_greeting_time_3")] {
            assert_eq!(select_greeting(0x94, 0, cycle, None, multi, rolls(&[1, 0])), Some(row), "cycle {cycle}");
        }
        // Mode 1 never rolls the inactive row: the first roll is the time-of-day roll.
        assert_eq!(select_greeting(0x94, 1, 2, None, multi, rolls(&[0])), Some("akara_greeting_time_2"));
        assert_eq!(select_greeting(0x94, 1, 2, None, multi, rolls(&[1])), Some("akara_greeting_1"));
        // Mode 2: the return row.
        assert_eq!(select_greeting(0x94, 2, 2, None, multi, rolls(&[0])), Some("akara_greeting_return_hd"));
        // Warriv (no plain greeting): mode 1 always the time of day; mode 0 the inactive row unless roll(3) == 0.
        assert_eq!(select_greeting(0x9b, 1, 1, None, multi, rolls(&[1])), Some("warriv_greeting_time_1"));
        assert_eq!(select_greeting(0xaf, 0, 2, None, multi, rolls(&[0, 1])), Some("warriv_greeting_inactive_1"));
        assert_eq!(select_greeting(0x9b, 0, 2, None, multi, rolls(&[1])), Some("warriv_greeting_time_2"));
        // Act V (Anya 0x200) behaves like Warriv.
        assert_eq!(select_greeting(0x200, 0, 0, None, multi, rolls(&[1])), Some("anya_greeting_time_3"));
        // Halbu (no time-of-day rows): no third roll.
        assert_eq!(select_greeting(0x101, 0, 2, None, multi, rolls(&[0, 0])), Some("halbu_greeting_inactive_1"));
        assert_eq!(select_greeting(0x101, 1, 2, None, multi, rolls(&[0])), Some("halbu_greeting_1"));
        // Every Cain class shares record 4; a class without a record has no greeting.
        for c in [0x92, 0xf4, 0xf5, 0xf6, 0x109, 0x208] {
            assert_eq!(greeting_set(c).map(|s| s.entry), Some(4));
        }
        assert_eq!(select_greeting(0x14b, 0, 2, None, multi, rolls(&[0])), None);
        // The last pick of a single row repeats the whole choice (up to 20 passes); a group row does not.
        let single = |r: &str| r.contains("_time_");
        assert_eq!(select_greeting(0x94, 0, 2, Some("akara_greeting_time_2"), single, rolls(&[1, 0, 1, 1])), Some("akara_greeting_1"));
        assert_eq!(select_greeting(0x94, 0, 2, Some("akara_greeting_1"), single, rolls(&[1, 1, 0, 0])), Some("akara_greeting_1"));
        // Twenty passes that all repeat end with the repeat.
        assert_eq!(select_greeting(0x9b, 1, 2, Some("warriv_greeting_time_2"), single, rolls(&[1])), Some("warriv_greeting_time_2"));
        // Check the record index for every greeting class.
        for &c in &GREETING_CLASSES {
            assert!(greeting_set(c).is_some(), "class {c}");
        }
        let mut picks = GreetingPicks::default();
        for _ in 0..50 {
            let row = picks.pick(0x94, 0, 2, |r| r.contains("_time_")).unwrap();
            assert!(["akara_greeting_1", "akara_greeting_inactive_1", "akara_greeting_time_2"].contains(&row), "{row}");
        }
    }

    #[test]
    fn acts1_to_5_npc_greeting_rows() {
        for &(class, normal, ret) in &[
            (148, "akara_greeting_1", "akara_greeting_return_hd"),
            (154, "charsi_greeting_1", "charsi_greeting_return_hd"),
            (147, "gheed_greeting_1", "gheed_greeting_return_hd"),
            (150, "kashya_greeting_1", "kashya_greeting_return_hd"),
            (155, "warriv_greeting_time_1", "warriv_greeting_return_hd"),
            (265, "cain_greeting_1", "cain_greeting_1"),
            (176, "atma_greeting_1", "atma_greeting_return"),
            (177, "drognan_greeting_1", "drognan_greeting_return"),
            (199, "elzix_greeting_1", "elzix_greeting_1"),
            (178, "fara_greeting_1", "fara_greeting_return"),
            (202, "lysander_greeting_1", "lysander_greeting_return"),
            (200, "geglash_greeting_1", "geglash_greeting_return"),
            (210, "meshif_greeting_1", "meshif_greeting_return"),
            (255, "ormus_greeting_1", "ormus_greeting_return"),
            (254, "alkor_greeting_1", "alkor_greeting_return"),
            (253, "hratli_greeting_1", "hratli_greeting_return"),
            (252, "asheara_greeting_1", "asheara_greeting_return"),
            (297, "natalya_greeting_1", "natalya_greeting_return"),
            (257, "halbu_greeting_1", "halbu_greeting_1"),
            (405, "jamella_old_greeting_1", "jamella_old_greeting_1"),
            (367, "tyrael_greeting_1", "tyrael_greeting_1"),
            (513, "malah_greeting_1", "malah_greeting_return"),
            (511, "larzuk_greeting_1", "larzuk_greeting_return"),
            (515, "qualkehk_greeting_1", "qualkehk_greeting_return"),
            (512, "anya_greeting_1", "anya_greeting_return"),
            (514, "nihlathak_greeting_1", "nihlathak_greeting_return"),
        ] {
            assert_eq!(Greeting { class, mode: 0 }.sound_row(), Some(normal), "class {class} mode 0");
            assert_eq!(Greeting { class, mode: 2 }.sound_row(), Some(ret), "class {class} mode 2");
            assert_eq!(click_greeting_row(class), Some(normal), "click class {class}");
        }
    }

    #[test]
    fn act_five_click_and_dialogue_keep_the_assigned_speaker() {
        for (class, entry, speaker) in [
            (511, 27, "larzuk"), (512, 24, "anya"), (513, 26, "malah"),
            (514, 28, "nihlathak"), (515, 25, "qualkehk"),
        ] {
            let set = greeting_set(class).unwrap();
            assert_eq!(set.entry, entry, "class {class}");
            let choose = |mode, cycle, inactive| select_greeting(
                class, mode, cycle, None, |_| true, |n| if n == 2 && inactive { 0 } else { 1 },
            ).unwrap();
            for mode in [0, 1] {
                for (cycle, time) in [(1, 1), (2, 2), (3, 2), (4, 3)] {
                    assert_eq!(choose(mode, cycle, false), format!("{speaker}_greeting_time_{time}"));
                }
            }
            assert_eq!(choose(0, 1, true), format!("{speaker}_greeting_inactive_1"));
            assert_eq!(choose(2, 1, false), format!("{speaker}_greeting_return"));
        }
    }

    /// Every NPC's click greetings and return greeting are the same person's.
    #[test]
    fn click_greetings_are_the_npcs_own_voice() {
        let voice = |row: &str| row.split("_greeting").next().unwrap().to_owned();
        for class in GREETING_CLASSES {
            let set = greeting_set(class).unwrap();
            let own = voice(greeting_sound_for_class(class, 2).unwrap());
            for row in set.greeting.into_iter().chain(set.inactive).chain(set.time.into_iter().flatten()) {
                assert_eq!(voice(row), own, "class {class}: {row}");
            }
        }
        let time = |class| greeting_set(class).unwrap().time.unwrap()[1];
        assert_eq!([511, 513, 514].map(time), ["larzuk_greeting_time_2", "malah_greeting_time_2", "nihlathak_greeting_time_2"]);
    }

    #[test]
    fn approach_greeting_event_and_period_follow_the_server_ai() {
        assert_eq!(NPC_APPROACH_GREETING_EVENT, 0x12);
        // 61 thinks of 20 frames: 1220 frames, 48.8 s at 25 frames per second.
        assert_eq!(approach_greeting_period_frames(), 1220);
        assert_eq!(approach_greeting_row(0x9b), Some("warriv_greeting_time_1"));
        assert_eq!(approach_greeting_row(0x94), Some("akara_greeting_1"));
        assert_eq!(approach_greeting_row(9999), None);
    }
}
