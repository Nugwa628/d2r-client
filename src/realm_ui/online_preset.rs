//! The realm preset a window was opened from (`--realm-preset` / `D2R_REALM_PRESET`).

use std::path::PathBuf;

#[allow(dead_code)]
pub const PRESET_FLAG: &str = "--realm-preset";
#[allow(dead_code)]
pub const PRESET_ENV: &str = "D2R_REALM_PRESET";

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RealmPreset {
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub rust_gateway: bool,
    pub d2r: bool,
    pub quic_only: bool,
    pub ca_cert: Option<PathBuf>,
    pub spki_pins: Vec<String>,
}

#[allow(dead_code)]
impl RealmPreset {
    /// The name, or the host when the name is empty.
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() { &self.host } else { &self.name }
    }

    pub fn server(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn realm_label(&self) -> String {
        format!("Realm: {} ({})", self.display_name(), self.host)
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetState {
    Valid(RealmPreset),
    Refused(String),
}

/// Removes `--realm-preset <value>` from `args` and returns the value.
#[allow(dead_code)]
pub fn take_startup_flag(_args: &mut Vec<std::ffi::OsString>) -> Option<std::ffi::OsString> {
    None
}

/// Resolves the start-up preset once, from the flag value or `D2R_REALM_PRESET`.
#[allow(dead_code)]
pub fn initialize(_flag: Option<std::ffi::OsString>) {}

pub fn current() -> Option<&'static PresetState> {
    None
}

#[allow(dead_code)]
pub fn active_preset() -> Option<&'static RealmPreset> {
    match current()? {
        PresetState::Valid(p) => Some(p),
        PresetState::Refused(_) => None,
    }
}

/// The sign-in label when `server` is the active preset's realm.
pub fn realm_label_for_server(_server: &str) -> Option<String> {
    None
}
