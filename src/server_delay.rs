//! Skill delays on the 1.14d server (skills.txt `delay`, state 121). The reference for these rules is MIT-licensed.
//!
//! The server blocks a player skill (code 8) if state 121 is active and the skill's `delay`
//! evaluates above zero. The state starts at the skill's do-event and lasts `delay` frames.
//! A refused press brings no 0x5A, mode or state update on the 1.14d wire, so the client
//! withholds the press because it cannot rely on a response to undo the effect.
//!
//! The installed D2R `skills.txt` has no `delay` column: D2R 2.4 split it into `localdelay` / `globaldelay`, with
//! other values, and dropped it from skills the 1.14d server still delays (Armageddon 249 and Hurricane 250: 150
//! frames, 6 s; Hydra 62: 40; Werewolf 223 / Werebear 228 / Dragon Flight 275: 25). The 1.14d values are the
//! `delay` cells of d2-compat's `LATER_BUILD.balance.gameplay` `skills` rules (the pinned d2-proto revision): its
//! classic profile restores an empty `delay` column and sets those cells, so every other skill has no 1.14d delay.
//! In classic mode `D2R_SERVER_DELAY=0` restores the installed columns. Native D2R and an overlaid skills.txt skip this.

use std::collections::HashMap;

/// `D2R_SERVER_DELAY=0`: the installed D2R `delay` / `localdelay` columns decide, as before cast-guard 1212.
pub fn server_delay_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SERVER_DELAY").map_or(true, |v| v.trim() != "0"))
}

/// One skill's 1.14d `delay` cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delay {
    /// A number of 25 Hz frames (0: no delay).
    Frames(u32),
    /// A calc the client does not evaluate; non-empty and not "0", so taken as above 0 (no local timer).
    Calc,
}

impl Delay {
    fn of(cell: &str) -> Self {
        let cell = cell.trim();
        if cell.is_empty() {
            return Self::Frames(0);
        }
        match cell.parse::<i64>() {
            Ok(v) => Self::Frames(u32::try_from(v.max(0)).unwrap_or(u32::MAX)),
            Err(_) => Self::Calc,
        }
    }

    /// State 121 blocks this skill when its calculated delay is positive.
    pub fn delayed(self) -> bool {
        !matches!(self, Self::Frames(0))
    }

    pub fn frames(self) -> u32 {
        match self {
            Self::Frames(f) => f,
            Self::Calc => 0,
        }
    }
}

/// The 1.14d `delay` of every installed skills.txt row, by skill id (row index, `*Id` checked by the caller's table).
#[derive(Clone, Debug, Default)]
pub struct ServerDelays {
    by_skill: HashMap<u16, Delay>,
    /// Rule rows the installed table lacks (`row #nth`), for the log.
    pub missed: Vec<String>,
}

impl ServerDelays {
    /// From the installed skills.txt text and d2-compat's 1.14d `skills` rules.
    pub fn from_installed(text: &str) -> Result<Self, String> {
        let rules = d2_compat::LATER_BUILD.balance.gameplay.iter().filter(|t| t.table == "skills");
        let cells: Vec<(&str, u16, &str)> = rules
            .flat_map(|t| t.rows.iter())
            .filter_map(|(row, nth, cells)| cells.iter().find(|(c, _)| c.eq_ignore_ascii_case("delay")).map(|(_, v)| (*row, *nth, *v)))
            .collect();
        Self::parse(text, &cells)
    }

    /// `rules`: (row key = skills.txt `skill`, which row of that name from 1, the 1.14d `delay` cell).
    pub fn parse(text: &str, rules: &[(&str, u16, &str)]) -> Result<Self, String> {
        if rules.is_empty() {
            return Err("d2-compat has no 1.14d skills delay rules".into());
        }
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().ok_or("skills.txt: empty")?.split('\t').map(str::trim).collect();
        let col = |name: &str| header.iter().position(|h| h.eq_ignore_ascii_case(name)).ok_or_else(|| format!("skills.txt: no column {name}"));
        let (name_col, id_col) = (col("skill")?, col("*Id")?);
        let mut names: Vec<(String, u16)> = Vec::new();
        for (index, line) in lines.filter(|l| !l.trim().is_empty()).enumerate() {
            let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
            let skill = u16::try_from(index).map_err(|_| "skills.txt: too many rows")?;
            if cells.get(id_col).and_then(|c| c.parse::<u16>().ok()) != Some(skill) {
                return Err(format!("skills.txt row {index}: *Id is not the row index"));
            }
            names.push((cells.get(name_col).copied().unwrap_or("").to_ascii_lowercase(), skill));
        }
        // The classic profile: an empty `delay` everywhere, then the rule cells.
        let mut by_skill: HashMap<u16, Delay> = names.iter().map(|(_, s)| (*s, Delay::Frames(0))).collect();
        let mut missed = Vec::new();
        for (row, nth, cell) in rules {
            let wanted = row.trim().to_ascii_lowercase();
            match names.iter().filter(|(n, _)| *n == wanted).nth(usize::from(*nth).saturating_sub(1)) {
                Some((_, skill)) => {
                    by_skill.insert(*skill, Delay::of(cell));
                }
                None => missed.push(format!("{row} #{nth}")),
            }
        }
        Ok(Self { by_skill, missed })
    }

    pub fn get(&self, skill: u16) -> Option<Delay> {
        self.by_skill.get(&skill).copied()
    }

    /// Skills the 1.14d server delays, ascending.
    pub fn delayed(&self) -> Vec<u16> {
        let mut v: Vec<u16> = self.by_skill.iter().filter(|(_, d)| d.delayed()).map(|(s, _)| *s).collect();
        v.sort_unstable();
        v
    }
}

/// `D2R_SKILL_DELAY_CONFIRM=0`: the local timer runs its full `delay` even when the server never confirms the
/// cast with state 121 (the ZIP 44 timer as it was).
pub fn confirm_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SKILL_DELAY_CONFIRM").map_or(true, |v| v.trim() != "0"))
}

/// How long after a delayed cast's send the client waits for the server's state 121 before it stops holding the
/// next delayed press: the cast's own mode length (the do-event comes within it) plus the AUTHORED attribution
/// window for a server answer ([`crate::casts::REFUSAL_WINDOW_MS`]).
pub fn confirm_window_ms(cycle_ms: Option<u64>) -> u64 {
    cycle_ms.unwrap_or(crate::casts::REFUSAL_WINDOW_MS) + crate::casts::REFUSAL_WINDOW_MS
}

/// The local delay timer between a delayed cast's send and the server's state 121: it holds while `now < until`,
/// and, without the server's 121 seen since the send, only until `confirm_by` (a cast the server did not take puts
/// no 121 on, and the next press must not wait out a delay that never started). Once 121 is seen the server's state
/// decides; its end clears the timer (`play.rs` `sync_skill_delay_state`).
pub fn local_delay_holds(now: u64, until: u64, confirm_by: u64, server_seen: bool, confirm: bool) -> bool {
    now < until && (server_seen || !confirm || now < confirm_by)
}

/// The installed table's 1.14d delays, once per process (None before the game files are open, or on a read error).
pub fn installed(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Option<&'static ServerDelays> {
    installed_for(crate::ruleset::d2r(), d2r_assets::gamefiles::is_overlay(crate::casts::SKILLS), read)
}

fn installed_for(d2r: bool, skills_overlaid: bool, read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Option<&'static ServerDelays> {
    // Native D2R and an overlaid table keep their own delay columns, which the callers have already read.
    if d2r || skills_overlaid {
        return None;
    }
    static DELAYS: std::sync::OnceLock<Option<ServerDelays>> = std::sync::OnceLock::new();
    DELAYS
        .get_or_init(|| {
            let text = read(crate::casts::SKILLS).map_err(|e| format!("skills.txt: {e}"));
            match text.and_then(|t| ServerDelays::from_installed(&String::from_utf8_lossy(&t))) {
                Ok(d) => {
                    eprintln!("casts: 1.14d skill delays (d2-compat) for skills {:?}; rules missing in the installed table: {:?}", d.delayed(), d.missed);
                    Some(d)
                }
                Err(e) => {
                    eprintln!("casts: no 1.14d skill delays ({e}); the installed D2R delay columns decide");
                    None
                }
            }
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSV: &str = "skill\t*Id\tlocaldelay\tglobaldelay\n\
        Attack\t0\t\t\n\
        Valkyrie\t1\t15\t\n\
        Fire Bolt\t2\t\t\n\
        Armageddon\t3\t\t\n\
        Wearwolf\t4\t\t25\n\
        Odd\t5\t\t\n";

    #[test]
    fn native_skill_delays_skip_classic_loader() {
        assert!(installed_for(true, false, |_| panic!("unexpected read of classic overlay")).is_none());
    }

    #[test]
    fn overlaid_skills_table_skips_classic_delay_overlay() {
        use crate::casts::SkillCosts;
        use crate::ui::skill_use::UseTable;

        assert!(installed_for(false, true, |_| panic!("unexpected read of classic overlay")).is_none());
        let mut tsv = String::from(
            "skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\tInGame\taura\tscroll\tstartmana\tlocaldelay\tglobaldelay\n",
        );
        let cells = [("40", ""), ("max((200-(ulvl*4)),0)", ""), ("par5", ""), ("", "25"), ("", "")];
        for (id, (local, global)) in cells.iter().enumerate() {
            tsv.push_str(&format!("synthetic{id}\t{id}\t0\t0\t8\t0\t0\t0\t0\t0\t1\t0\t0\t0\t{local}\t{global}\n"));
        }
        let guard = SkillCosts::parse(&tsv).unwrap();
        let hud = UseTable::parse(&tsv).unwrap();
        let ids = [0u16, 1, 2, 3, 4];
        assert_eq!(ids.map(|id| guard.row(id).unwrap().has_delay), [true, true, true, true, false]);
        assert_eq!(ids.map(|id| hud.row(id).unwrap().has_delay), [true, true, true, true, false]);
        assert_eq!(ids.map(|id| guard.row(id).unwrap().delay_ticks), [40, 0, 0, 25, 0]);
        // What the overlay would have done to the same table: rows outside its names lose their delay.
        let classic = ServerDelays::parse(&tsv, &[("synthetic4", 1, "150")]).unwrap();
        let wiped = guard.with_server_delays(&classic);
        assert_eq!(ids.map(|id| wiped.row(id).unwrap().has_delay), [false, false, false, false, true]);
    }

    #[test]
    fn native_skill_delays_keep_installed_guard_and_hud_rows() {
        use crate::casts::SkillCosts;
        use crate::ui::skill_use::UseTable;
        use d2r_assets::item_catalog::CatalogFiles;

        d2r_assets::gamefiles::require();
        let files = d2r_assets::gamefiles::active().expect("game files");
        let read = |rel: &str| CatalogFiles::read(files, rel);
        let classic = installed_for(false, false, read).expect("classic overlay");
        assert!(installed_for(true, false, read).is_none(), "must not reuse cached classic delays");
        assert!(installed_for(false, true, read).is_none(), "an overlaid table must not reuse cached classic delays");
        let guard = SkillCosts::load(read).unwrap();
        let hud = UseTable::load(read).unwrap();
        // Valkyrie, Hydra, Armageddon, Hurricane, Summon Goatman and Apocalypse.
        let ids = [32, 62, 249, 250, 373, 401];
        let installed = [15, 0, 0, 0, 15, 45];
        assert_eq!(ids.map(|id| guard.row(id).unwrap().delay_ticks), installed);
        assert_eq!(ids.map(|id| hud.row(id).unwrap().has_delay), installed.map(|ticks| ticks > 0));
        let guard = guard.with_server_delays(classic);
        let hud = hud.with_server_delays(classic);
        let expected = [150, 40, 150, 150, 0, 0];
        assert_eq!(ids.map(|id| guard.row(id).unwrap().delay_ticks), expected);
        assert_eq!(ids.map(|id| hud.row(id).unwrap().has_delay), expected.map(|ticks| ticks > 0));
    }

    /// The classic profile: only the rule cells delay; the D2R `localdelay` / `globaldelay` play no part.
    #[test]
    fn rule_cells_replace_the_d2r_delay_columns() {
        let rules = [("Valkyrie", 1, "150"), ("Armageddon", 1, "150"), ("wearwolf", 1, "25"), ("Odd", 1, "lvl*2"), ("Gone", 1, "9")];
        let d = ServerDelays::parse(TSV, &rules).unwrap();
        assert_eq!(d.get(1), Some(Delay::Frames(150)));
        assert_eq!(d.get(3), Some(Delay::Frames(150)));
        assert_eq!(d.get(4), Some(Delay::Frames(25)));
        assert_eq!(d.get(2), Some(Delay::Frames(0)));
        assert_eq!(d.get(5), Some(Delay::Calc));
        assert!(Delay::Calc.delayed() && Delay::Calc.frames() == 0);
        assert_eq!(d.delayed(), vec![1, 3, 4, 5]);
        assert_eq!(d.missed, vec!["Gone #1".to_string()]);
        assert!(ServerDelays::parse(TSV, &[]).is_err());
    }

    /// Check the pinned 1.14d delays, including Armageddon and Hurricane (150 frames, 6 s)
    /// and skills that no longer have a delay in D2R.
    #[test]
    fn pinned_d2_compat_rules_hold_the_classic_delays() {
        let mut want: HashMap<&str, &str> =
            [("Armageddon", "150"), ("Hurricane", "150"), ("Hydra", "40"), ("Frozen Orb", "25"), ("Valkyrie", "150"), ("Meteor", "30"), ("Blizzard", "45")].into();
        for t in d2_compat::LATER_BUILD.balance.gameplay.iter().filter(|t| t.table == "skills") {
            for (row, _, cells) in t.rows {
                if let Some((_, v)) = cells.iter().find(|(c, _)| *c == "delay")
                    && let Some(w) = want.remove(row)
                {
                    assert_eq!(*v, w, "{row}");
                }
            }
        }
        assert!(want.is_empty(), "rules without a delay cell: {want:?}");
    }

    /// Armageddon sent at 1000 ms (150 frames = 6 s, mode 720 ms): before the server's 121 the next delayed press
    /// waits; with 121 seen it waits the whole timer; without any 121 the timer lets go after the confirm window.
    #[test]
    fn local_delay_waits_for_the_server_confirmation() {
        let (sent, until) = (1000, 1000 + 150 * crate::casts::HELD_FRAME_MS);
        let confirm_by = sent + confirm_window_ms(Some(720));
        assert_eq!(confirm_by, 1000 + 720 + 1000);
        assert_eq!(confirm_window_ms(None), 2000);
        assert!(local_delay_holds(1300, until, confirm_by, false, true));
        assert!(local_delay_holds(2700, until, confirm_by, false, true));
        assert!(!local_delay_holds(2721, until, confirm_by, false, true));
        assert!(local_delay_holds(6900, until, confirm_by, true, true));
        assert!(!local_delay_holds(7000, until, confirm_by, true, true));
        assert!(local_delay_holds(6900, until, confirm_by, false, false));
    }
}
