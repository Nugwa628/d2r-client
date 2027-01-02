//! Settings of Clanker.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::mods::files::{self, write_file};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Codex,
    Claude,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Codex => "Codex (ChatGPT)",
            Self::Claude => "Claude Code",
        }
    }
}

/// Who writes down what is said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speech {
    /// Codex, word by word while the key is held.
    CodexLive,
    /// Codex, from the whole recording.
    Codex,
    /// whisper.cpp on this computer.
    Whisper,
}

impl Speech {
    pub const ALL: [(Self, &'static str); 3] = [(Self::CodexLive, "codex-live"), (Self::Codex, "codex"), (Self::Whisper, "whisper")];
}

/// The program that runs Whisper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Processor,
    Nvidia,
    /// A whisper-server of the player's own, for other graphics cards and systems.
    Own,
}

impl Engine {
    pub const ALL: [(Self, &'static str); 3] = [(Self::Processor, "processor"), (Self::Nvidia, "nvidia"), (Self::Own, "own")];
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub provider: Provider,
    /// Empty: the default of the command line program.
    pub codex_model: String,
    pub claude_model: String,
    /// The Codex model that hears voice commands.
    pub voice_model: String,
    pub speech: Speech,
    pub engine: Engine,
    /// The file name of a downloaded model, or the full path of another one.
    pub whisper_model: String,
    /// The whisper-server of [`Engine::Own`].
    pub whisper_path: String,
    /// The spoken language for Whisper as a two-letter code. Empty: recognized by itself.
    pub language: String,
    /// Shows the words for a check before they are sent.
    pub check_words: bool,
    /// Replaces misheard names by installed ones.
    pub fix_names: bool,
    /// Passes an API key from the environment on. Off: the subscription login is used.
    pub api_key: bool,
    /// Empty: found on PATH.
    pub codex_path: String,
    pub claude_path: String,
    /// The MCP server also listens for programs outside the game, at a fixed port.
    pub external_port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: Provider::Codex,
            codex_model: String::new(),
            claude_model: String::new(),
            voice_model: "gpt-6.3-astra".into(),
            speech: if cfg!(windows) { Speech::CodexLive } else { Speech::Codex },
            engine: if cfg!(windows) { Engine::Processor } else { Engine::Own },
            whisper_model: String::new(),
            whisper_path: String::new(),
            language: "en".into(),
            check_words: false,
            fix_names: true,
            api_key: false,
            codex_path: String::new(),
            claude_path: String::new(),
            external_port: 0,
        }
    }
}

/// The home of settings, downloads and the token for other programs.
pub fn directory() -> Option<PathBuf> {
    files::directory(super::MOD_ID)
}

impl Settings {
    pub fn load() -> Self {
        let read = || serde_json::from_slice(&std::fs::read(directory()?.join("settings.json")).ok()?).ok();
        read().map_or_else(Self::default, |v: Value| Self::from_json(&v))
    }

    pub fn save(&self) -> Result<(), String> {
        let path = directory().ok_or("no settings directory")?.join("settings.json");
        write_file(&path, serde_json::to_string_pretty(&self.to_json()).map_err(|e| e.to_string())?.as_bytes())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "provider": self.provider.name(),
            "codex_model": self.codex_model,
            "claude_model": self.claude_model,
            "voice_model": self.voice_model,
            "speech": Speech::ALL.iter().find(|s| s.0 == self.speech).map(|s| s.1),
            "whisper_engine": Engine::ALL.iter().find(|e| e.0 == self.engine).map(|e| e.1),
            "whisper_model": self.whisper_model,
            "whisper_path": self.whisper_path,
            "language": self.language,
            "check_words": self.check_words,
            "fix_names": self.fix_names,
            "api_key": self.api_key,
            "codex_path": self.codex_path,
            "claude_path": self.claude_path,
            "external_port": self.external_port,
        })
    }

    /// Missing and unreadable values keep their default.
    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        let text = |key: &str, default: &str| v.get(key).and_then(Value::as_str).map_or(default.to_string(), |s| s.trim().to_string());
        let on = |key: &str, default| v.get(key).and_then(Value::as_bool).unwrap_or(default);
        Self {
            provider: if text("provider", "") == "claude" { Provider::Claude } else { Provider::Codex },
            codex_model: text("codex_model", ""),
            claude_model: text("claude_model", ""),
            voice_model: Some(text("voice_model", &d.voice_model)).filter(|m| !m.is_empty()).unwrap_or(d.voice_model),
            speech: Speech::ALL.iter().find(|s| s.1 == text("speech", "")).map_or(d.speech, |s| s.0),
            engine: Engine::ALL.iter().find(|e| e.1 == text("whisper_engine", "")).map_or(d.engine, |e| e.0),
            whisper_model: text("whisper_model", ""),
            whisper_path: text("whisper_path", ""),
            language: Some(text("language", &d.language)).filter(|l| l.len() <= 3 && l.bytes().all(|b| b.is_ascii_lowercase())).unwrap_or(d.language),
            check_words: on("check_words", d.check_words),
            fix_names: on("fix_names", d.fix_names),
            api_key: on("api_key", d.api_key),
            codex_path: text("codex_path", ""),
            claude_path: text("claude_path", ""),
            external_port: v.get("external_port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_read_back_and_keep_defaults_for_bad_values() {
        let changed = Settings { speech: Speech::Whisper, engine: Engine::Nvidia, language: String::new(), check_words: true, provider: Provider::Claude, external_port: 7411, ..Settings::default() };
        assert_eq!(Settings::from_json(&changed.to_json()), changed);
        assert_eq!(Settings::from_json(&json!({ "external_port": 99999, "voice_model": "", "speech": "x", "language": "--help" })), Settings::default());
    }
}
