//! panels: the Quest Log's "Play Quest Dialogue" voice through the item sound player.
//!
//! - The window thread asks ([`request`]); the network thread's loop plays it ([`ItemSounds::quest_voice`],
//!   play.rs hook). Only the latest request is kept: a new start replaces an earlier one that was not played yet.
//! - Start: the quest speech key's installed voice (`vo.json` key -> `metadata-audio-vo.json` stem -> the one HD
//!   sounds.txt row, [`super::npc_talk::talk_row`], the NPC Talk rule) plays once on `CueAt::Item`, like a said
//!   NPC line. An earlier replay voice still playing stops first.
//! - Stop: the replay voice stops (the log closed, another quest was selected, or a new replay started).
//! - No invented clip and no fallback row: a key without a unique installed voice is silent and logged once.
//! - HYPOTHESIS: the replay plays on the player like the classic NPC speech (centred, no listener model), and it
//!   follows the NPC Speech option's audio switch (`Text Only`: no voice). Not checked in the game.

use std::sync::Mutex;

use super::ItemSounds;

/// A replay request from the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestVoice {
    /// The `vo.json` key and its voice file stem.
    Start { key: String, stem: String },
    Stop,
}

static PENDING: Mutex<Option<QuestVoice>> = Mutex::new(None);

/// Ask the network thread to start or stop the replay voice (the latest request wins).
pub fn request(cmd: QuestVoice) {
    if let Ok(mut p) = PENDING.lock() {
        *p = Some(cmd);
    }
}

fn take() -> Option<QuestVoice> {
    PENDING.lock().ok().and_then(|mut p| p.take())
}

impl ItemSounds {
    /// Called on every network pass; plays the latest replay request.
    pub fn quest_voice(&mut self) {
        if let Some(cmd) = take() {
            self.handle_quest_voice(cmd);
        }
    }

    pub(super) fn handle_quest_voice(&mut self, cmd: QuestVoice) {
        self.quest_voice_stop();
        if let QuestVoice::Start { key, stem } = cmd {
            if !super::npc_talk::npc_speech_audio() {
                return;
            }
            self.npc_talk_stop_any();
            self.quest_voice_start(&key, &stem);
        }
    }

    /// Stop any playing quest dialogue voice and discard pending requests (act load / leave game).
    pub(crate) fn quest_voice_reset(&mut self) {
        let _ = take();
        self.quest_voice_stop();
    }

    fn quest_voice_start(&mut self, key: &str, stem: &str) {
        use d2r_audio::items::play::Played;
        let Some(p) = &mut self.player else {
            return self.say(format!("quest dialogue {key}: no item sound player ({}): no voice", self.status));
        };
        let row = match super::npc_talk::talk_row(&p.bank, stem) {
            Ok(row) => row,
            Err(why) => return self.say(format!("quest dialogue {key}: {why}: no voice")),
        };
        let played = p.play(&row, d2r_audio::items::CueAt::Item);
        let voice = match &played {
            Played::Started { voice, .. } => Some(*voice),
            _ => None,
        };
        let admitted = self.report_inner(vec![played], false);
        match voice {
            Some(v) => {
                let status = if admitted { "started" } else { "deferred" };
                eprintln!("d2r-client quest dialogue: {key} voice {row} {status}");
                self.quest_replay = Some((key.to_owned(), v));
            }
            None => self.say(format!("quest dialogue {key}: {row} did not start: no voice")),
        }
    }

    pub(crate) fn quest_voice_stop(&mut self) {
        let Some((key, voice)) = self.quest_replay.take() else { return };
        let Some(mixer) = self.mixer.clone() else { return };
        let Ok(mut m) = mixer.lock() else { return };
        if m.playing(voice) {
            m.stop(voice);
            eprintln!("d2r-client quest dialogue: {key} voice stopped");
        }
    }
}

/// Whether the replay voice of `key` still plays (the live driver's check).
pub fn playing(sounds: &ItemSounds, key: &str) -> bool {
    let Some((k, voice)) = sounds.quest_replay.as_ref() else { return false };
    k == key && sounds.mixer.as_ref().and_then(|m| m.lock().ok()).is_some_and(|m| m.playing(*voice))
}
