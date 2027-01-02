//! Settings of the editor.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::mods::files::{self, write_file};

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub numbers: bool,
    pub meter: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { numbers: true, meter: true }
    }
}

/// The home of settings, builds and exported logs.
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
        json!({ "numbers": self.numbers, "meter": self.meter })
    }

    /// Missing and unreadable values keep their default.
    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        let on = |key: &str, default| v.get(key).and_then(Value::as_bool).unwrap_or(default);
        Self {
            numbers: on("numbers", d.numbers),
            meter: on("meter", d.meter),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_read_back_and_keep_defaults_for_bad_values() {
        let changed = Settings { numbers: false, ..Settings::default() };
        assert_eq!(Settings::from_json(&changed.to_json()), changed);
        assert_eq!(Settings::from_json(&json!({ "numbers": 5, "meter": "x" })), Settings::default());
    }
}
