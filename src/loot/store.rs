//! Client-wide loot preferences. The script and item.filter are read-only inputs.
use super::{advanced::Script, native::Profile};
use d2_mod::data_patch::LootFilterFormat;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::path::{Component, Prefix};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
#[cfg(unix)]
use crate::unix_fs_compat::{MetadataExt, OpenOptionsExt};

const PROFILE: &str = "loot.fltr";
const FLAGS: &str = "loot-settings.json";
const ADVANCED: &str = "advanced.json";
const PLUGIN: &str = "item.filter";
const MAX_BYTES: usize = 1024 * 1024;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const REPARSE_POINT: u32 = 0x400;

#[derive(Default, Debug, Clone)]
pub struct Settings {
    pub native: Profile,
    /// Alternates only. Selecting one swaps it with the active native profile.
    pub profiles: Vec<Profile>,
    pub advanced: Script,
    pub plugin: Option<Plugin>,
    /// Mod that supplied `advanced` as a read-only default; `None` for the user's own file.
    pub advanced_source: Option<String>,
    /// Mod that supplied `plugin` as a read-only default; `None` for the user's own file.
    pub plugin_source: Option<String>,
    pub enabled: bool,
    pub advanced_enabled: bool,
    // Each cloned editing session must retain its own last successful save.
    pub(crate) baseline: std::cell::RefCell<Option<Baseline>>,
}

// Compare the fields we replace. Unrelated settings keys come from the latest
// file under the writer lock. Profile names alone cannot identify edits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Baseline {
    original: Option<Vec<u8>>,
    flags_present: bool,
    profiles: Vec<Profile>,
    enabled: bool,
    advanced_enabled: bool,
}

impl Baseline {
    fn new(original: Option<Vec<u8>>, flags_present: bool, flags: &Flags) -> Self {
        Self {
            original,
            flags_present,
            profiles: flags.profiles.clone(),
            enabled: flags.enabled,
            advanced_enabled: flags.advanced_enabled,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plugin {
    Plugy(super::plugy::Filter),
    Bh(super::bh::Filter),
}

impl Plugin {
    fn source(bytes: &[u8]) -> Result<(&[u8], &str), String> {
        let source = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let text = std::str::from_utf8(source).map_err(|e| format!("item.filter requires UTF-8: {e}"))?;
        Ok((source, text))
    }

    /// Parse as BH regardless of content, for a filter a mod declares as BH.
    fn parse_bh(bytes: &[u8]) -> Result<Self, String> {
        super::bh::Filter::parse(Self::source(bytes)?.0).map(Self::Bh)
    }

    pub(super) fn parse(bytes: &[u8]) -> Result<Self, String> {
        // Match BH's UTF-8 whitespace and BOM handling. Inspect only the start
        // of a directive so comments and PlugY labels cannot switch parsers.
        let (source, text) = Self::source(bytes)?;
        if text.trim_start_matches('\u{feff}').lines().any(|line| {
            line.trim_start()
                .strip_prefix("ItemDisplay")
                .is_some_and(|rest| rest.trim_start().starts_with('['))
        }) {
            super::bh::Filter::parse(source).map(Self::Bh)
        } else {
            super::plugy::Filter::parse(source).map(Self::Plugy)
        }
    }

    pub fn evaluate(&self, item: &super::Facts) -> Option<super::advanced::Outcome> {
        match self {
            Self::Plugy(filter) => filter.evaluate_for_runtime(item),
            Self::Bh(filter) => filter.evaluate_for_runtime(item),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Flags {
    enabled: bool,
    advanced_enabled: bool,
    profiles: Vec<Profile>,
    #[serde(flatten)]
    extra: std::collections::BTreeMap<String, serde_json::Value>,
}

pub(super) fn directory() -> Result<PathBuf, String> {
    d2r_ui::options::store::file::settings_dir()
        .ok_or_else(|| "No client settings directory".to_owned())
}

pub fn load() -> Result<Settings, String> {
    load_with(&directory()?, &mod_defaults())
}

// Parsed filters from enabled mods. Defaults only: the user's own files always win.
#[derive(Clone, Debug, Default)]
struct ModDefaults {
    advanced: Option<(String, Script)>,
    plugin: Option<(String, Plugin)>,
}

static MOD_DEFAULTS: Mutex<ModDefaults> = Mutex::new(ModDefaults { advanced: None, plugin: None });

fn mod_defaults() -> ModDefaults {
    MOD_DEFAULTS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

impl ModDefaults {
    // Fill only the slots the user has no file for. Never persisted: save_in
    // writes neither advanced.json nor item.filter.
    fn fill(&self, settings: &mut Settings, user_advanced: bool, user_plugin: bool) {
        if let (false, Some((from, script))) = (user_advanced, &self.advanced) {
            settings.advanced = script.clone();
            settings.advanced_source = Some(from.clone());
        }
        if let (false, Some((from, plugin))) = (user_plugin, &self.plugin) {
            settings.plugin = Some(plugin.clone());
            settings.plugin_source = Some(from.clone());
        }
    }
}

fn read_mod_filter_file(file: &File) -> Result<Vec<u8>, String> {
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Not a regular file".into());
    }
    bounded(file).map_err(|e| e.to_string())
}

fn read_mod_filter(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    read_mod_filter_file(&file)
}

fn install_mod_filter_bytes(
    defaults: &mut ModDefaults,
    errors: &mut Vec<String>,
    name: String,
    format: LootFilterFormat,
    bytes: Vec<u8>,
) {
    let parsed = match format {
        LootFilterFormat::Advanced => Script::parse(&bytes).map(|script| {
            defaults.advanced.get_or_insert((name.clone(), script));
        }),
        LootFilterFormat::Bh => Plugin::parse_bh(&bytes).map(|plugin| {
            defaults.plugin.get_or_insert((name.clone(), plugin));
        }),
    };
    if let Err(e) = parsed {
        errors.push(format!("{name}: {e}"));
    }
}

// Read each file with the user-file size cap. A rejected filter is reported
// and skipped. Within one format the first valid entry wins.
fn build_mod_defaults(filters: Vec<(String, LootFilterFormat, PathBuf)>) -> (ModDefaults, Vec<String>) {
    let mut defaults = ModDefaults::default();
    let mut errors = Vec::new();
    for (name, format, path) in filters {
        match read_mod_filter(&path) {
            Ok(bytes) => install_mod_filter_bytes(&mut defaults, &mut errors, name, format, bytes),
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }
    (defaults, errors)
}

fn build_mod_defaults_from_files(filters: Vec<(String, LootFilterFormat, File)>) -> (ModDefaults, Vec<String>) {
    let mut defaults = ModDefaults::default();
    let mut errors = Vec::new();
    for (name, format, file) in filters {
        match read_mod_filter_file(&file) {
            Ok(bytes) => install_mod_filter_bytes(&mut defaults, &mut errors, name, format, bytes),
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }
    (defaults, errors)
}

/// Replace the read-only default filters supplied by enabled mods, as (mod name,
/// format, absolute file path). An empty list clears them. Takes effect on the
/// next `load`. Returns one message per rejected filter; the rest stay installed.
pub fn set_mod_filters(filters: Vec<(String, LootFilterFormat, PathBuf)>) -> Vec<String> {
    let (defaults, errors) = build_mod_defaults(filters);
    *MOD_DEFAULTS.lock().unwrap_or_else(PoisonError::into_inner) = defaults;
    errors
}

/// Replace the read-only default filters supplied by enabled mods from already-opened
/// confined [`File`] handles (avoiding any check-then-open race).
pub fn set_mod_filter_files(filters: Vec<(String, LootFilterFormat, File)>) -> Vec<String> {
    let (defaults, errors) = build_mod_defaults_from_files(filters);
    *MOD_DEFAULTS.lock().unwrap_or_else(PoisonError::into_inner) = defaults;
    errors
}

pub fn save(settings: &Settings) -> Result<(), String> {
    save_in(&directory()?, settings)
}

// The shape of a settings path the pin accepts. Windows: a local drive root, then plain names without `:`
// (alternate streams). Unix: an absolute path of plain names, no `.`, `..` or relative start.
#[cfg(windows)]
fn safe_path(dir: &Path) -> bool {
    let mut parts = dir.components();
    matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && parts.next() == Some(Component::RootDir)
        && parts.all(|part| matches!(part, Component::Normal(name) if !name.as_encoded_bytes().contains(&b':')))
}

#[cfg(unix)]
fn safe_path(dir: &Path) -> bool {
    crate::unix_fs_compat::is_plain_absolute(dir)
}

// Pin every directory against replacement, starting at a local drive root (Unix: the filesystem root via
// descriptor-relative openat/mkdirat with O_NOFOLLOW).
#[cfg(unix)]
pub(super) fn pin(dir: &Path, create: bool) -> io::Result<Vec<File>> {
    if !safe_path(dir) {
        return Err(io::Error::other("Unsafe loot settings path"));
    }
    crate::unix_fs_compat::pin_dir_unix(dir, create, "Unsafe loot settings directory")
}

#[cfg(windows)]
pub(super) fn pin(dir: &Path, create: bool) -> io::Result<Vec<File>> {
    if !safe_path(dir) {
        return Err(io::Error::other("Unsafe loot settings path"));
    }
    let mut guards = Vec::new();
    for path in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let open = || {
            OpenOptions::new()
                .access_mode(0x80) // FILE_READ_ATTRIBUTES
                .share_mode(1 | 2)
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .open(path)
        };
        let file = match open() {
            Err(e) if create && e.kind() == ErrorKind::NotFound => match fs::create_dir(path) {
                Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
                _ => open()?,
            },
            result => result?,
        };
        let meta = file.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
            return Err(io::Error::other("Unsafe loot settings directory"));
        }
        guards.push(file);
    }
    Ok(guards)
}

const DELETE: u32 = 0x0001_0000;

fn open_input(path: &Path, moving: bool) -> io::Result<Option<File>> {
    let file = match OpenOptions::new()
        .read(true)
        .access_mode(0x8000_0000 | if moving { DELETE } else { 0 })
        .share_mode(1)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::other("Unsafe loot settings file"));
    }
    if moving && meta.permissions().readonly() {
        return Err(io::Error::other("Read-only loot settings file"));
    }
    Ok(Some(file))
}

#[cfg(target_os = "linux")]
fn display_path(path: &Path) -> PathBuf {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if parent.to_str().is_some_and(|p| p.starts_with("/proc/self/fd/")) {
            if let Ok(real_dir) = fs::read_link(parent) {
                return real_dir.join(name);
            }
        }
    }
    path.to_path_buf()
}

#[cfg(not(target_os = "linux"))]
fn display_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

// Inspect both destinations before staging anything. Repeat the check on
// the DELETE-capable handle in open_input in case attributes changed.
fn read_destination(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = open_input(path, false).map_err(|e| e.to_string())?;
    if let Some(file) = &file {
        if file.metadata().map_err(|e| e.to_string())?.permissions().readonly() {
            return Err(format!("Read-only loot file: {}", display_path(path).display()));
        }
    }
    contents(file.as_ref()).map_err(|e| e.to_string())
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    contents(open_input(path, false)?.as_ref())
}

fn bounded(file: &File) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("Loot file exceeds 1 MiB"));
    }
    Ok(bytes)
}

fn contents(file: Option<&File>) -> io::Result<Option<Vec<u8>>> {
    file.map(bounded).transpose()
}

fn optional<T>(
    dir: &Path,
    name: &str,
    parse: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Result<Option<T>, String> {
    read(&dir.join(name))
        .map_err(|e| e.to_string())
        .and_then(|bytes| bytes.as_deref().map(parse).transpose())
        .map_err(|e| format!("{name}: {e}"))
}

fn flags(bytes: &[u8]) -> Result<Flags, String> {
    // serde also accepts positional arrays for structs. Require a named object.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err("Expected a settings object".into());
    }
    let saved: Flags = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    validate_alternates(&saved.profiles)?;
    check_flag_values(bytes)?;
    Ok(saved)
}

// Compare exact decimal coefficients and powers of ten, never two rounded
// floats. Input is a valid JSON number from a bounded settings file.
fn decimal(token: &str) -> Option<(bool, String, i64)> {
    let negative = token.starts_with('-');
    let unsigned = token.strip_prefix('-').unwrap_or(token);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Some((negative, String::new(), 0));
    }
    let coefficient = significant.trim_end_matches('0');
    let zeros = significant.len() - coefficient.len();
    let power = exponent.parse::<i64>().ok()?.checked_add(zeros as i64 - fraction.len() as i64)?;
    Some((negative, coefficient.to_owned(), power))
}

// Called only after serde has validated the entire document. Inspect original
// tokens before relying on flattened maps, which lose duplicate keys, and
// Value numbers, which may have lost digits. No raw_value feature is needed.
fn check_flag_values(bytes: &[u8]) -> Result<(), String> {
    let mut objects = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        i += 1;
        match bytes[start] {
            b'{' => objects.push(std::collections::HashSet::<String>::new()),
            b'}' => { let _ = objects.pop(); }
            b'"' => {
                while i < bytes.len() {
                    let c = bytes[i];
                    i += 1;
                    if c == b'"' { break; }
                    if c == b'\\' { i += 1; }
                }
                let end = i;
                while bytes.get(i).is_some_and(u8::is_ascii_whitespace) { i += 1; }
                if bytes.get(i) == Some(&b':') {
                    let key: String = serde_json::from_slice(&bytes[start..end]).map_err(|e| e.to_string())?;
                    if !objects.last_mut().is_some_and(|keys| keys.insert(key)) {
                        return Err("Duplicate loot settings key".into());
                    }
                }
            }
            b'-' | b'0'..=b'9' => {
                while i < bytes.len() && matches!(bytes[i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'-' | b'+') {
                    i += 1;
                }
                let token = std::str::from_utf8(&bytes[start..i]).map_err(|e| e.to_string())?;
                let number: serde_json::Number = serde_json::from_str(token).map_err(|e| e.to_string())?;
                let written = serde_json::to_string(&number).map_err(|e| e.to_string())?;
                if token != written && !matches!((decimal(token), decimal(&written)), (Some(a), Some(b)) if a == b) {
                    return Err("Cannot preserve loot settings number exactly".into());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_alternates(profiles: &[Profile]) -> Result<(), String> {
    let mut total = 0;
    for profile in profiles {
        // Deserializing a nested Profile alone does not enforce its native limits.
        total += profile.encode()?.len();
        if total > MAX_BYTES {
            return Err("Alternate profiles exceed 1 MiB".into());
        }
    }
    Ok(())
}

const LOCK: &str = "loot-settings.lock";
const FIRST_SAVE: &str = "loot-settings.first-save";
const FIRST_RECORD: &[u8] = b"loot-settings/v1\nloot.fltr=absent\n";
const STALE: &str = "Loot files changed. Preserve edits before Reload.";

fn absent(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.to_string()),
    }
}

fn recovery_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.previous"))
}

fn check_recovery(dir: &Path, display_dir: &Path) -> Result<(), String> {
    let marker = dir.join(FIRST_SAVE);
    if !absent(&marker)? {
        // Never interpret an unknown record as permission to delete or repair.
        let status = match read(&marker) {
            Ok(Some(bytes)) if bytes == FIRST_RECORD => "Interrupted first loot save",
            _ => "Invalid or inaccessible loot recovery marker",
        };
        return Err(format!("{status}. Review files before continuing: {}", display_dir.join(FIRST_SAVE).display()));
    }
    for name in [PROFILE, FLAGS] {
        let path = recovery_path(dir, name);
        if !absent(&path)? {
            return Err(format!("Review interrupted loot save before continuing: {}", recovery_path(display_dir, name).display()));
        }
    }
    Ok(())
}

// The writer lock. Windows: a delete-on-close file nobody else can open while it exists, so its presence means a
// save is running. Unix: an advisory exclusive lock on the file (the kernel drops it when the process ends, however
// it ends), and the file is unlinked on release. A lock file left behind by a crash holds no lock and is reused.
#[cfg(windows)]
type Writer = File;

#[cfg(windows)]
fn writer(dir: &Path) -> Result<Writer, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(0x0400_0000 | OPEN_REPARSE_POINT)
        .open(dir.join(LOCK))
        .map_err(|e| e.to_string())
}

#[cfg(unix)]
struct Writer {
    file: File,
    dir: File,
}

#[cfg(unix)]
impl Drop for Writer {
    fn drop(&mut self) {
        // Unlink relative to the pinned directory fd while the lock is still held, and only our locked inode.
        if let (Ok(held), Ok(named)) = (
            self.file.metadata(),
            crate::unix_fs_compat::stat_at_identity(&self.dir, LOCK),
        ) {
            if crate::unix_fs_compat::identity(&held) == named {
                let _ = crate::unix_fs_compat::unlinkat_file(&self.dir, LOCK);
            }
        }
    }
}

#[cfg(unix)]
fn writer_at(dir_fd: &File) -> Result<Writer, String> {
    let dir = dir_fd.try_clone().map_err(|e| e.to_string())?;
    match crate::unix_fs_compat::lock_file_exclusive_at(&dir, LOCK) {
        Ok(Some(file)) => Ok(Writer { file, dir }),
        Ok(None) => Err("Loot save in progress. Retry.".into()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(all(unix, test))]
fn writer(dir: &Path) -> Result<Writer, String> {
    let guards = pin(dir, true).map_err(|e| e.to_string())?;
    writer_at(guards.last().unwrap())
}

// Is a writer inside its save? Windows: the lock file exists. Unix: it exists as a regular file and its exclusive
// lock is held (a leftover file with no holder is stale, not a save in progress). Opened relative to the pinned
// directory fd with O_NOFOLLOW | O_NONBLOCK so a FIFO cannot block.
#[cfg(windows)]
fn save_in_progress(dir: &Path) -> Result<bool, String> {
    Ok(!absent(&dir.join(LOCK))?)
}

#[cfg(unix)]
fn save_in_progress_at(dir_fd: &File) -> Result<bool, String> {
    let file = match crate::unix_fs_compat::openat_file(dir_fd, LOCK, libc::O_RDONLY, 0) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        result => result.map_err(|e| e.to_string())?,
    };
    if !file.metadata().map_err(|e| e.to_string())?.file_type().is_file() {
        return Err("Unsafe loot lock file".into());
    }
    // A shared lock is granted unless a writer holds the exclusive one; it is released as `file` drops.
    Ok(!crate::unix_fs_compat::try_lock_shared(&file).map_err(|e| e.to_string())?)
}

#[cfg(test)]
fn load_in(dir: &Path) -> Result<Settings, String> {
    load_with(dir, &ModDefaults::default())
}

fn load_with(dir: &Path, mods: &ModDefaults) -> Result<Settings, String> {
    let display_dir = dir;
    let guards = match pin(dir, false) {
        // Successfully observed an empty store. None is reserved for a
        // fallback that never established a trustworthy disk baseline.
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let mut settings = Settings {
                baseline: Some(Baseline::default()).into(),
                ..Settings::default()
            };
            mods.fill(&mut settings, false, false);
            return Ok(settings);
        }
        result => result.map_err(|e| e.to_string())?,
    };
    #[cfg(target_os = "linux")]
    let pinned_dir = PathBuf::from(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(guards.last().unwrap())));
    #[cfg(target_os = "linux")]
    let dir = pinned_dir.as_path();
    // Loading remains read-only. Pin both existing files simultaneously against
    // writes and replacement. Recheck absent names and the writer marker while
    // the handles are live, including a first save into an empty directory.
    let idle = || {
        #[cfg(windows)]
        let busy = save_in_progress(dir)?;
        #[cfg(unix)]
        let busy = save_in_progress_at(guards.last().unwrap())?;
        if busy {
            return Err("Loot save in progress. Retry Reload.".to_owned());
        }
        check_recovery(dir, display_dir)
    };
    idle()?;
    let profile = open_input(&dir.join(PROFILE), false).map_err(|e| e.to_string())?;
    let prefs = open_input(&dir.join(FLAGS), false).map_err(|e| e.to_string())?;
    if (profile.is_none() && !absent(&dir.join(PROFILE))?)
        || (prefs.is_none() && !absent(&dir.join(FLAGS))?)
    {
        return Err(STALE.into());
    }
    idle()?;
    let raw = contents(profile.as_ref()).map_err(|e| e.to_string())?;
    let switches = contents(prefs.as_ref()).map_err(|e| e.to_string())?;
    let native = raw.as_deref().map(Profile::parse).transpose()
        .map_err(|e| format!("{PROFILE}: {e}"))?.unwrap_or_default();
    let flags = switches.as_deref().map(flags).transpose()
        .map_err(|e| format!("{FLAGS}: {e}"))?.unwrap_or_default();
    let advanced = optional(dir, ADVANCED, Script::parse)?;
    let plugin = optional(dir, PLUGIN, Plugin::parse)?;
    let (user_advanced, user_plugin) = (advanced.is_some(), plugin.is_some());
    let mut settings = Settings {
        baseline: Some(Baseline::new(raw, switches.is_some(), &flags)).into(),
        native,
        profiles: flags.profiles,
        advanced: advanced.unwrap_or_default(),
        plugin,
        enabled: flags.enabled,
        advanced_enabled: flags.advanced_enabled,
        ..Settings::default()
    };
    mods.fill(&mut settings, user_advanced, user_plugin);
    Ok(settings)
}

fn save_in(dir: &Path, settings: &Settings) -> Result<(), String> {
    let profile = settings.native.encode()?;
    validate_alternates(&settings.profiles)?;
    let display_dir = dir;
    let guards = pin(dir, true).map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    let pinned_dir = PathBuf::from(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(guards.last().unwrap())));
    #[cfg(target_os = "linux")]
    let dir = pinned_dir.as_path();
    #[cfg(windows)]
    let _writer = writer(dir)?;
    #[cfg(unix)]
    let _writer = writer_at(guards.last().unwrap())?;
    check_recovery(dir, display_dir)?;
    let switches = read_destination(&dir.join(FLAGS))?;
    let mut saved = switches.as_deref().map(flags).transpose()?.unwrap_or_default();
    let original = read_destination(&dir.join(PROFILE))?;
    let disk = original.as_deref().map(Profile::parse).transpose()?.unwrap_or_default();
    let current = Baseline::new(original.clone(), switches.is_some(), &saved);
    // A failed load falls back to default settings. Never overwrite an
    // existing pair in that state, even when it contains only empty profiles.
    let mut baseline = settings.baseline.borrow_mut();
    let identical = original.as_ref() == Some(&profile)
        && saved.enabled == settings.enabled
        && saved.advanced_enabled == settings.advanced_enabled
        && saved.profiles == settings.profiles;
    let mut adopt = false;
    if let Some(previous) = baseline.as_ref() {
        if previous != &current {
            // Another writer may have completed the same first save. Only
            // converge from observed absence, never over a divergent edit.
            if previous.original.is_some() || previous.flags_present || !identical {
                return Err(STALE.into());
            }
            adopt = true;
        }
    } else if original.is_some() || switches.is_some() {
        // A no-op after a failed load still confers no write authority.
        return if identical { Ok(()) } else { Err(STALE.into()) };
    }
    let mut names = std::collections::HashSet::new();
    for p in std::iter::once(&settings.native).chain(&settings.profiles) {
        if !names.insert(p.name.to_ascii_lowercase()) {
            return Err("Duplicate profile name. Rename before saving.".into());
        }
    }
    if adopt {
        // Recheck both reads under the writer lock without rewriting either
        // file, including any unknown keys in the competing settings.
        let _active = checked(&dir.join(PROFILE), original.as_deref(), false)?;
        let _prefs = checked(&dir.join(FLAGS), switches.as_deref(), false)?;
        *baseline = Some(current);
        return Ok(());
    }
    saved.enabled = settings.enabled;
    saved.advanced_enabled = settings.advanced_enabled;
    saved.profiles.clone_from(&settings.profiles);
    let next = serde_json::to_vec(&saved).map_err(|e| e.to_string())?;
    if next.len() > MAX_BYTES {
        return Err("Loot settings exceed 1 MiB".into());
    }
    let prefs = stage(dir, FLAGS, &next).map_err(|e| e.to_string())?;
    let unchanged = original.is_some() && disk == settings.native;
    let native = if unchanged {
        None
    } else {
        Some(stage(dir, PROFILE, &profile).map_err(|e| e.to_string())?)
    };
    publish_pair(dir, original.as_deref(), switches.as_deref(), native, prefs)?;
    let committed = if unchanged { original } else { Some(profile) };
    *baseline = Some(Baseline::new(committed, true, &saved));
    Ok(())
}

// Rename only the handle whose bytes we checked. Never replace a racing
// destination, and never unlink an unverified pathname during cleanup.
#[cfg(windows)]
mod handle {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(
            file: *mut c_void, class: i32, info: *const c_void, size: u32,
        ) -> i32;
    }

    #[repr(C)]
    struct Rename {
        flags: u32,
        root: *mut c_void,
        bytes: u32,
        name: [u16; 260],
    }

    pub(super) fn move_to(file: &File, path: &Path) -> io::Result<()> {
        let name: Vec<_> = path.as_os_str().encode_wide()
            .map(|c| if c == 47 { 92 } else { c }).collect();
        if name.len() >= 260 || !path.is_absolute() || name.contains(&0) {
            return Err(io::Error::other("Invalid or long loot settings path"));
        }
        let mut info = Rename {
            flags: 0,
            root: std::ptr::null_mut(),
            bytes: (name.len() * 2) as u32,
            name: [0; 260],
        };
        info.name[..name.len()].copy_from_slice(&name);
        // SAFETY: FileRenameInfo with no replace flag, a live DELETE-capable
        // source handle and an absolute UTF-16 destination in the C buffer.
        if unsafe {
            SetFileInformationByHandle(file.as_raw_handle(), 3, (&raw const info).cast(),
                size_of::<Rename>() as u32)
        } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn discard(file: &File) -> io::Result<()> {
        let delete: u8 = 1;
        // SAFETY: FileDispositionInfo takes a BOOLEAN and marks this handle's file.
        if unsafe {
            SetFileInformationByHandle(file.as_raw_handle(), 4, (&raw const delete).cast(), 1)
        } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn discard_in(file: &File, _dir: &Path) -> io::Result<()> {
        discard(file)
    }
}

// Unix: the name of an open file comes from /proc/self/fd/N. A rename moves the file's own directory entry, so that
// name follows the file through later moves (a hard link and an unlink would leave the descriptor pointing at a
// deleted name). renameat2(RENAME_NOREPLACE) refuses an existing destination with EEXIST, never replacing a racing
// one. Unlike the Windows handle rename, the source is still named by path: it is checked to be the inode this
// handle holds just before the call, which narrows the window to the call itself (the writer lock keeps every
// cooperating saver out of it). A file already unlinked (" (deleted)") has no name to move.
#[cfg(unix)]
mod handle {
    use super::*;
    use crate::unix_fs_compat::identity;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    fn name_of(file: &File) -> io::Result<PathBuf> {
        let path = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        if path.as_os_str().as_bytes().ends_with(b" (deleted)") {
            return Err(io::Error::new(ErrorKind::NotFound, "The loot file was already removed"));
        }
        Ok(path)
    }

    // `name` refers to the inode `file` holds.
    fn is_same(file: &File, name: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(name) {
            Ok(named) => Ok(identity(&named) == identity(&file.metadata()?)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    // If `path` is `/proc/self/fd/<dir_fd>/<leaf>`, extract `(dir_fd, leaf)` so renameat2 runs strictly relative to
    // the pinned directory descriptor without traversing any ancestor of the store path.
    fn pinned_fd_target(path: &Path) -> Option<(libc::c_int, &std::ffi::OsStr)> {
        let leaf = path.file_name()?;
        let parent = path.parent()?.to_str()?;
        let fd_str = parent.strip_prefix("/proc/self/fd/")?;
        let dir_fd: libc::c_int = fd_str.parse().ok()?;
        Some((dir_fd, leaf))
    }

    pub(super) fn move_to(file: &File, path: &Path) -> io::Result<()> {
        if !path.is_absolute() {
            return Err(io::Error::other("Invalid loot settings path"));
        }
        let old = name_of(file)?;
        if let Some((dir_fd, dst_leaf)) = pinned_fd_target(path) {
            let src_leaf = old.file_name().ok_or_else(|| io::Error::other("Invalid loot settings path"))?;
            let src_str = src_leaf.to_str().ok_or_else(|| io::Error::other("Invalid loot settings path"))?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let csrc = std::ffi::CString::new(src_leaf.as_bytes()).map_err(io::Error::other)?;
            if unsafe { libc::fstatat(dir_fd, csrc.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0
                || (st.st_dev as u64, st.st_ino as u64) != identity(&file.metadata()?)
            {
                return Err(io::Error::other(format!("The loot file changed under {src_str}")));
            }
            let cdst = std::ffi::CString::new(dst_leaf.as_bytes())
                .map_err(|_| io::Error::other("Invalid loot settings path"))?;
            let moved = unsafe {
                libc::renameat2(dir_fd, csrc.as_ptr(), dir_fd, cdst.as_ptr(), libc::RENAME_NOREPLACE)
            };
            if moved != 0 {
                let error = io::Error::last_os_error();
                return Err(match error.raw_os_error() {
                    Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP) => io::Error::other(
                        "The loot settings folder's filesystem cannot rename without replacing",
                    ),
                    _ => error,
                });
            }
            return Ok(());
        }
        if !is_same(file, &old)? {
            return Err(io::Error::other("The loot file changed under its name"));
        }
        let from = std::ffi::CString::new(old.as_os_str().as_bytes()).map_err(io::Error::other)?;
        let to = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::other("Invalid loot settings path"))?;
        // SAFETY: two NUL-terminated absolute paths that outlive the call; RENAME_NOREPLACE never overwrites `to`.
        let moved = unsafe {
            libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE)
        };
        if moved != 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP) => io::Error::other(
                    "The loot settings folder's filesystem cannot rename without replacing",
                ),
                _ => error,
            });
        }
        Ok(())
    }

    fn pinned_dir_fd(dir: &Path) -> Option<libc::c_int> {
        let fd_str = dir.to_str()?.strip_prefix("/proc/self/fd/")?;
        fd_str.parse().ok()
    }

    // Remove the file's name relative to `dir` when `dir` is a pinned `/proc/self/fd/<N>` handle, verifying the entry
    // under `dir_fd` still refers to this inode before calling unlinkat.
    pub(super) fn discard_in(file: &File, dir: &Path) -> io::Result<()> {
        if let Some(dir_fd) = pinned_dir_fd(dir) {
            let name = match name_of(file) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            };
            let Some(leaf) = name.file_name() else {
                return Ok(());
            };
            let cleaf = std::ffi::CString::new(leaf.as_bytes()).map_err(io::Error::other)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstatat(dir_fd, cleaf.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                let err = io::Error::last_os_error();
                return if err.kind() == ErrorKind::NotFound { Ok(()) } else { Err(err) };
            }
            if (st.st_dev as u64, st.st_ino as u64) != identity(&file.metadata()?) {
                return Ok(());
            }
            if unsafe { libc::unlinkat(dir_fd, cleaf.as_ptr(), 0) } != 0 {
                let err = io::Error::last_os_error();
                return if err.kind() == ErrorKind::NotFound { Ok(()) } else { Err(err) };
            }
            return Ok(());
        }
        discard(file)
    }

    // Remove the file's name, only while that name still is this inode.
    pub(super) fn discard(file: &File) -> io::Result<()> {
        match name_of(file) {
            Ok(name) if is_same(file, &name)? => fs::remove_file(name),
            Ok(_) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

struct Staged {
    file: File,
    dir: PathBuf,
    keep: bool,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.keep {
            let _ = handle::discard_in(&self.file, &self.dir);
        }
    }
}

fn stage(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<Staged> {
    let path = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let file = OpenOptions::new().write(true).create_new(true)
        .access_mode(0xc000_0000 | DELETE).share_mode(0)
        .custom_flags(OPEN_REPARSE_POINT).open(path)?;
    let mut staged = Staged { file, dir: dir.to_path_buf(), keep: false };
    staged.file.write_all(bytes)?;
    staged.file.sync_all()?;
    Ok(staged)
}

fn checked(path: &Path, expected: Option<&[u8]>, moving: bool) -> Result<Option<File>, String> {
    let file = open_input(path, moving).map_err(|e| e.to_string())?;
    if contents(file.as_ref()).map_err(|e| e.to_string())?.as_deref() != expected {
        return Err(STALE.into());
    }
    Ok(file)
}

fn restore(dir: &Path, name: &str, old: Option<&File>, error: String) -> String {
    if let Some(file) = old {
        if let Err(e) = handle::move_to(file, &dir.join(name)) {
            return format!("{error}. Restore failed: {e}. Original at {}", display_path(&recovery_path(dir, name)).display());
        }
    }
    error
}

fn publish_one(dir: &Path, name: &str, old: Option<&File>, staged: &Staged) -> Result<(), String> {
    if let Some(file) = old {
        handle::move_to(file, &recovery_path(dir, name)).map_err(|e| e.to_string())?;
    }
    handle::move_to(&staged.file, &dir.join(name))
        .map_err(|e| restore(dir, name, old, e.to_string()))
}

// No previous profile can witness this transaction. Unlike the writer lock,
// this exclusive record survives process exit, including a partial write.
fn begin_first_save(dir: &Path) -> io::Result<File> {
    let mut marker = OpenOptions::new().write(true).create_new(true)
        .access_mode(0x4000_0000 | DELETE).share_mode(0)
        .custom_flags(OPEN_REPARSE_POINT).open(dir.join(FIRST_SAVE))?;
    marker.write_all(FIRST_RECORD)?;
    marker.sync_all()?;
    Ok(marker)
}

fn finish_first_save(dir: &Path, marker: Option<File>) -> Result<(), String> {
    if let Some(file) = marker {
        handle::discard_in(&file, dir).map_err(|e| format!("Review {FIRST_SAVE}: {e}"))?;
    }
    Ok(())
}

fn publish_pair(
    dir: &Path, original: Option<&[u8]>, switches: Option<&[u8]>,
    mut native: Option<Staged>, mut prefs: Staged,
) -> Result<(), String> {
    let active = checked(&dir.join(PROFILE), original, native.is_some())?;
    let first = if active.is_none() && native.is_some() {
        Some(begin_first_save(dir).map_err(|e| format!("{FIRST_SAVE}: {e}"))?)
    } else {
        None
    };
    if let Some(stage) = &native {
        if let Err(error) = publish_one(dir, PROFILE, active.as_ref(), stage) {
            finish_first_save(dir, first)?;
            return Err(error);
        }
    }
    // Keep the new active file locked until flags commit. A late edit to
    // either flags or unknown keys aborts the pair without replacing that edit.
    let publish_flags = || {
        let old = checked(&dir.join(FLAGS), switches, true)?;
        publish_one(dir, FLAGS, old.as_ref(), &prefs)?;
        Ok::<_, String>(old)
    };
    let old_flags = match publish_flags() {
        Ok(old) => old,
        Err(error) => {
            let Some(mut pending) = native else { return Err(error) };
            // Remove only our unpublished handle. Report a failed cleanup
            // even when the previous profile was absent.
            pending.keep = true;
            if let Err(e) = handle::discard_in(&pending.file, dir) {
                return Err(format!("{error}. Cannot undo profile save: {e}. Review loot.fltr and any .previous file."));
            }
            drop(pending);
            // The new profile is gone. Keep the marker if flags recovery
            // also failed, so both pieces of recovery evidence survive.
            if first.is_some() && absent(&recovery_path(dir, FLAGS))? {
                finish_first_save(dir, first)?;
            }
            return Err(restore(dir, PROFILE, active.as_ref(), error));
        }
    };
    prefs.keep = true;
    if let Some(stage) = &mut native {
        stage.keep = true;
    }
    // Both names now refer to committed files. If cleanup fails, the
    // recovery marker blocks further saves until the pair has been reviewed.
    for file in [active.as_ref().filter(|_| native.is_some()), old_flags.as_ref()]
        .into_iter().flatten()
    {
        handle::discard_in(file, dir).map_err(|e| format!("Saved, but review .previous files: {e}"))?;
    }
    finish_first_save(dir, first)
}

/// Called only by the explicit Paste action.
pub fn paste_profile() -> Result<Profile, String> {
    Profile::parse(clipboard::read()?.as_bytes())
}

/// Called only by the explicit Copy action.
pub fn copy_profile(profile: &Profile) -> Result<(), String> {
    let bytes = profile.encode()?;
    let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
    clipboard::write(text)
}

// There is no clipboard exchange off Windows: the Paste and Copy actions report this, never panic.
#[cfg(unix)]
mod clipboard {
    const UNAVAILABLE: &str = "The loot profile clipboard is available on Windows only";

    pub(super) fn read() -> Result<String, String> {
        Err(UNAVAILABLE.into())
    }

    pub(super) fn write(_text: &str) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
}

#[cfg(windows)]
mod clipboard {
    use super::MAX_BYTES;
    use std::ffi::c_void;
    use std::ptr;

    type Handle = *mut c_void;
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetActiveWindow() -> Handle;
        fn OpenClipboard(owner: Handle) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(format: u32) -> Handle;
        fn SetClipboardData(format: u32, data: Handle) -> Handle;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
        fn GlobalFree(data: Handle) -> Handle;
        fn GlobalSize(data: Handle) -> usize;
        fn GlobalLock(data: Handle) -> *mut c_void;
        fn GlobalUnlock(data: Handle) -> i32;
    }

    struct Open;
    impl Open {
        fn acquire() -> Result<Self, String> {
            // EmptyClipboard requires an owner window on the calling UI thread.
            unsafe {
                let owner = GetActiveWindow();
                if owner.is_null() || OpenClipboard(owner) == 0 {
                    return Err("Cannot open the clipboard".into());
                }
            }
            Ok(Self)
        }
    }
    impl Drop for Open {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }

    fn decode(units: &[u16]) -> Result<String, String> {
        let end = units
            .iter()
            .position(|&u| u == 0)
            .ok_or("Missing clipboard terminator or oversized profile")?;
        let text = String::from_utf16(&units[..end]).map_err(|e| e.to_string())?;
        if text.len() > MAX_BYTES {
            return Err("Clipboard profile exceeds 1 MiB".into());
        }
        Ok(text)
    }

    pub(super) fn read() -> Result<String, String> {
        let _open = Open::acquire()?;
        // Clipboard owns the block. Borrow only whole UTF-16 units while locked.
        unsafe {
            let data = GetClipboardData(CF_UNICODETEXT);
            if data.is_null() {
                return Err("No clipboard text".into());
            }
            let len = (GlobalSize(data) / 2).min(MAX_BYTES + 1);
            let start = GlobalLock(data).cast::<u16>();
            if start.is_null() {
                return Err("Cannot read clipboard text".into());
            }
            let result = decode(std::slice::from_raw_parts(start, len));
            GlobalUnlock(data);
            result
        }
    }

    fn wide(text: &str) -> Result<Vec<u16>, String> {
        if text.contains('\0') {
            return Err("Embedded NUL in loot profile".into());
        }
        Ok(text.encode_utf16().chain([0]).collect())
    }

    pub(super) fn write(text: &str) -> Result<(), String> {
        let units = wide(text)?;
        let _open = Open::acquire()?;
        // Allocate and populate before emptying. Ownership transfers only on success.
        unsafe {
            let data = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
            if data.is_null() {
                return Err("Cannot allocate clipboard text".into());
            }
            let dest = GlobalLock(data).cast::<u16>();
            if dest.is_null() {
                GlobalFree(data);
                return Err("Cannot lock clipboard text".into());
            }
            ptr::copy_nonoverlapping(units.as_ptr(), dest, units.len());
            GlobalUnlock(data);
            if EmptyClipboard() == 0 || SetClipboardData(CF_UNICODETEXT, data).is_null() {
                GlobalFree(data);
                return Err("Cannot set clipboard text".into());
            }
        }
        Ok(())
    }

    #[test]
    fn native_profile_exchange_handles_utf16_boundaries_without_an_os_clipboard() {
        use crate::loot::native::Profile;

        let parse = |units: &[u16]| Profile::parse(decode(units)?.as_bytes());
        let source = "\u{feff}{\r\n  \"name\":\"Élite 🛡\", \"rules\":[]\r\n}";
        let mut units = wide(source).unwrap();
        let profile = parse(&units).unwrap();
        assert_eq!(profile.name, "Élite 🛡");
        let encoded = profile.encode().unwrap();
        let exported = wide(std::str::from_utf8(&encoded).unwrap()).unwrap();
        assert_eq!(exported.last(), Some(&0));
        assert_eq!(parse(&exported).unwrap(), profile);

        // A terminated prefix must still be a complete UTF-16 string and JSON document.
        let high = units.iter().position(|u| (0xd800..=0xdbff).contains(u)).unwrap();
        units[high + 1] = 0;
        assert!(parse(&units).is_err());
        let mut short = exported.clone();
        let closing = short.len() - 2;
        assert_eq!(short[closing], u16::from(b'}'));
        short[closing] = 0;
        assert!(parse(&short).is_err());
        assert!(parse(&exported[..exported.len() - 1]).is_err());

        // The size limit counts UTF-8 bytes, including BOM and whitespace.
        let mut exact = source.to_owned();
        exact.push_str(&" ".repeat(MAX_BYTES - source.len()));
        assert_eq!(parse(&wide(&exact).unwrap()).unwrap(), profile);
        exact.push(' ');
        let over = wide(&exact).unwrap();
        assert!(over.len() <= MAX_BYTES + 1);
        assert!(decode(&over).is_err());
    }

    #[test]
    fn unicode_conversion_without_opening_clipboard() {
        let text = "Élite 装備 🛡";
        let mut units = wide(text).unwrap();
        units.push(42);
        assert_eq!(decode(&units).unwrap(), text);
        assert!(wide("a\0b").is_err());
        assert!(decode(&[42]).is_err());
        assert!(decode(&[0xd800, 0]).is_err());
        assert!(decode(&wide(&"é".repeat(MAX_BYTES / 2 + 1)).unwrap()).is_err());
    }
}
#[cfg(test)]
mod tests {
    mod interrupt;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "loot-store-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn flags_allow_equivalent_decimals_but_reject_loss_and_duplicate_keys() {
        let exact = br#"{
            "z":[18446744073709551615,-9223372036854775808,1.250,125E-2,0.00100e+3,-0.00],
            "a":[{"id":1},{"id":2}],"42":"\"18446744073709551617\\1e90{}:"
        }"#;
        let parsed = flags(exact).unwrap();
        let encoded = serde_json::to_vec(&parsed).unwrap();
        let reloaded = flags(&encoded).unwrap();
        assert_eq!(parsed.extra, reloaded.extra);
        assert_eq!(reloaded.extra["z"][0].as_u64(), Some(u64::MAX));
        assert_eq!(reloaded.extra["z"][1].as_i64(), Some(i64::MIN));
        assert_eq!(reloaded.extra["z"][2].as_f64(), Some(1.25));
        assert_eq!(reloaded.extra["z"][3].as_f64(), Some(1.25));
        assert_eq!(reloaded.extra["z"][4].as_f64(), Some(1.0));
        for invalid in [
            r#"{"future":{"id":18446744073709551617}}"#,
            r#"{"future":[-9223372036854775809]}"#,
            r#"{"future":0.1234567890123456789012345}"#,
            r#"{"future":1e-500}"#,
            r#"{"future":false,"f\u0075ture":true}"#,
            r#"{"future":[{"x":null,"x":null}]}"#,
            r#"{"future":{"a\"b":1,"a\u0022b":2}}"#,
        ] {
            assert!(flags(invalid.as_bytes()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn unsafe_late_flags_edits_survive_save_attempts() {
        let root = Scratch::new();
        let dir = &root.0;
        fs::write(dir.join(FLAGS), br#"{"future":1.250}"#).unwrap();
        let mut settings = load_in(dir).unwrap();
        settings.native.name = "Changed".into();
        for manual in [r#"{"id":18446744073709551617}"#, r#"{"x":{"a":1,"a":2}}"#] {
            fs::write(dir.join(FLAGS), manual).unwrap();
            assert!(save_in(dir, &settings).is_err());
            assert!(load_in(dir).is_err());
            assert_eq!(fs::read_to_string(dir.join(FLAGS)).unwrap(), manual);
            assert!(!dir.join(PROFILE).exists());
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        }
        fs::write(dir.join(FLAGS), br#"{"future":125e-2}"#).unwrap();
        save_in(dir, &settings).unwrap();
        let saved = flags(&fs::read(dir.join(FLAGS)).unwrap()).unwrap();
        assert_eq!(saved.extra["future"].as_f64(), Some(1.25));
    }

    #[test]
    fn missing_defaults_then_round_trip_without_rewriting_script() {
        let root = Scratch::new();
        let dir = root.0.join("settings");
        let mut settings = load_in(&dir).unwrap();
        assert!(!settings.enabled && !settings.advanced_enabled);
        assert!(settings.native.rules.is_empty());
        assert!(!dir.exists());
        settings.native.name = "Élite".into();
        settings.enabled = true;
        save_in(&dir, &settings).unwrap();
        assert!(!dir.join(ADVANCED).exists());
        let script = b"{ \"rules\": [] }\r\n";
        fs::write(dir.join(ADVANCED), script).unwrap();
        let mut loaded = load_in(&dir).unwrap();
        assert!(loaded.enabled && !loaded.advanced_enabled);
        assert_eq!(loaded.native.name, "Élite");
        loaded.advanced_enabled = true;
        loaded.enabled = false;
        save_in(&dir, &loaded).unwrap();
        let updated = load_in(&dir).unwrap();
        assert!(!updated.enabled && updated.advanced_enabled);
        assert_eq!(fs::read(dir.join(ADVANCED)).unwrap(), script);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
    }

    #[test]
    fn external_filter_dispatch_and_save_preservation() {
        let root = Scratch::new();
        let dir = &root.0;
        let path = dir.join(PLUGIN);
        let empty = load_in(dir).unwrap();
        assert!(empty.plugin.is_none());
        save_in(dir, &empty).unwrap();
        assert!(!path.exists());

        let item = crate::loot::Facts {
            code: "rin".into(),
            ..Default::default()
        };
        for (bytes, bh) in [
            (&b"\xef\xbb\xbfItemDisplay[rin]:\r\n"[..], true),
            (&b"Hide\r\n"[..], false),
        ] {
            fs::write(&path, bytes).unwrap();
            let settings = load_in(dir).unwrap();
            let plugin = settings.plugin.as_ref().unwrap();
            assert_eq!(matches!(plugin, Plugin::Bh(_)), bh);
            assert_eq!(plugin.evaluate(&item).unwrap().show, Some(false));
            save_in(dir, &settings).unwrap();
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn bh_dispatch_matches_parser_whitespace_and_ignores_commented_rules() {
        let item = crate::loot::Facts {
            code: "rin".into(),
            ..Default::default()
        };
        for gap in ["", " ", "\t", "\u{2003}"] {
            let text = format!(
                "\u{feff}// ItemDisplay[rin]:\r\nOther Setting: 1\r\n\
                 \tItemDisplay{gap}[amu]:\r\n // ItemDisplay [rin]:\r\n\
                 \u{2003}ItemDisplay{gap}[rin]: Found // trailing comment\r\n"
            );
            let plugin = Plugin::parse(text.as_bytes()).unwrap();
            assert!(matches!(plugin, Plugin::Bh(_)));
            assert_eq!(plugin.evaluate(&item).unwrap().name.as_deref(), Some("Found"));
        }

        let plugy = b"\xef\xbb\xbf# ItemDisplay[rin]:\nShow\n # ItemDisplay [amu]:\n SetName ItemDisplay [rin]\n";
        let plugin = Plugin::parse(plugy).unwrap();
        assert!(matches!(plugin, Plugin::Plugy(_)));
        assert_eq!(plugin.evaluate(&item).unwrap().name.as_deref(), Some("ItemDisplay [rin]"));
    }

    #[test]
    fn spaced_bh_directives_keep_bh_errors_without_fallback() {
        for bad in ["[rin", "[rin] name", "[UNSUPPORTED]:", "[rin]: %UNKNOWN%"] {
            let text = format!("\u{feff}// header\n\nItemDisplay \t{bad}");
            let error = Plugin::parse(text.as_bytes()).unwrap_err();
            assert!(error.starts_with("BH line 3:"), "{bad}: {error}");
        }
        let mixed = b"Show\n # comment\n ItemDisplay [rin]:";
        assert!(Plugin::parse(mixed).unwrap_err().starts_with("BH line 1:"));
        assert!(Plugin::parse(b"ItemDisplay [rin]: \xff").is_err());
    }

    #[test]
    fn invalid_external_filter_fails_load_and_survives_save() {
        let root = Scratch::new();
        let path = root.0.join(PLUGIN);
        for bytes in [&b"ItemDisplay["[..], &[0xff, 0xfe][..]] {
            fs::write(&path, bytes).unwrap();
            assert!(load_in(&root.0).unwrap_err().contains(PLUGIN));
            save_in(&root.0, &Settings::default()).unwrap();
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn malformed_files_are_never_repaired_on_load() {
        let root = Scratch::new();
        for name in [PROFILE, ADVANCED, FLAGS] {
            let path = root.0.join(name);
            fs::write(&path, "{").unwrap();
            assert!(load_in(&root.0).unwrap_err().contains(name));
            if name != ADVANCED {
                assert!(save_in(&root.0, &Settings::default()).is_err());
            }
            assert_eq!(fs::read_to_string(&path).unwrap(), "{");
            fs::remove_file(path).unwrap();
        }
        for invalid in [
            r#"{"profiles":[{"name":"overlong profile name","rules":[]}]}"#,
            r#"{"enabled":1}"#,
            "[]",
        ] {
            assert!(flags(invalid.as_bytes()).is_err());
        }
        fs::write(root.0.join(PROFILE), vec![b' '; MAX_BYTES + 1]).unwrap();
        assert!(read(&root.0.join(PROFILE)).is_err());
    }

    #[test]
    fn reject_unsafe_paths_and_non_file_destinations() {
        let root = Scratch::new();
        for path in [
            Path::new("relative"),
            Path::new(r"C:\a\..\b"),
            Path::new(r"C:\a:stream"),
        ] {
            assert!(pin(path, false).is_err());
        }
        fs::create_dir(root.0.join(FLAGS)).unwrap();
        assert!(load_in(&root.0).is_err());
        assert!(save_in(&root.0, &Settings::default()).is_err());
        assert!(!root.0.join(PROFILE).exists());
    }

    #[test]
    fn swapped_profiles_keep_unknown_settings_and_single_profile_exchange() {
        let root = Scratch::new();
        let dir = &root.0;
        fs::write(dir.join(FLAGS), br#"{"future":{"a":[true,3]}}"#).unwrap();
        let mut settings = load_in(dir).unwrap();
        assert!(settings.profiles.is_empty());
        settings.native.name = "first".into();
        settings.profiles.push(Profile {
            name: "second".into(),
            ..Profile::default()
        });
        save_in(dir, &settings).unwrap();
        let mut loaded = load_in(dir).unwrap();
        std::mem::swap(&mut loaded.native, &mut loaded.profiles[0]);
        save_in(dir, &loaded).unwrap();
        let updated = load_in(dir).unwrap();
        assert_eq!(updated.native.name, "second");
        assert_eq!(updated.profiles, vec![settings.native]);
        assert_eq!(
            fs::read(dir.join(PROFILE)).unwrap(),
            updated.native.encode().unwrap()
        );
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join(FLAGS)).unwrap()).unwrap();
        assert_eq!(json["future"], serde_json::json!({"a":[true,3]}));
        loaded.profiles[0].name = "overlong profile name".into();
        assert!(save_in(dir, &loaded).is_err());
        assert_eq!(load_in(dir).unwrap().profiles, updated.profiles);
    }

    #[test]
    fn load_refuses_in_progress_and_interrupted_profile_swaps() {
        let root = Scratch::new();
        let dir = &root.0;
        let settings = load_in(dir).unwrap();
        let guard = writer(dir).unwrap();
        assert!(load_in(dir).is_err());
        drop(guard);
        let pending = recovery_path(dir, PROFILE);
        fs::write(&pending, b"preserve").unwrap();
        assert!(load_in(dir).is_err());
        assert!(save_in(dir, &settings).is_err());
        assert_eq!(fs::read(&pending).unwrap(), b"preserve");
        assert!(!dir.join(PROFILE).exists());
    }

    #[test]
    fn interrupted_first_profile_blocks_reload_and_save_with_or_without_old_flags() {
        for has_flags in [false, true] {
            let root = Scratch::new();
            let dir = &root.0;
            let old = br#"{"enabled":true,"future":17}"#;
            if has_flags {
                fs::write(dir.join(FLAGS), old).unwrap();
            }
            let settings = load_in(dir).unwrap();
            let bytes = br#"{"name":"New","rules":[]}"#;
            // Simulate exit after publishing the first profile and before flags.
            {
                let _lock = writer(dir).unwrap();
                let _marker = begin_first_save(dir).unwrap();
                let mut native = stage(dir, PROFILE, bytes).unwrap();
                publish_one(dir, PROFILE, None, &native).unwrap();
                native.keep = true;
            }
            assert!(load_in(dir).unwrap_err().contains("Interrupted first"));
            assert!(save_in(dir, &settings).unwrap_err().contains("Interrupted first"));
            assert_eq!(fs::read(dir.join(FIRST_SAVE)).unwrap(), FIRST_RECORD);
            assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), bytes);
            assert_eq!(read(&dir.join(FLAGS)).unwrap(), has_flags.then(|| old.to_vec()));
        }
    }

    #[test]
    fn invalid_first_save_marker_is_not_adopted_or_removed() {
        let root = Scratch::new();
        let dir = &root.0;
        for data in [b"".as_slice(), b"unrelated", &FIRST_RECORD[..FIRST_RECORD.len() - 1]] {
            fs::write(dir.join(FIRST_SAVE), data).unwrap();
            assert!(begin_first_save(dir).is_err());
            assert!(load_in(dir).unwrap_err().contains("Invalid"));
            assert!(save_in(dir, &Settings::default()).unwrap_err().contains("Invalid"));
            assert_eq!(fs::read(dir.join(FIRST_SAVE)).unwrap(), data);
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        }
    }

    #[test]
    fn read_only_destinations_refuse_save_before_staging_and_allow_retry() {
        for (name, existing) in [(FLAGS, false), (FLAGS, true), (PROFILE, true)] {
            let root = Scratch::new();
            let dir = &root.0;
            let old = br#"{"name":"Old","rules":[]}"#;
            if existing {
                fs::write(dir.join(PROFILE), old).unwrap();
            }
            let flags = br#"{"future":42}"#;
            fs::write(dir.join(FLAGS), flags).unwrap();
            let path = dir.join(name);
            let original = fs::metadata(&path).unwrap().permissions();
            let mut protected = original.clone();
            protected.set_readonly(true);
            fs::set_permissions(&path, protected).unwrap();
            let mut settings = load_in(dir).unwrap();
            settings.native.name = "Changed".into();
            let error = save_in(dir, &settings).unwrap_err();
            let still_protected = fs::metadata(&path).unwrap().permissions().readonly();
            fs::set_permissions(&path, original).unwrap();
            assert!(still_protected && error.contains("Read-only"));
            assert_eq!(read(&dir.join(PROFILE)).unwrap(), existing.then(|| old.to_vec()));
            assert_eq!(fs::read(dir.join(FLAGS)).unwrap(), flags);
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1 + usize::from(existing));
            assert!(load_in(dir).is_ok());
            save_in(dir, &settings).unwrap();
            assert_eq!(load_in(dir).unwrap().native.name, "Changed");
            assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
        }
    }

    #[test]
    fn late_manual_changes_and_new_destinations_are_never_replaced() {
        let root = Scratch::new();
        let dir = &root.0;
        let original = br#"{ "name":"Gear", "rules":[] }"#;
        let manual = br#"{"future":"late edit"}"#;
        let changed = br#"{"name":"Other","rules":[]}"#;
        fs::write(dir.join(PROFILE), original).unwrap();
        fs::write(dir.join(FLAGS), manual).unwrap();
        let attempt = |profile: Option<&[u8]>, flags: Option<&[u8]>| {
            let native = stage(dir, PROFILE, changed).unwrap();
            let prefs = stage(dir, FLAGS, b"{}").unwrap();
            publish_pair(dir, profile, flags, Some(native), prefs).unwrap_err()
        };
        // Mismatch on the second file must restore the exact first file.
        assert_eq!(attempt(Some(original), Some(b"{}")), STALE);
        assert_eq!(attempt(Some(original), None), STALE);
        assert_eq!(attempt(Some(changed), Some(manual)), STALE);
        assert_eq!(attempt(None, Some(manual)), STALE);
        assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), original);
        assert_eq!(fs::read(dir.join(FLAGS)).unwrap(), manual);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    }

    #[test]
    fn flags_only_preserves_profile_bytes_and_detects_manual_deletion() {
        let root = Scratch::new();
        let dir = &root.0;
        let original = b"\xef\xbb\xbf{ \"name\":\"\", \"rules\":[] }\r\n";
        fs::write(dir.join(PROFILE), original).unwrap();
        let mut settings = load_in(dir).unwrap();
        settings.enabled = true;
        save_in(dir, &settings).unwrap();
        assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), original);
        fs::remove_file(dir.join(PROFILE)).unwrap();
        assert_eq!(save_in(dir, &settings).unwrap_err(), STALE);
        assert!(!dir.join(PROFILE).exists());
        let mut fresh = load_in(dir).unwrap();
        fresh.enabled = false;
        fs::remove_file(dir.join(FLAGS)).unwrap();
        assert_eq!(save_in(dir, &fresh).unwrap_err(), STALE);
        assert!(!dir.join(FLAGS).exists());
    }

    // Holds a file with a Windows share mode, which has no Unix counterpart.
    #[cfg(windows)]
    #[test]
    fn flags_only_save_rejects_stale_clone_and_retries_after_denied_rename() {
        let root = Scratch::new();
        let dir = &root.0;
        let mut current = load_in(dir).unwrap();
        current.native.name = "Gear".into();
        save_in(dir, &current).unwrap();
        let mut stale = current.clone();
        current.enabled = true;
        save_in(dir, &current).unwrap();
        stale.native.name = "Stale".into();
        assert!(save_in(dir, &stale).unwrap_err().contains("Reload"));
        let saved = load_in(dir).unwrap();
        assert_eq!(saved.native.name, "Gear");
        assert!(saved.enabled);

        current.enabled = false;
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(dir.join(FLAGS))
            .unwrap();
        assert!(!save_in(dir, &current).unwrap_err().contains("Reload"));
        assert!(load_in(dir).unwrap().enabled);
        drop(held);
        save_in(dir, &current).unwrap();
        assert!(!load_in(dir).unwrap().enabled);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    }

    // Holds a file with a Windows share mode, which has no Unix counterpart.
    #[cfg(windows)]
    #[test]
    fn denied_settings_rename_restores_old_profile_or_absence() {
        let root = Scratch::new();
        let dir = &root.0;
        fs::write(dir.join(FLAGS), "{}").unwrap();
        let mut settings = load_in(dir).unwrap();
        // Allow reads but deny delete/rename of the second destination.
        let _held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(dir.join(FLAGS))
            .unwrap();
        settings.enabled = true;
        settings.native.name = "changed".into();
        assert!(!save_in(dir, &settings).unwrap_err().contains("Reload"));
        assert!(!dir.join(PROFILE).exists());
        assert!(!dir.join(FIRST_SAVE).exists());
        let old = br#"{ "name": "old", "rules": [] }"#;
        fs::write(dir.join(PROFILE), old).unwrap();
        let mut settings = load_in(dir).unwrap();
        settings.enabled = true;
        settings.native.name = "changed".into();
        assert!(!save_in(dir, &settings).unwrap_err().contains("Reload"));
        assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), old);
        assert_eq!(fs::read_to_string(dir.join(FLAGS)).unwrap(), "{}");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    }

    #[test]
    fn external_alternate_collision_survives_stale_save_and_can_be_renamed() {
        let root = Scratch::new();
        let dir = &root.0;
        let mut settings = load_in(dir).unwrap();
        settings.native.name = "Gear".into();
        save_in(dir, &settings).unwrap();
        let manual = br#"{"profiles":[{"name":"gEAR","rules":[]}],"future":{"keep":[1,2]}}"#;
        fs::write(dir.join(FLAGS), manual).unwrap();
        settings.native.name = "Local".into();
        assert!(save_in(dir, &settings).unwrap_err().contains("Reload"));
        let mut recovered = load_in(dir).unwrap();
        assert_eq!(recovered.native.name, "Gear");
        assert_eq!(recovered.profiles[0].name, "gEAR");
        assert!(save_in(dir, &recovered).unwrap_err().contains("Duplicate"));
        assert_eq!(fs::read(dir.join(FLAGS)).unwrap(), manual);
        recovered.profiles[0].name = "Spare".into();
        save_in(dir, &recovered).unwrap();
        recovered.enabled = true;
        save_in(dir, &recovered).unwrap();
        let saved = flags(&fs::read(dir.join(FLAGS)).unwrap()).unwrap();
        assert_eq!(saved.extra["future"], serde_json::json!({"keep":[1,2]}));
        assert_eq!(saved.profiles[0].name, "Spare");
        assert!(saved.enabled);
    }

    // Holds a file with a Windows share mode, which has no Unix counterpart.
    #[cfg(windows)]
    #[test]
    fn same_name_rule_edit_and_failed_load_fallback_cannot_be_overwritten() {
        let root = Scratch::new();
        let dir = &root.0;
        let mut settings = load_in(dir).unwrap();
        settings.native.name = "Drops".into();
        save_in(dir, &settings).unwrap();
        let mut stale = settings.clone();
        let manual = br#"{"name":"Drops","rules":[{"name":"Keep","enabled":true,"ruleType":"show","filterEtherealSocketed":false,"itemCode":["r01"]}]}"#;
        fs::write(dir.join(PROFILE), manual).unwrap();
        let before = fs::read(dir.join(FLAGS)).unwrap();
        stale.enabled = true;
        assert!(save_in(dir, &stale).is_err());
        assert!(save_in(dir, &Settings::default()).is_err());
        assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), manual);
        assert_eq!(fs::read(dir.join(FLAGS)).unwrap(), before);
        let mut fresh = load_in(dir).unwrap();
        assert!(!fresh.enabled && !fresh.advanced_enabled);
        let manual_flags = br#"{"future":42}"#;
        fs::write(dir.join(FLAGS), manual_flags).unwrap();
        fresh.enabled = true;
        fresh.native.name = "Renamed".into();
        // A failed publish must roll back the exact manual bytes and leave
        // the loaded baseline usable for a retry without throwing away edits.
        let held = OpenOptions::new().read(true).share_mode(1).open(dir.join(FLAGS)).unwrap();
        assert_ne!(save_in(dir, &fresh).unwrap_err(), STALE);
        assert_eq!(fs::read(dir.join(PROFILE)).unwrap(), manual);
        assert_eq!(fs::read(dir.join(FLAGS)).unwrap(), manual_flags);
        drop(held);
        save_in(dir, &fresh).unwrap();
        assert_eq!(load_in(dir).unwrap().native.name, "Renamed");
        let saved = flags(&fs::read(dir.join(FLAGS)).unwrap()).unwrap();
        assert!(saved.enabled && !saved.advanced_enabled);
        assert_eq!(saved.extra["future"], serde_json::json!(42));
        assert_eq!(load_in(dir).unwrap().native.rules[0].name, "Keep");
    }

    #[test]
    fn failed_native_stage_preserves_both_files_and_existing_temp() {
        let root = Scratch::new();
        let dir = &root.0;
        let mut settings = Settings::default();
        save_in(dir, &settings).unwrap();
        settings.enabled = true;
        settings.native.name = "changed".into();
        let occupied = dir.join(format!("{PROFILE}.{}.tmp", std::process::id()));
        fs::write(&occupied, "occupied").unwrap();
        assert!(save_in(dir, &settings).is_err());
        let old = load_in(dir).unwrap();
        assert!(!old.enabled);
        assert!(old.native.name.is_empty());
        assert_eq!(fs::read_to_string(occupied).unwrap(), "occupied");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
    }

    const MOD_SCRIPT: &[u8] = br#"{"rules":[{"when":{},"show":false}]}"#;
    const USER_SCRIPT: &[u8] = br#"{"rules":[{"when":{},"show":true}]}"#;
    const MOD_BH: &[u8] = b"ItemDisplay[rin]: Mod\r\n";
    const USER_BH: &[u8] = b"ItemDisplay[rin]: User\r\n";

    fn mod_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn standard_mod(dir: &Path) -> (ModDefaults, Vec<String>) {
        build_mod_defaults(vec![
            ("alpha".into(), LootFilterFormat::Advanced, mod_file(dir, "a.json", MOD_SCRIPT)),
            ("beta".into(), LootFilterFormat::Bh, mod_file(dir, "b.filter", MOD_BH)),
        ])
    }

    fn rin() -> crate::loot::Facts {
        crate::loot::Facts { code: "rin".into(), ..Default::default() }
    }

    #[test]
    fn mod_filters_load_as_defaults_in_missing_and_empty_stores() {
        let mods = Scratch::new();
        let (defaults, errors) = standard_mod(&mods.0);
        assert!(errors.is_empty(), "{errors:?}");
        let root = Scratch::new();
        for dir in [root.0.join("absent"), root.0.clone()] {
            let settings = load_with(&dir, &defaults).unwrap();
            assert_eq!(settings.advanced, Script::parse(MOD_SCRIPT).unwrap());
            assert_eq!(settings.advanced_source.as_deref(), Some("alpha"));
            let plugin = settings.plugin.as_ref().unwrap();
            assert!(matches!(plugin, Plugin::Bh(_)));
            assert_eq!(plugin.evaluate(&rin()).unwrap().name.as_deref(), Some("Mod"));
            assert_eq!(settings.plugin_source.as_deref(), Some("beta"));
            assert!(settings.baseline.borrow().is_some());
        }
        assert!(!root.0.join("absent").exists());
    }

    #[test]
    fn user_files_win_per_slot_and_a_broken_user_file_is_never_masked() {
        let mods = Scratch::new();
        let (defaults, _) = standard_mod(&mods.0);
        let root = Scratch::new();
        let dir = &root.0;
        fs::write(dir.join(ADVANCED), USER_SCRIPT).unwrap();
        let settings = load_with(dir, &defaults).unwrap();
        assert_eq!(settings.advanced, Script::parse(USER_SCRIPT).unwrap());
        assert_eq!(settings.advanced_source, None);
        assert_eq!(settings.plugin_source.as_deref(), Some("beta"));

        fs::write(dir.join(PLUGIN), USER_BH).unwrap();
        let settings = load_with(dir, &defaults).unwrap();
        let plugin = settings.plugin.as_ref().unwrap();
        assert_eq!(plugin.evaluate(&rin()).unwrap().name.as_deref(), Some("User"));
        assert_eq!((settings.advanced_source, settings.plugin_source), (None, None));

        // An empty user script is still the user's file.
        fs::write(dir.join(ADVANCED), br#"{"rules":[]}"#).unwrap();
        let settings = load_with(dir, &defaults).unwrap();
        assert!(settings.advanced == Script::default() && settings.advanced_source.is_none());

        fs::write(dir.join(ADVANCED), "{").unwrap();
        assert!(load_with(dir, &defaults).unwrap_err().contains(ADVANCED));
        fs::write(dir.join(ADVANCED), USER_SCRIPT).unwrap();
        fs::write(dir.join(PLUGIN), b"ItemDisplay[").unwrap();
        assert!(load_with(dir, &defaults).unwrap_err().contains(PLUGIN));
    }

    #[test]
    fn mod_filters_are_read_only_and_never_persisted_by_save() {
        let mods = Scratch::new();
        let (defaults, _) = standard_mod(&mods.0);
        for name in ["a.json", "b.filter"] {
            let path = mods.0.join(name);
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_readonly(true);
            fs::set_permissions(&path, perms).unwrap();
        }
        let root = Scratch::new();
        let dir = &root.0;
        let mut settings = load_with(dir, &defaults).unwrap();
        settings.native.name = "Edited".into();
        settings.enabled = true;
        settings.advanced_enabled = true;
        save_in(dir, &settings).unwrap();
        assert!(!dir.join(ADVANCED).exists() && !dir.join(PLUGIN).exists());
        assert_eq!(fs::read(mods.0.join("a.json")).unwrap(), MOD_SCRIPT);
        assert_eq!(fs::read(mods.0.join("b.filter")).unwrap(), MOD_BH);

        let reloaded = load_with(dir, &defaults).unwrap();
        assert_eq!(reloaded.native.name, "Edited");
        assert_eq!(reloaded.advanced_source.as_deref(), Some("alpha"));
        // Without the mod, nothing of its filters was written for the user.
        let plain = load_in(dir).unwrap();
        assert!(plain.advanced == Script::default() && plain.plugin.is_none());
        assert_eq!((plain.advanced_source, plain.plugin_source), (None, None));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    }

    #[test]
    fn mod_filters_share_the_user_size_cap_and_report_rejections() {
        let mods = Scratch::new();
        let dir = &mods.0;
        let over = |first: &[u8]| {
            let mut bytes = first.to_vec();
            bytes.resize(MAX_BYTES + 1, b' ');
            bytes
        };
        let (defaults, errors) = build_mod_defaults(vec![
            ("big-script".into(), LootFilterFormat::Advanced, mod_file(dir, "a.json", &over(MOD_SCRIPT))),
            ("big-bh".into(), LootFilterFormat::Bh, mod_file(dir, "b.filter", &over(MOD_BH))),
        ]);
        assert!(defaults.advanced.is_none() && defaults.plugin.is_none());
        assert_eq!(errors.len(), 2);
        assert!(errors[0].starts_with("big-script:") && errors[0].contains("1 MiB"), "{errors:?}");
        assert!(errors[1].starts_with("big-bh:") && errors[1].contains("1 MiB"), "{errors:?}");

        // Inside the shared read cap, each parser keeps its own tighter limit.
        let mut under = MOD_BH.to_vec();
        under.resize(MAX_BYTES, b' ');
        let (_, errors) = build_mod_defaults(vec![
            ("cap".into(), LootFilterFormat::Bh, mod_file(dir, "c.filter", &under)),
        ]);
        assert_eq!(errors.len(), 1);
        assert!(!errors[0].contains("1 MiB"), "{errors:?}");
    }

    #[test]
    fn rejected_mod_filters_do_not_block_valid_ones_or_user_settings() {
        let mods = Scratch::new();
        let dir = &mods.0;
        fs::create_dir(dir.join("folder")).unwrap();
        let (defaults, errors) = build_mod_defaults(vec![
            ("missing".into(), LootFilterFormat::Advanced, dir.join("nope.json")),
            ("folder".into(), LootFilterFormat::Bh, dir.join("folder")),
            ("garbled".into(), LootFilterFormat::Advanced, mod_file(dir, "g.json", b"{")),
            ("binary".into(), LootFilterFormat::Bh, mod_file(dir, "x.filter", &[0xff, 0xfe])),
            ("good".into(), LootFilterFormat::Advanced, mod_file(dir, "a.json", MOD_SCRIPT)),
        ]);
        let names: Vec<_> = errors.iter().map(|e| e.split(':').next().unwrap()).collect();
        assert_eq!(names, ["missing", "folder", "garbled", "binary"]);
        assert_eq!(defaults.advanced.as_ref().unwrap().0, "good");
        assert!(defaults.plugin.is_none());
        let root = Scratch::new();
        let settings = load_with(&root.0, &defaults).unwrap();
        assert_eq!(settings.advanced_source.as_deref(), Some("good"));
        assert!(settings.plugin.is_none() && settings.plugin_source.is_none());
    }

    #[test]
    fn first_valid_mod_filter_of_a_format_wins() {
        let mods = Scratch::new();
        let dir = &mods.0;
        let (defaults, errors) = build_mod_defaults(vec![
            ("bad".into(), LootFilterFormat::Bh, mod_file(dir, "0.filter", b"ItemDisplay[")),
            ("first".into(), LootFilterFormat::Bh, mod_file(dir, "1.filter", MOD_BH)),
            ("second".into(), LootFilterFormat::Bh, mod_file(dir, "2.filter", USER_BH)),
            ("one".into(), LootFilterFormat::Advanced, mod_file(dir, "1.json", MOD_SCRIPT)),
            ("two".into(), LootFilterFormat::Advanced, mod_file(dir, "2.json", USER_SCRIPT)),
        ]);
        assert_eq!(errors.len(), 1);
        assert_eq!(defaults.plugin.as_ref().unwrap().0, "first");
        assert_eq!(defaults.advanced.as_ref().unwrap().0, "one");
    }

    #[test]
    fn a_bh_declaration_is_parsed_as_bh_even_without_directives() {
        let mods = Scratch::new();
        let (defaults, errors) = build_mod_defaults(vec![
            ("bh".into(), LootFilterFormat::Bh, mod_file(&mods.0, "n.filter", b"\xef\xbb\xbfHide\n")),
        ]);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("BH line 1"), "{errors:?}");
        assert!(defaults.plugin.is_none());
    }

    #[test]
    fn set_mod_filters_replaces_updates_and_clears() {
        let mods = Scratch::new();
        let dir = &mods.0;
        let a = mod_file(dir, "a.json", MOD_SCRIPT);
        let b = mod_file(dir, "b.filter", MOD_BH);
        let installed = || {
            let d = mod_defaults();
            (d.advanced.map(|x| x.0), d.plugin.map(|x| x.0))
        };
        let both = vec![
            ("alpha".to_owned(), LootFilterFormat::Advanced, a.clone()),
            ("beta".to_owned(), LootFilterFormat::Bh, b),
        ];
        assert!(set_mod_filters(both).is_empty());
        assert_eq!(installed(), (Some("alpha".into()), Some("beta".into())));

        let renamed = mod_file(dir, "c.json", USER_SCRIPT);
        let errors = set_mod_filters(vec![
            ("gamma".into(), LootFilterFormat::Advanced, renamed),
            ("gone".into(), LootFilterFormat::Bh, dir.join("gone.filter")),
        ]);
        assert_eq!(errors.len(), 1);
        assert_eq!(installed(), (Some("gamma".into()), None));

        assert!(set_mod_filters(Vec::new()).is_empty());
        assert_eq!(installed(), (None, None));
        let settings = load_with(&dir.join("absent"), &mod_defaults()).unwrap();
        assert!(settings.advanced_source.is_none() && settings.plugin.is_none());
    }
}

// The Unix store: advisory locks, the symlink-refusing pin and rename-by-name moves (the Windows tests above hold
// files with share modes, which Unix does not have).
#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use crate::unix_fs_compat::lock_file_exclusive;

    // A canonical temp path: pin refuses a symlink in any ancestor.
    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            let base = fs::canonicalize(std::env::temp_dir()).unwrap();
            let dir = base.join(format!("loot-unix-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn save_then_load_round_trips_and_leaves_no_lock_or_staging_files() {
        let d = Dir::new("roundtrip");
        let mut settings = load_in(&d.0).unwrap();
        settings.native.name = "Rune hunt".into();
        settings.enabled = true;
        settings.profiles.push(Profile { name: "Spare".into(), ..Default::default() });
        save_in(&d.0, &settings).unwrap();
        assert_eq!(d.names(), [FLAGS, PROFILE]);

        let mut loaded = load_in(&d.0).unwrap();
        assert_eq!(loaded.native.name, "Rune hunt");
        assert!(loaded.enabled && !loaded.advanced_enabled);
        assert_eq!(loaded.profiles.len(), 1);
        assert_eq!(loaded.profiles[0].name, "Spare");

        // A second save replaces both files and discards the .previous copies.
        loaded.native.name = "Second".into();
        loaded.advanced_enabled = true;
        save_in(&d.0, &loaded).unwrap();
        assert_eq!(d.names(), [FLAGS, PROFILE]);
        let again = load_in(&d.0).unwrap();
        assert_eq!(again.native.name, "Second");
        assert!(again.advanced_enabled);
    }

    #[test]
    fn a_stale_lock_file_is_recovered_and_a_held_one_blocks_save_and_load() {
        let d = Dir::new("lock");
        // A crash leaves the lock file behind with no holder: it is stale, not a save in progress.
        fs::write(d.0.join(LOCK), b"").unwrap();
        let mut settings = load_in(&d.0).unwrap();
        settings.native.name = "Recovered".into();
        save_in(&d.0, &settings).unwrap();
        assert!(!d.0.join(LOCK).exists(), "the writer unlinks its lock file on release");
        assert_eq!(load_in(&d.0).unwrap().native.name, "Recovered");

        // A live holder (here another open file description in this process) blocks both operations.
        let mut next = load_in(&d.0).unwrap();
        next.native.name = "Blocked".into();
        let held = lock_file_exclusive(&d.0.join(LOCK)).unwrap().expect("lock");
        assert!(load_in(&d.0).unwrap_err().contains("Loot save in progress"));
        assert!(save_in(&d.0, &next).unwrap_err().contains("Loot save in progress"));
        drop(held);
        save_in(&d.0, &next).unwrap();
        assert_eq!(load_in(&d.0).unwrap().native.name, "Blocked");
    }

    #[test]
    fn pin_refuses_relative_dotdot_and_symlinked_directories() {
        let d = Dir::new("pin");
        let real = d.0.join("real");
        fs::create_dir(&real).unwrap();
        let link = d.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(pin(Path::new("relative/dir"), false).is_err());
        assert!(pin(&real.join("../real"), false).is_err());
        assert!(pin(&link, false).is_err(), "a symlink as the last directory");
        // Creating a descendant never follows the link into `real`.
        assert!(pin(&link.join("sub"), true).is_err());
        assert!(!real.join("sub").exists());
        let mid = pin(&link.join("sub").join("deeper"), true).unwrap_err();
        assert_ne!(mid.kind(), ErrorKind::NotFound);

        let guards = pin(&real, false).unwrap();
        assert!(guards.len() >= 2 && guards.iter().all(|g| g.metadata().unwrap().is_dir()));
        pin(&real.join("a").join("b"), true).unwrap();
        assert!(real.join("a").join("b").is_dir());
        assert_eq!(pin(&real.join("missing"), false).unwrap_err().kind(), ErrorKind::NotFound);
        // The loot store reports an unsafe folder without writing into it.
        assert!(save_in(&link, &Settings::default()).is_err());
        assert!(fs::read_dir(&real).unwrap().all(|e| e.unwrap().file_name() != PROFILE));
    }

    #[test]
    fn handle_moves_follow_the_file_and_never_replace_a_destination() {
        let d = Dir::new("handle");
        let (a, b, c, e) = (d.0.join("a"), d.0.join("b"), d.0.join("c"), d.0.join("e"));
        fs::write(&a, b"A").unwrap();
        fs::write(&b, b"B").unwrap();
        let file = File::open(&a).unwrap();

        let refused = handle::move_to(&file, &b).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::AlreadyExists);
        assert_eq!((fs::read(&a).unwrap(), fs::read(&b).unwrap()), (b"A".to_vec(), b"B".to_vec()));

        handle::move_to(&file, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read(&c).unwrap(), b"A");
        // The handle names the file at its new place: a second move and the discard follow it.
        handle::move_to(&file, &e).unwrap();
        handle::discard(&file).unwrap();
        assert!(!e.exists() && b.exists());
        handle::discard(&file).unwrap(); // already gone: nothing to remove

        // A name that now belongs to another file is never unlinked.
        fs::write(&a, b"first").unwrap();
        let first = File::open(&a).unwrap();
        fs::remove_file(&a).unwrap();
        fs::write(&a, b"other").unwrap();
        handle::discard(&first).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"other");
        assert!(handle::move_to(&first, &d.0.join("z")).is_err());
        assert!(handle::move_to(&File::open(&b).unwrap(), Path::new("relative")).is_err());
    }

    #[test]
    fn the_clipboard_exchange_reports_it_is_unavailable() {
        assert!(clipboard::read().unwrap_err().contains("Windows only"));
        assert!(clipboard::write("{}").unwrap_err().contains("Windows only"));
        assert!(paste_profile().is_err());
    }
}
