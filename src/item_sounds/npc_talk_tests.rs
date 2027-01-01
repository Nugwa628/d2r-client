//! Shared fixture: the NPC Talk line voice guard (sound, 2026-11-27).
//!
//! What it drives, as play.rs does:
//! - stash-panel's real `NpcMenuSession` Talk path (`talk`, `talk_choose`, `speech_done`, `cancel`) and the real
//!   `TalkTexts` join;
//! - `ItemSounds::npc_talk_with` once or more per pass, on a real mixer.
//!
//! AUTHORED, no game data:
//! - `vo.json`, `metadata-audio-vo.json` and sounds.txt rows are generated from the staged Akara and Warriv records'
//!   keys, in the installed column layout and the installed pairing pattern: an SD row redirecting to its HD row,
//!   both with the line's file stem, `Group Size` 0, `Stop Inst` 1.
//! - The WAVE is authored. GUIDs and seeds are PLACEHOLDERS.
//! - Warriv's general introduction names a voice stem that no row has, to cover the case with no fallback.

use std::cell::Cell;

use super::npc_talk::{talk_row, NpcSpeech, SaidLine, TalkVoiceEvent};
use super::*;
use crate::npc_menu_view::talk::TalkTexts;
use d2r_audio::items::ItemTables;
use d2r_audio::tables::{Bank, Tsv};
use d2_gs::npc_menu::talk::{talk_of, TalkFacts, TalkRow};
use d2_gs::npc_menu::{NpcInfo, NpcMenuSession};

const AKARA: u32 = 40;
const WARRIV: u32 = 41;
/// The Warriv line whose voice stem has no sounds.txt row.
const NO_ROW_KEY: &str = "WarrivAct1IntroGossip1";

fn wave() -> Vec<u8> {
    let frames = 2000usize;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + frames as u32 * 4).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&44100u32.to_le_bytes());
    out.extend_from_slice(&176400u32.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(frames as u32 * 4).to_le_bytes());
    for i in 0..frames {
        let v = ((i % 64) as i16 - 32) * 512;
        out.extend_from_slice(&v.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// The staged keys of Akara (148) and Warriv (155), each once, with the speaker folder.
fn keys() -> Vec<(&'static str, &'static str)> {
    let mut out: Vec<(&'static str, &'static str)> = Vec::new();
    for (npc, folder) in [(148u16, "akara"), (155, "warriv")] {
        for line in talk_of(npc).unwrap().lines {
            if !out.iter().any(|(k, _)| *k == line.key) {
                out.push((line.key, folder));
            }
        }
    }
    out
}

/// Authored `vo.json` / `metadata-audio-vo.json` (installed layout) and sounds.txt rows for those keys.
fn authored() -> (TalkTexts, Bank) {
    let keys = keys();
    let mut vo = Vec::new();
    let mut meta = Vec::new();
    let mut rows = Vec::new();
    for (i, (key, folder)) in keys.iter().enumerate() {
        vo.push(serde_json::json!({"id": i, "Key": key, "enUS": format!("{i}Fixture line {i}."), "deDE": format!("{i}Fixturzeile.")}));
        let stem = if *key == NO_ROW_KEY { "war_fixture_no_row".to_owned() } else { key.to_ascii_lowercase() };
        meta.push(serde_json::json!({"Id": i, "Speaker": folder, "AudioFileName": format!("{stem}.wav")}));
        if *key != NO_ROW_KEY {
            let file = format!("act1\\{folder}\\{stem}.wav");
            rows.push(format!("{key}|{}|{key}_hd|vo/eax/dialog_sd|{file}|1|0|210|210|100|100|0|0|0|0|0|0|1|0|0|255", 2 * i));
            rows.push(format!("{key}_hd|{}||vo/eax/dialog_hd|{file}|1|0|210|210|100|100|0|0|0|0|0|0|1|0|0|255", 2 * i + 1));
        }
    }
    // the stems of the refused joins (talk_row): two different rows, a group of two
    let n = 2 * keys.len();
    rows.push(format!("twice_a_hd|{}||vo/eax/dialog_hd|act1\\akara\\twice.wav|1|0|210|210|100|100|0|0|0|0|0|0|1|0|0|255", n));
    rows.push(format!("twice_b_hd|{}||vo/eax/dialog_hd|act1\\akara\\twice.wav|1|0|210|210|100|100|0|0|0|0|0|0|1|0|0|255", n + 1));
    rows.push(format!("grp|{}|grp_hd|vo/eax/dialog_sd|act1\\akara\\grp.wav|1|0|210|210|100|100|0|0|0|0|0|0|1|0|0|255", n + 2));
    rows.push(format!("grp_hd|{}||vo/eax/dialog_hd|act1\\akara\\grp.wav|1|0|210|210|100|100|2|0|0|0|0|0|1|0|0|255", n + 3));
    rows.push(format!("grp_hd2|{}||vo/eax/dialog_hd|act1\\akara\\grp_2.wav|1|0|210|210|100|100|0|0|0|0|0|0|1|0|0|255", n + 4));
    let texts = TalkTexts::parse(serde_json::to_vec(&vo).unwrap().as_slice(), serde_json::to_vec(&meta).unwrap().as_slice(), "enUS").unwrap();
    let head = "Sound|*Index|Redirect|Channel|FileName|IsLocal|IsMusic|Volume Min|Volume Max|Pitch Min|Pitch Max|Group Size|Group Weight|Loop|Fade In|Fade Out|Defer Inst|Stop Inst|Stream|Is2D|Priority";
    let tsv = Tsv::parse(format!("{head}\n{}", rows.join("\n")).replace('|', "\t").as_bytes());
    let channels = serde_json::json!({"channels": [
        {"id": "vo", "volume": 1.0, "parentid": ""},
        {"id": "vo/eax", "volume": 1.0, "parentid": "vo"},
        {"id": "vo/eax/dialog_hd", "volume": 1.0, "parentid": "vo/eax"},
        {"id": "vo/eax/dialog_sd", "volume": 1.0, "parentid": "vo/eax"}
    ]});
    (texts, Bank::from_tables(&tsv, &channels).unwrap())
}

fn sounds(bank: Bank, mixer: &Shared) -> ItemSounds {
    let t = |s: &str| Tsv::parse(s.replace('|', "\t").as_bytes());
    let empty = t("name|code|dropsound|dropsfxframe|usesound|useable");
    let u = t("index|*ID|code|dropsound|dropsfxframe|usesound");
    let tables = ItemTables::from_tables(&empty, &empty, &empty, &u, &u).unwrap();
    let read: Reader = Box::new(|_: &str| Ok(wave()));
    let player = ItemPlayer::from_parts(tables, bank, read, Some(mixer.clone()));
    ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("test") }
}

fn open_menu(menu: &mut NpcMenuSession, npc: u32, class: u16) {
    let info = NpcInfo { unit_type: 1, guid: npc, count: 0, messages: [(0, 0); 8] };
    menu.on_npc_info(&info, |_| Some(class)).unwrap();
    menu.talk(npc).unwrap();
}

/// Choose a Talk row (player class 1, Sorceress; no quest record) and return the said key.
fn say(menu: &mut NpcMenuSession, npc: u32, row: TalkRow) -> &'static str {
    let none = |_: u8| -> Option<bool> { None };
    let facts = TalkFacts { player_class: 1, quest_done: &none };
    menu.talk_choose(npc, row, 7, &facts).unwrap().unwrap().line.key
}

/// The said line now (the session's identity of it).
fn said(menu: &NpcMenuSession, npc: u32) -> SaidLine {
    SaidLine { npc, opened: menu.opens(), change: menu.talk_changes() }
}

#[test]
fn item_sounds_npc_talk_once_per_said_line() {
    use NpcSpeech::{AudioAndText as Both, AudioOnly, TextOnly};
    use TalkVoiceEvent::{Ended, NoVoice, Started, Stopped, TextOnly as TextOnlyEv};
    let (texts, bank) = authored();

    // the join: one row per stem, refused for no row, two rows and a group (no fallback, no other take)
    assert_eq!(talk_row(&bank, "akaraintrosorgossip1").as_deref(), Ok("AkaraIntroSorGossip1_hd"), "SD and HD resolve to the HD row");
    assert!(talk_row(&bank, "war_fixture_no_row").unwrap_err().contains("no sounds.txt row"));
    assert!(talk_row(&bank, "twice").unwrap_err().contains("2 sounds.txt rows"));
    assert!(talk_row(&bank, "grp").unwrap_err().contains("group of 2"));

    let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [16, 16])));
    let playing = |id: u64| mixer.lock().unwrap().playing(id);
    let mut s = sounds(bank, &mixer);
    let asked = Cell::new(0);
    let follow = |s: &mut ItemSounds, menu: &NpcMenuSession, mode: NpcSpeech| {
        s.npc_talk_with(
            menu,
            || {
                asked.set(asked.get() + 1);
                Some(&texts)
            },
            mode,
        )
    };
    let log = |s: &mut ItemSounds| std::mem::take(&mut s.talk.log);
    let voice = |s: &ItemSounds| s.talk.voice.map(|(_, v)| v);
    let mut menu = NpcMenuSession::new();
    menu.enable_talk(true);

    // no menu, the main menu, the Talk rows: nothing is said, the texts are not read
    assert_eq!(follow(&mut s, &menu, Both), None);
    open_menu(&mut menu, AKARA, 148);
    assert_eq!(follow(&mut s, &menu, Both), None);
    assert_eq!((log(&mut s), asked.get()), (vec![], 0));

    // Introduction (Sorceress line): one voice for the said line however often the pass runs
    assert_eq!(say(&mut menu, AKARA, TalkRow::Introduction), "AkaraIntroSorGossip1");
    let intro = said(&menu, AKARA);
    for _ in 0..3 {
        assert_eq!(follow(&mut s, &menu, Both), None, "the subtitle shows: the presenter ends the line");
    }
    assert_eq!(log(&mut s), vec![Started { line: intro, row: "AkaraIntroSorGossip1_hd".into() }]);
    assert_eq!((s.started.clone(), asked.get()), (vec!["AkaraIntroSorGossip1_hd".to_owned()], 1));
    let first = voice(&s).unwrap();
    assert!(playing(first));

    // the presenter ends the line: nothing new, the voice plays on (early end UNRESOLVED, nothing invented)
    assert!(menu.speech_done(AKARA));
    assert_eq!(follow(&mut s, &menu, Both), None);
    assert!(log(&mut s).is_empty() && playing(first));

    // Gossip: a new line stops the earlier voice and starts its own once
    let gossip = say(&mut menu, AKARA, TalkRow::Gossip);
    let g1 = said(&menu, AKARA);
    follow(&mut s, &menu, Both);
    follow(&mut s, &menu, Both);
    assert_eq!(log(&mut s), vec![Stopped { line: intro }, Started { line: g1, row: format!("{gossip}_hd") }]);
    assert!(!playing(first));
    let g1_voice = voice(&s).unwrap();

    // the same Gossip line again after its end: a new said line (classic repeat), played once more
    assert!(menu.speech_done(AKARA));
    assert_eq!(say(&mut menu, AKARA, TalkRow::Gossip), gossip, "the gossip cursor stays");
    let g2 = said(&menu, AKARA);
    assert_ne!(g1, g2);
    follow(&mut s, &menu, Both);
    follow(&mut s, &menu, Both);
    assert_eq!(log(&mut s), vec![Stopped { line: g1 }, Started { line: g2, row: format!("{gossip}_hd") }]);
    assert!(!playing(g1_voice) && voice(&s).is_some_and(playing));
    assert_eq!(s.started.len(), 3);
    assert_eq!(s.instances.get(&format!("{gossip}_hd")).map(Vec::len), Some(1), "one live instance of the row");

    // Audio Only: the voice plays, no subtitle; the line ends with its voice, reported once
    assert!(menu.speech_done(AKARA));
    say(&mut menu, AKARA, TalkRow::Introduction);
    let audio = said(&menu, AKARA);
    assert_eq!(follow(&mut s, &menu, AudioOnly), None, "the voice plays");
    assert_eq!(follow(&mut s, &menu, AudioOnly), None);
    assert_eq!(log(&mut s), vec![Stopped { line: g2 }, Started { line: audio, row: "AkaraIntroSorGossip1_hd".into() }]);
    let _ = mixer.lock().unwrap().pull(8192).unwrap(); // 2000 frames at 44.1 kHz: every voice has ended
    assert_eq!(follow(&mut s, &menu, AudioOnly), Some(AKARA), "the voice ended: the host ends the line");
    assert_eq!(follow(&mut s, &menu, AudioOnly), None, "once");
    assert_eq!(log(&mut s), vec![Ended { line: audio }]);
    assert!(menu.speech_done(AKARA));
    assert_eq!(follow(&mut s, &menu, AudioOnly), None);

    // Text Only: no voice; the subtitle shows, the presenter ends the line
    say(&mut menu, AKARA, TalkRow::Introduction);
    let text = said(&menu, AKARA);
    assert_eq!(follow(&mut s, &menu, TextOnly), None);
    assert_eq!(follow(&mut s, &menu, TextOnly), None);
    assert_eq!(log(&mut s), vec![TextOnlyEv { line: text }]);
    assert_eq!(s.started.len(), 4, "no voice started");
    assert!(menu.speech_done(AKARA));

    // no installed lines: no text and no voice; the line ends at once
    say(&mut menu, AKARA, TalkRow::Introduction);
    let bare = said(&menu, AKARA);
    assert_eq!(s.npc_talk_with(&menu, || None, Both), Some(AKARA));
    let got = log(&mut s);
    assert!(matches!(&got[..], [NoVoice { line, .. }, Ended { line: e }] if *line == bare && *e == bare), "{got:?}");
    assert!(menu.speech_done(AKARA));

    // a Gossip line plays on through the interaction's end (UNRESOLVED, nothing invented) ...
    say(&mut menu, AKARA, TalkRow::Gossip);
    let g3 = said(&menu, AKARA);
    follow(&mut s, &menu, Both);
    let g3_voice = voice(&s).unwrap();
    assert!(menu.cancel().is_some());
    assert_eq!(follow(&mut s, &menu, Both), None);
    assert!(playing(g3_voice));
    // ... and another NPC's line stops it; that line's stem has no row: no voice, no fallback clip
    open_menu(&mut menu, WARRIV, 155);
    assert_eq!(say(&mut menu, WARRIV, TalkRow::Introduction), NO_ROW_KEY);
    let warriv = said(&menu, WARRIV);
    let started = s.started.len();
    assert_eq!(follow(&mut s, &menu, Both), None, "its subtitle shows");
    assert_eq!(follow(&mut s, &menu, Both), None);
    let got = log(&mut s);
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(got[0], Started { line: g3, row: format!("{gossip}_hd") });
    assert_eq!(got[1], Stopped { line: g3 });
    assert!(matches!(&got[2], NoVoice { line, why } if *line == warriv && why.contains("no sounds.txt row")), "{got:?}");
    assert!(!playing(g3_voice) && s.started.len() == started);
    // Audio Only without a voice: nothing to hear or read, the line ends at once
    assert!(menu.speech_done(WARRIV));
    say(&mut menu, WARRIV, TalkRow::Introduction);
    assert_eq!(follow(&mut s, &menu, AudioOnly), Some(WARRIV));
    assert_eq!(follow(&mut s, &menu, AudioOnly), None);
    assert!(matches!(&log(&mut s)[..], [NoVoice { .. }, Ended { .. }]));

    // a player without output plays nothing and still ends a line that shows no subtitle
    let mut quiet = ItemSounds::silent("silent: test");
    let mut menu = NpcMenuSession::new();
    menu.enable_talk(true);
    open_menu(&mut menu, AKARA, 148);
    say(&mut menu, AKARA, TalkRow::Introduction);
    assert_eq!(quiet.npc_talk_with(&menu, || Some(&texts), Both), None);
    assert!(matches!(&log(&mut quiet)[..], [NoVoice { why, .. }] if why.contains("no item sound player")));
    assert!(menu.speech_done(AKARA));
    say(&mut menu, AKARA, TalkRow::Introduction);
    assert_eq!(quiet.npc_talk_with(&menu, || Some(&texts), AudioOnly), Some(AKARA));

    // a resolve-only player (tables, no output device): the row resolves, nothing starts, no `Started` is claimed
    let (_, bank) = authored();
    let t = |s: &str| Tsv::parse(s.replace('|', "\t").as_bytes());
    let (empty, u) = (t("name|code|dropsound|dropsfxframe|usesound|useable"), t("index|*ID|code|dropsound|dropsfxframe|usesound"));
    let tables = ItemTables::from_tables(&empty, &empty, &empty, &u, &u).unwrap();
    let player = ItemPlayer::from_parts(tables, bank, Box::new(|_: &str| Ok(wave())), None);
    let mut resolve_only = ItemSounds { player: Some(player), ..ItemSounds::silent("resolve-only: test") };
    assert!(menu.speech_done(AKARA));
    say(&mut menu, AKARA, TalkRow::Introduction);
    assert_eq!(resolve_only.npc_talk_with(&menu, || Some(&texts), AudioOnly), Some(AKARA), "no voice: the line ends");
    let got = log(&mut resolve_only);
    assert!(matches!(&got[..], [NoVoice { why, .. }, Ended { .. }] if why.contains("AkaraIntroSorGossip1_hd") && why.contains("no audio output")), "{got:?}");
}

#[test]
fn item_sounds_npc_speech_option_states() {
    use super::npc_talk::shown_subtitle;
    assert_eq!(NpcSpeech::from_stored(0), Some(NpcSpeech::AudioOnly));
    assert_eq!(NpcSpeech::from_stored(1), Some(NpcSpeech::TextOnly));
    assert_eq!(NpcSpeech::from_stored(2), Some(NpcSpeech::AudioAndText));
    assert_eq!(NpcSpeech::from_stored(3), None);
    assert_eq!(NpcSpeech::parse("Audio and Text"), Some(NpcSpeech::AudioAndText));
    assert_eq!(NpcSpeech::parse("text_only"), Some(NpcSpeech::TextOnly));
    assert_eq!(NpcSpeech::parse("OptionsMenuNPCSpeechAudioOnly"), Some(NpcSpeech::AudioOnly));
    assert_eq!(shown_subtitle(Some("a"), NpcSpeech::AudioOnly), None);
    assert_eq!(shown_subtitle(Some("a"), NpcSpeech::TextOnly), Some("a"));
    assert_eq!(shown_subtitle(None, NpcSpeech::AudioAndText), None);
}

/// All confirmed closure routes retire the voice once and only for the current speaker.
#[test]
fn item_sounds_npc_talk_confirmed_ends() {
    #[derive(Clone, Copy)]
    enum TalkEnd { LineEnded, InteractionEnded, NpcRemoved, ActLoaded }

    for end in [TalkEnd::LineEnded, TalkEnd::InteractionEnded, TalkEnd::NpcRemoved, TalkEnd::ActLoaded] {
        let (texts, bank) = authored();
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [16, 16])));
        let mut s = sounds(bank, &mixer);
        let mut menu = NpcMenuSession::new();
        menu.enable_talk(true);
        open_menu(&mut menu, AKARA, 148);
        say(&mut menu, AKARA, TalkRow::Introduction);
        let line = said(&menu, AKARA);
        assert_eq!(s.npc_talk_with(&menu, || Some(&texts), NpcSpeech::AudioAndText), None);
        let (_, voice) = s.talk.voice.unwrap();
        let _ = std::mem::take(&mut s.talk.log);

        assert!(menu.on_removed(1, WARRIV).is_none());
        assert!(menu.on_removed(2, AKARA).is_none());
        s.npc_talk_end(WARRIV);
        assert!(s.talk.log.is_empty());
        assert!(mixer.lock().unwrap().playing(voice));

        match end {
            TalkEnd::LineEnded => assert!(menu.speech_done(AKARA)),
            TalkEnd::InteractionEnded => assert!(menu.cancel().is_some()),
            TalkEnd::NpcRemoved => assert!(menu.on_removed(1, AKARA).is_some()),
            TalkEnd::ActLoaded => assert!(menu.reset_act().is_some()),
        }
        for _ in 0..2 {
            if matches!(end, TalkEnd::ActLoaded) {
                s.npc_talk_reset_act();
            } else {
                s.npc_talk_end(AKARA);
            }
        }
        assert_eq!(s.talk.log, [TalkVoiceEvent::Stopped { line }]);
        assert!(!mixer.lock().unwrap().playing(voice));
        assert_eq!(s.npc_talk_with(&menu, || Some(&texts), NpcSpeech::AudioAndText), None);
    }
}

#[test]
fn item_sounds_npc_speech_mode_stays_with_the_line_until_it_ends() {
    use NpcSpeech::{AudioAndText, AudioOnly, TextOnly};
    let (texts, bank) = authored();
    let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [16, 16])));
    let mut sounds = sounds(bank, &mixer);
    let mut menu = NpcMenuSession::new();
    menu.enable_talk(true);
    open_menu(&mut menu, AKARA, 148);

    say(&mut menu, AKARA, TalkRow::Introduction);
    assert_eq!(sounds.npc_talk_with(&menu, || Some(&texts), AudioOnly), None);
    assert_eq!(sounds.npc_talk_mode(&menu), AudioOnly);
    let voice = sounds.talk.voice;
    assert!(voice.is_some());
    assert_eq!(sounds.npc_talk_with(&menu, || panic!("same line"), TextOnly), None);
    assert_eq!(sounds.npc_talk_mode(&menu), AudioOnly);
    assert_eq!(sounds.talk.voice, voice);
    assert!(menu.speech_done(AKARA));
    assert_eq!(sounds.npc_talk_mode(&menu), AudioAndText);

    say(&mut menu, AKARA, TalkRow::Gossip);
    assert_eq!(sounds.npc_talk_with(&menu, || Some(&texts), TextOnly), None);
    assert_eq!(sounds.npc_talk_mode(&menu), TextOnly);
    assert!(sounds.talk.voice.is_none());
}

#[test]
fn item_sounds_npc_talk_confirmed_menu_replacement_retires_the_previous_voice() {
    for (next_npc, next_class) in [(AKARA, 148), (WARRIV, 155)] {
        let (texts, bank) = authored();
        let mixer = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [8, 8])));
        let mut sounds = sounds(bank, &mixer);
        let mut session = NpcMenuSession::new();
        session.enable_talk(true);
        open_menu(&mut session, AKARA, 148);
        let key = say(&mut session, AKARA, TalkRow::Introduction);
        let previous = said(&session, AKARA);
        sounds.npc_talk_with(&session, || Some(&texts), NpcSpeech::AudioAndText);
        let voice = sounds.talk.voice.unwrap().1;
        assert!(mixer.lock().unwrap().playing(voice));
        let rejected = NpcInfo { unit_type: 0, guid: next_npc, count: 0, messages: [(0, 0); 8] };
        assert!(session.on_npc_info(&rejected, |_| Some(next_class)).is_err());
        sounds.npc_talk_with(&session, || panic!("the old line was already resolved"), NpcSpeech::AudioAndText);
        assert!(mixer.lock().unwrap().playing(voice));

        let info = NpcInfo { unit_type: 1, ..rejected };
        let info = NpcInfo::parse(&info.encode()).unwrap();
        session.on_npc_info(&info, |_| Some(next_class)).unwrap();
        for _ in 0..2 {
            sounds.npc_talk_with(&session, || panic!("opening a menu does not introduce a line"), NpcSpeech::AudioAndText);
        }
        assert!(!mixer.lock().unwrap().playing(voice));
        assert_eq!(sounds.talk.log.iter().filter(|event| **event == TalkVoiceEvent::Stopped { line: previous }).count(), 1);
        session.talk(next_npc).unwrap();
        let next_key = say(&mut session, next_npc, TalkRow::Gossip);
        let next = said(&session, next_npc);
        assert_ne!(next.opened, previous.opened);
        sounds.npc_talk_with(&session, || Some(&texts), NpcSpeech::AudioAndText);
        sounds.npc_talk_with(&session, || panic!("the replacement line plays once"), NpcSpeech::AudioAndText);
        assert_eq!(sounds.talk.log.iter().filter(|event| matches!(event, TalkVoiceEvent::Started { .. })).count(), 2,
                   "{key} followed by {next_key}");
        assert!(session.speech_done(next_npc));
        sounds.npc_talk_end(next_npc);
        assert!(sounds.talk.voice.is_none());
    }
}

#[test]
fn overlapping_npc_talk_and_quest_voice_replace_each_other_and_world_reset_stops_both() {
    let (texts, bank) = authored();
    let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, [16, 16])));
    let mut s = sounds(bank, &mixer);
    let mut menu = NpcMenuSession::new();
    menu.enable_talk(true);
    open_menu(&mut menu, AKARA, 148);

    // 1. Start an NPC Talk line.
    let key = say(&mut menu, AKARA, TalkRow::Introduction);
    assert_eq!(s.npc_talk_with(&menu, || Some(&texts), NpcSpeech::AudioAndText), None);
    let talk_voice = s.talk.voice.expect("talk voice started").1;
    assert!(mixer.lock().unwrap().playing(talk_voice));

    // 2. Starting a Quest Speech / Quest Log replay stops the active NPC Talk voice cleanly.
    let stem = key.to_ascii_lowercase();
    s.handle_quest_voice(super::quest_voice::QuestVoice::Start { key: "quest_intro".into(), stem: stem.clone() });
    assert!(!mixer.lock().unwrap().playing(talk_voice), "quest voice must stop earlier NPC Talk voice");
    assert!(super::quest_voice::playing(&s, "quest_intro"));

    // Teardown of another sound host must not take this mixer's voice.
    let mut other = ItemSounds::silent("other world");
    other.world_reset();
    assert!(super::quest_voice::playing(&s, "quest_intro"), "another host lost the active replay");

    // A service effect does not own the active replay, even when its audio is unavailable.
    let at = d2_gs::d2gs::Position { x: 100, y: 100 };
    let world = super::npc_service::tests::world_with_akara(AKARA, 148, at, at, 1);
    let before = s.resolved_sounds().len();
    // Model an unavailable service player explicitly. The dialogue fixture
    // returns WAVE bytes for every path and cannot supply spatial settings.
    // Keep the mixer and the active replay attached throughout the event.
    let dialogue = s.player.take().unwrap();
    assert!(s.npc_service_event(1, AKARA, 10, &world));
    s.player = Some(dialogue);
    assert_eq!(&s.resolved_sounds()[before..], ["npc_heal"]);
    assert!(super::quest_voice::playing(&s, "quest_intro"));

    // 3. Starting a new NPC Talk line stops the active Quest Voice cleanly.
    assert!(menu.speech_done(AKARA));
    say(&mut menu, AKARA, TalkRow::Gossip);
    assert_eq!(s.npc_talk_with(&menu, || Some(&texts), NpcSpeech::AudioAndText), None);
    assert!(!super::quest_voice::playing(&s, "quest_intro"), "new NPC Talk line must stop active quest voice");
    let gossip_voice = s.talk.voice.expect("gossip voice started").1;
    assert!(mixer.lock().unwrap().playing(gossip_voice));

    // 4. Starting Quest Voice again and resetting the world (act load / leave game) stops all speech cleanly.
    s.handle_quest_voice(super::quest_voice::QuestVoice::Start { key: "quest_act_change".into(), stem });
    assert!(super::quest_voice::playing(&s, "quest_act_change"));
    let replay = s.quest_replay.as_ref().unwrap().1;
    s.world_reset();
    assert!(!mixer.lock().unwrap().playing(replay));
    assert!(!super::quest_voice::playing(&s, "quest_act_change"), "world_reset must stop active quest voice");
    assert!(!mixer.lock().unwrap().playing(gossip_voice));
}

#[test]
fn warlock_hero_voice_lines_and_area_commands_resolve_cleanly() {
    use d2r_audio::music::HERO_VOICE_BASE;

    let expected = [
        (19u16, "warlock_impossible_1"),
        (20, "warlock_cantuseyet"),
        (21, "warlock_needmana_1"),
        (22, "warlock_needkey_1"),
        (23, "warlock_cantcarry_1"),
        (24, "warlock_not_in_town_1"),
        (25, "warlock_chat_a_1"),
        (26, "warlock_chat_b_1"),
        (27, "warlock_chat_c_1"),
        (28, "warlock_chat_d_1"),
        (29, "warlock_chat_e_1"),
        (30, "warlock_chat_f_1"),
        (31, "warlock_chat_g_1"),
        (32, "warlock_chat_h_1"),
    ];
    for (event, want) in expected {
        assert_eq!(voice_row(7, event).as_deref(), Some(want), "event {event}");
        assert_eq!(unit_event_sound(event, Some(7)), Some(UnitEventSound::Voice(want.to_owned())));
    }
    assert_eq!(HERO_VOICE_BASE[7], ("warlock", 4775));
    // Verify Warlock area-entry commands stay within the 51-row class block (0..=50).
    for group in crate::area_voice::AREA_GROUPS {
        let off = u32::from(group.command.saturating_sub(crate::area_voice::FIRST_COMMAND));
        assert!(off <= 50, "area command {:#x} offset {off} out of class block", group.command);
    }
    assert_eq!(crate::hero_speech::subtitle_key(r"common\warlock\war_cantcarry.flac"), Some("war_cantcarry"));
    assert_eq!(crate::hero_speech::subtitle_key(r"common\warlock\war_overburdened.flac"), Some("war_overburdened"));
    assert_eq!(crate::hero_speech::subtitle_key(r"common\warlock\war_notenoughmana.flac"), Some("war_notenoughmana"));
    assert_eq!(crate::hero_speech::subtitle_key(r"common\warlock\war_impossible.flac"), Some("war_impossible"));
}
