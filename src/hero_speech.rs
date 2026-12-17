//! Full-bag speech and chat.
//!
//! Each refused pickup replays the item drop. At most once every two seconds, play a random
//! carry line and post the same text as `<CharName> says: <line>` in Game chat. Both start
//! with the drop, without an extra delay.
//! - SOURCE (installed D2R tables, read 2026-12-08):
//!   - `sounds.txt` `<class>_cantcarry_1` (event 23, `item_sounds::voice_row`) redirects to `<class>_cantcarry_hd1`,
//!     `Group Size` 2: `_hd1` plays `common\<cls>\<cls>_cantcarry[more].flac`, `_hd2` plays
//!     `common\<cls>\<cls>_overburdened.flac`. The mixer's group selector picks the member.
//!   - `vo.json` keys are the file stems: `sor_cantcarrymore` "I can't carry anymore.", `sor_overburdened`
//!     "I am overburdened." (also `ama_`, `ass_`, `bar_`, `dru_`, `nec_`, `pal_`, `war_`). HYPOTHESIS: D2R names a
//!     voice file's subtitle by its stem (every carry line of the 8 classes matches).
//!   - `ui.json` `DialogSpeakerFormatString` "%s says: %s".
//! - Colour: the retail chat line measures (200, 180, 120), the installed `$FontColorGoldYellow` (199, 179, 119) of
//!   `TooltipStyle.UniqueColor`, which the chat window reaches through colour index 4 (`code_tint('4')`). Which
//!   index D2R itself uses is a HYPOTHESIS.
//! - Route the line to the Game filter via `LineKind::Chat`.
//! - `D2R_HERO_SPEECH=0` restores the plain event-23 voice (no chat line, the 3 s repeat gate).

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use d2_mod::hooks::{UiSubtitle, UiSubtitlePayload};
use d2_mod::{HookPoint, HookRegistry};

use crate::wire::strings::{format, ClassicStrings, LANGUAGE};

/// Suppress repeat speech and chat during this interval.
pub const SPEECH_COOLDOWN: Duration = Duration::from_secs(2);
/// The chat colour index of the line (module note).
pub const SPEECH_COLOR: u8 = 4;
/// The installed voice subtitle table.
pub const VO_STRINGS: &str = "data/local/lng/strings/vo.json";

/// The speech switch (`D2R_HERO_SPEECH=0` off).
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_HERO_SPEECH").map_or(true, |v| v.trim() != "0"))
}

/// The cooldown of one speech line.
#[derive(Debug, Default)]
pub struct Cooldown {
    last: Option<Instant>,
}

impl Cooldown {
    /// True (and armed) when the last line is at least [`SPEECH_COOLDOWN`] old; a refused try does not re-arm it.
    pub fn try_speak(&mut self, now: Instant) -> bool {
        if self.last.is_some_and(|t| now.saturating_duration_since(t) < SPEECH_COOLDOWN) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// The session's full-bag speech cooldown (one game session per process).
pub fn full_bag_cooldown() -> &'static Mutex<Cooldown> {
    static C: OnceLock<Mutex<Cooldown>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Cooldown::default()))
}

/// The subtitle key of a played voice file: its file stem (`common\sorceress\sor_overburdened.flac` ->
/// `sor_overburdened`).
pub fn subtitle_key(path: &str) -> Option<&str> {
    let name = path.rsplit(['/', '\\']).next()?;
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    (!stem.is_empty()).then_some(stem)
}

/// The installed `vo.json` text by key (read once from the active game files; empty without them).
pub fn vo_strings() -> &'static ClassicStrings {
    static VO: OnceLock<ClassicStrings> = OnceLock::new();
    static EMPTY: OnceLock<ClassicStrings> = OnceLock::new();
    let Some(files) = d2r_assets::gamefiles::active() else {
        return EMPTY.get_or_init(ClassicStrings::default);
    };
    VO.get_or_init(|| {
        let mut vo = ClassicStrings::default();
        if let Err(e) = files.read(VO_STRINGS).map_err(|e| e.to_string()).and_then(|b| vo.add_table(&b, LANGUAGE)) {
            eprintln!("hero speech: {VO_STRINGS} not read: {e}");
        }
        vo
    })
}

/// The chat line "<name> says: <line>" from the installed speaker format; None without the format or the line.
pub fn speech_line(speaker_format: Option<&str>, name: &str, line: Option<&str>) -> Option<String> {
    let (template, line) = (speaker_format?, line?);
    let name = name.trim();
    (!name.is_empty()).then(|| format(template, &[name, line]))
}

/// Runs the `ui.subtitle` hooks over one subtitle line; None when a hook cancelled, suppressed or blanked it.
///
/// With no `ui.subtitle` hook registered it returns `text` untouched, without building a payload.
pub fn hooked_subtitle(hooks: &HookRegistry, voice_key: &str, speaker: &str, text: String) -> Option<String> {
    if !hooks.has_hooks(UiSubtitle::ID) {
        return Some(text);
    }
    let mut payload = UiSubtitlePayload {
        text,
        speaker: Some(speaker.to_owned()),
        duration_ms: 0,
        suppress: false,
        voice_key: Some(voice_key.to_owned()),
    };
    let report = hooks.dispatch::<UiSubtitle>(&mut payload);
    if !report.errors.is_empty() {
        crate::mods::record_dispatch_errors(&report);
    }
    (!report.cancelled && !payload.suppress && !payload.text.trim().is_empty()).then_some(payload.text)
}

/// The chat line of a voice subtitle after the `ui.subtitle` hooks: [`speech_line`] of `vo_text` (the `vo.json` text of
/// `voice_key`), then [`hooked_subtitle`]. None without the key, the text or the format, or when a hook dropped it.
pub fn subtitle_line(
    hooks: &HookRegistry,
    speaker_format: Option<&str>,
    name: &str,
    voice_key: Option<&str>,
    vo_text: Option<&str>,
) -> Option<String> {
    let key = voice_key?;
    let text = speech_line(speaker_format, name, vo_text)?;
    hooked_subtitle(hooks, key, name.trim(), text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{HookFlow, Phase};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_cooldown_lets_one_line_through_every_two_seconds() {
        let t0 = Instant::now();
        let mut c = Cooldown::default();
        assert!(c.try_speak(t0));
        assert!(!c.try_speak(t0 + Duration::from_millis(500)), "a click within 2 s only replays the drop");
        assert!(!c.try_speak(t0 + Duration::from_millis(1990)), "a refused try does not re-arm the cooldown");
        assert!(c.try_speak(t0 + Duration::from_millis(2000)));
        assert!(!c.try_speak(t0 + Duration::from_millis(3000)));
    }

    #[test]
    fn the_subtitle_is_named_by_the_played_file_stem() {
        assert_eq!(subtitle_key(r"data\hd\global\sfx\common\sorceress\sor_overburdened.flac"), Some("sor_overburdened"));
        assert_eq!(subtitle_key("common/assassin/ass_cantcarrymore.flac"), Some("ass_cantcarrymore"));
        assert_eq!(subtitle_key(""), None);
    }

    #[test]
    fn the_chat_line_uses_the_installed_speaker_format() {
        let f = Some("%s says: %s");
        assert_eq!(speech_line(f, "Liz", Some("I am overburdened.")).as_deref(), Some("Liz says: I am overburdened."));
        assert_eq!(speech_line(None, "Liz", Some("x")), None, "no installed format, no invented text");
        assert_eq!(speech_line(f, "Liz", None), None);
        assert_eq!(speech_line(f, " ", Some("x")), None);
    }

    /// Installed data: every class's two carry files have a `vo.json` line, and the two lines are the retail ones.
    #[test]
    fn installed_carry_lines_resolve_for_every_class() {
        let files = d2r_assets::gamefiles::require();
        let mut vo = ClassicStrings::default();
        vo.add_table(&files.read(VO_STRINGS).expect("vo.json"), LANGUAGE).unwrap();
        for stem in ["ama_cantcarry", "ass_cantcarrymore", "bar_cantcarry", "dru_cantcarrymore", "nec_cantcarry", "pal_cantcarry", "sor_cantcarrymore", "war_cantcarry"] {
            assert_eq!(vo.key(stem), Some("I can't carry anymore."), "{stem}");
        }
        for cls in ["ama", "ass", "bar", "dru", "nec", "pal", "sor", "war"] {
            assert_eq!(vo.key(&format!("{cls}_overburdened")), Some("I am overburdened."), "{cls}");
        }
    }

    #[test]
    fn no_subtitle_hook_returns_the_text_without_a_payload() {
        let hooks = HookRegistry::new();
        assert_eq!(hooked_subtitle(&hooks, "k", "Liz", "Hi.".to_owned()).as_deref(), Some("Hi."));
        // A hook on another point leaves the fast path alone.
        let other = HookRegistry::new();
        let seen = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&seen);
        other.register::<d2_mod::hooks::InputAction, _>("t", Phase::Before, 0, move |_| {
            n.fetch_add(1, Ordering::Relaxed);
            HookFlow::Continue
        });
        assert_eq!(hooked_subtitle(&other, "k", "Liz", "Hi.".to_owned()).as_deref(), Some("Hi."));
        assert_eq!(seen.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn the_payload_carries_voice_key_speaker_and_text() {
        let hooks = HookRegistry::new();
        let seen = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&seen);
        hooks.register::<UiSubtitle, _>("t", Phase::Before, 0, move |p| {
            *slot.lock().unwrap() = Some(p.clone());
            HookFlow::Continue
        });
        assert_eq!(hooked_subtitle(&hooks, "sor_overburdened", "Liz", "Liz says: x".to_owned()).as_deref(), Some("Liz says: x"));
        let p = seen.lock().unwrap().take().expect("hook ran");
        assert_eq!(p.voice_key.as_deref(), Some("sor_overburdened"));
        assert_eq!(p.speaker.as_deref(), Some("Liz"));
        assert_eq!((p.text.as_str(), p.duration_ms, p.suppress), ("Liz says: x", 0, false));
    }

    #[test]
    fn cancel_or_suppress_or_a_blank_text_drops_the_line() {
        let cancel = HookRegistry::new();
        cancel.register::<UiSubtitle, _>("t", Phase::Before, 0, |_| HookFlow::Cancel);
        assert_eq!(hooked_subtitle(&cancel, "k", "Liz", "Hi.".to_owned()), None);

        let suppress = HookRegistry::new();
        suppress.register::<UiSubtitle, _>("t", Phase::Before, 0, |p| {
            p.suppress = true;
            HookFlow::Continue
        });
        assert_eq!(hooked_subtitle(&suppress, "k", "Liz", "Hi.".to_owned()), None);

        let blank = HookRegistry::new();
        blank.register::<UiSubtitle, _>("t", Phase::Before, 0, |p| {
            p.text = "  ".to_owned();
            HookFlow::Continue
        });
        assert_eq!(hooked_subtitle(&blank, "k", "Liz", "Hi.".to_owned()), None);
    }

    #[test]
    fn a_hook_replaces_the_displayed_text() {
        let hooks = HookRegistry::new();
        hooks.register::<UiSubtitle, _>("t", Phase::Before, 0, |p| {
            p.text = p.text.to_uppercase();
            HookFlow::Continue
        });
        assert_eq!(hooked_subtitle(&hooks, "k", "Liz", "Hi.".to_owned()).as_deref(), Some("HI."));
    }

    #[test]
    fn the_subtitle_line_needs_key_text_and_format_then_runs_the_hooks() {
        let hooks = HookRegistry::new();
        let f = Some("%s says: %s");
        assert_eq!(subtitle_line(&hooks, f, "Liz", Some("k"), Some("Hi.")).as_deref(), Some("Liz says: Hi."));
        assert_eq!(subtitle_line(&hooks, f, "Liz", None, Some("Hi.")), None);
        assert_eq!(subtitle_line(&hooks, f, "Liz", Some("k"), None), None);
        assert_eq!(subtitle_line(&hooks, None, "Liz", Some("k"), Some("Hi.")), None);
        hooks.register::<UiSubtitle, _>("t", Phase::Before, 0, |p| {
            p.text = format!("{}!", p.text);
            HookFlow::Continue
        });
        assert_eq!(subtitle_line(&hooks, f, " Liz ", Some("k"), Some("Hi.")).as_deref(), Some("Liz says: Hi.!"));
    }
}
