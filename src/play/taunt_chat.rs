//! Format the monster taunt chat line when a boss speaks.
//!
//! - SOURCE (installed tables): sounds.txt `monster_andariel_taunt_1` redirects to `monster_andariel_taunt_hd1`
//!   (Group Size 2: `andarieltaunt1.flac` / `andarieltaunt2.flac`, channel `vo/eax/boss-dialog_hd`). `vo.json` keys
//!   `andarieltaunt1` "Die, maggot!" and `andarieltaunt2` "Fear me!" equal those file stems. ui.json
//!   `DialogSpeakerFormatString` is "%s says: %s".
//! - HYPOTHESIS: D2R prints the subtitle of a started boss-dialog voice row as `DialogSpeakerFormatString` with the
//!   speaking monster's name and the `vo.json` text of the played file stem, as it does for the hero's own lines
//!   (`crate::hero_speech`, whose subtitle helpers, colour and [Game] chat line this module reuses). The subtitle
//!   follows the group member that actually started, so "Fear me!" shows when the second variant plays.
//!
//! Off: `D2R_TAUNT_CHAT=0`.
use std::sync::{Mutex, OnceLock};

pub(crate) const OFF_ENV: &str = "D2R_TAUNT_CHAT";
const BOSS_DIALOG: &str = "vo/eax/boss-dialog";

static STARTED: Mutex<Option<String>> = Mutex::new(None);

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(OFF_ENV).map_or(true, |v| v.trim() != "0"))
}

/// The `vo.json` key of a started row: the lower-case file stem of `path` when `channel` is a boss-dialog channel.
pub(crate) fn vo_key(channel: &str, path: &str) -> Option<String> {
    if !channel.to_ascii_lowercase().starts_with(BOSS_DIALOG) {
        return None;
    }
    crate::hero_speech::subtitle_key(path).map(str::to_ascii_lowercase)
}

/// A voice row started on `channel` from `path`.
pub(crate) fn note_started(channel: &str, path: &str) {
    if let Some(key) = vo_key(channel, path)
        && let Ok(mut slot) = STARTED.lock()
    {
        *slot = Some(key);
    }
}

/// The boss-dialog key noted since the last call.
pub fn take_started() -> Option<String> {
    STARTED.lock().ok()?.take()
}

/// The chat line for `speaker` saying the boss-dialog line `key`; None without its installed text or format.
pub fn line(speaker: &str, key: &str) -> Option<String> {
    use crate::hero_speech as speech;
    let format = crate::wire::strings::ClassicStrings::installed().key("DialogSpeakerFormatString");
    line_with(d2_mod::global_hooks(), format, speaker, key, speech::vo_strings().key(key))
}

/// [`line`] from explicit texts and hooks: the subtitle goes through the `ui.subtitle` hooks, which may drop or rewrite it.
pub(crate) fn line_with(
    hooks: &d2_mod::HookRegistry,
    format: Option<&str>,
    speaker: &str,
    key: &str,
    vo_text: Option<&str>,
) -> Option<String> {
    crate::hero_speech::subtitle_line(hooks, format, speaker, Some(key), vo_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boss_dialog_rows_give_their_file_stem() {
        assert_eq!(vo_key("vo/eax/boss-dialog_hd", "act1\\monster\\andarieltaunt1.flac").as_deref(), Some("andarieltaunt1"));
        assert_eq!(vo_key("vo/eax/boss-dialog_sd", "data/hd/global/sfx/act1/monster/AndarielTaunt2.flac").as_deref(), Some("andarieltaunt2"));
        assert_eq!(vo_key("vo/eax/player-dialog_sd", "act1\\sorceress\\sor_act1_complete_andariel.flac"), None);
        assert_eq!(vo_key("sfx/monster", "andarieltaunt1.flac"), None);
    }

    #[test]
    fn a_noted_key_is_taken_once() {
        let _ = take_started();
        note_started("vo/eax/boss-dialog_hd", "act1/monster/andarieltaunt1.flac");
        note_started("vo/eax/player-dialog_sd", "act1/sorceress/x.flac");
        assert_eq!(take_started().as_deref(), Some("andarieltaunt1"));
        assert_eq!(take_started(), None);
    }

    #[test]
    fn the_taunt_subtitle_runs_the_ui_subtitle_hooks() {
        use d2_mod::hooks::UiSubtitle;
        use d2_mod::{HookFlow, HookRegistry, Phase};
        let f = Some("%s says: %s");
        let hooks = HookRegistry::new();
        assert_eq!(line_with(&hooks, f, "Baal", "baallaugh", Some("Ha!")).as_deref(), Some("Baal says: Ha!"));
        let seen = std::sync::Arc::new(Mutex::new(None));
        let slot = std::sync::Arc::clone(&seen);
        hooks.register::<UiSubtitle, _>("t", Phase::Before, 0, move |p| {
            *slot.lock().unwrap() = Some((p.voice_key.clone(), p.speaker.clone()));
            p.text = p.text.replace("Ha!", "Hee!");
            HookFlow::Continue
        });
        assert_eq!(line_with(&hooks, f, "Baal", "baallaugh", Some("Ha!")).as_deref(), Some("Baal says: Hee!"));
        assert_eq!(seen.lock().unwrap().take(), Some((Some("baallaugh".to_owned()), Some("Baal".to_owned()))));
        let cancel = HookRegistry::new();
        cancel.register::<UiSubtitle, _>("t", Phase::Before, 0, |_| HookFlow::Cancel);
        assert_eq!(line_with(&cancel, f, "Baal", "baallaugh", Some("Ha!")), None);
    }

    #[test]
    fn the_line_uses_the_speaker_format() {
        let line = crate::hero_speech::speech_line(Some("%s says: %s"), "Andariel", Some("Die, maggot!"));
        assert_eq!(line.as_deref(), Some("Andariel says: Die, maggot!"));
    }
}
