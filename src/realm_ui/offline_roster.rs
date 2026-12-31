//! The offline TCP/IP roster. Only --d2r selects native saves.

pub(super) mod create_scan;

use std::collections::BTreeMap;
#[cfg(d2r_world_host)]
use std::fs::File;
use std::fs::read_dir;
use std::io::Read;
use std::path::{Path, PathBuf};

use d2r_ui::frontend::CharacterRow;

/// tcpip-ui: a local character with its save file and its progression (the title byte after the status).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalCharacter {
    pub row: CharacterRow,
    pub path: PathBuf,
    pub progression: u8,
    /// Exact v105 game version. Both Expansion and Reign of the Warlock show as expansion.
    pub native_edition: Option<u8>,
    /// Native creation time, including zero. Classic rows and ambiguous
    /// native display winners carry no authority to select a native save.
    pub native_birth: Option<u32>,
    /// Normal, Nightmare and Hell, from the same native image as this row.
    pub baal: [bool; 3],
}

impl LocalCharacter {
    /// Read identity and progression from one image. Callers still validate
    /// the complete native body before trusting any of its fields.
    pub(super) fn native(path: PathBuf, bytes: &[u8]) -> Option<Self> {
        let (row, progression, edition, birth, baal) = native_row(bytes)?;
        Some(Self { row, path, progression, native_edition: Some(edition), native_birth: Some(birth), baal })
    }

    /// Only an unambiguous supported Expansion or Reign of the Warlock native creator
    /// can offer Terror Zones. Classic (edition 1) has no Terror Zones.
    pub(super) fn terror_difficulties(&self) -> Option<[bool; 3]> {
        if !matches!(
            self.native_edition,
            Some(d2_save::d2r::game_version::EXPANSION | d2_save::d2r::game_version::WARLOCK)
        ) || self.native_birth.is_none()
        {
            return None;
        }
        let max = usize::from(self.max_difficulty());
        Some(std::array::from_fn(|i| i <= max && self.baal[i]))
    }

    /// The highest difficulty the character may enter (0 Normal, 1 Nightmare, 2 Hell).
    /// The save progression byte must reach 4 for Nightmare and 8 for Hell in Classic,
    /// or 5 and 10 respectively in Expansion.
    pub fn max_difficulty(&self) -> u8 {
        let (nightmare, hell) = if self.row.expansion { (5, 10) } else { (4, 8) };
        match self.progression {
            p if p >= hell => 2,
            p if p >= nightmare => 1,
            _ => 0,
        }
    }
}

pub(super) const CLASSIC_DIR: &str = "1.14d-saves";
pub(super) const NATIVE_DIR: &str = "d2r-saves";

fn canonical_path_key(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    #[cfg(windows)]
    {
        let norm = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
        PathBuf::from(norm)
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// All distinct `.d2s` save paths in `directories` whose internal character name matches `name` case-insensitively.
pub(super) fn duplicate_paths_in(directories: impl IntoIterator<Item = PathBuf>, name: &str) -> Vec<PathBuf> {
    let roster = Roster::current();
    let folded = name.to_lowercase();
    let mut seen_dirs = std::collections::BTreeSet::new();
    let mut seen_files = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for dir in directories {
        if !plain_directory(&dir) || !seen_dirs.insert(canonical_path_key(&dir)) {
            continue;
        }
        let Ok(files) = read_dir(&dir) else { continue };
        let mut entries: Vec<_> = files
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("d2s")))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let Ok(metadata) = entry.metadata() else { continue };
            if !metadata.is_file() || is_link(&metadata) {
                continue;
            }
            let path = entry.path();
            if !seen_files.insert(canonical_path_key(&path)) {
                continue;
            }
            if let Some(c) = roster.read(path, &mut |_, _, _| {})
                && c.row.name.to_lowercase() == folded
            {
                out.push(c.path);
            }
        }
    }
    out
}

pub(super) fn nearby_duplicate_paths(name: &str) -> Vec<PathBuf> {
    let roster = Roster::current();
    duplicate_paths_in(roster.nearby_dirs(nearby_roots()), name)
}

/// Lowercase character names and editions (`1` Classic, `2` Expansion, `3` Reign of the Warlock)
/// of unambiguous v105 saves in nearby `d2r-saves/` directories.
pub(super) fn nearby_native_editions() -> std::collections::HashMap<String, u8> {
    use d2_save::d2r::game_version;
    use d2_save::layout::d2r_head::{D2rHead, HeaderLadder, Params, Reader};

    let mut seen_dirs = std::collections::BTreeSet::new();
    let mut seen_files = std::collections::BTreeSet::new();
    // None means duplicated name (ambiguous duplicates are omitted).
    let mut by_name: BTreeMap<String, Option<u8>> = BTreeMap::new();
    for dir in nearby_roots().map(|root| root.join(NATIVE_DIR)) {
        if !plain_directory(&dir) || !seen_dirs.insert(canonical_path_key(&dir)) {
            continue;
        }
        let Ok(files) = read_dir(&dir) else { continue };
        let mut entries: Vec<_> = files
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("d2s")))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let Ok(metadata) = entry.metadata() else { continue };
            if !metadata.is_file() || is_link(&metadata) {
                continue;
            }
            let path = entry.path();
            if !seen_files.insert(canonical_path_key(&path)) {
                continue;
            }
            let Ok(mut file) = create_scan::open_file(&path) else { continue };
            let Ok(size) = file.metadata().map(|m| m.len()) else { continue };
            if size < 833 || size >= u64::from(d2_gs::open_game::D2R_UPLOAD_LIMIT) {
                continue;
            }
            let mut head_bytes = [0u8; 833];
            if file.read_exact(&mut head_bytes).is_err() {
                continue;
            }
            let Ok(head) = D2rHead::read(&mut Reader::new(&head_bytes), &Params::default()) else {
                continue;
            };
            let h = head.header;
            if h.version != crate::ruleset::native_save_version() || u64::from(h.size) != size {
                continue;
            }
            let HeaderLadder::LadderV104(ladder) = h.ladder else { continue };
            let Some(end) = h.preview_name.iter().position(|&b| b == 0) else { continue };
            if !(1..=15).contains(&end) || h.preview_name[end..].iter().any(|&b| b != 0) {
                continue;
            }
            let Ok(name) = std::str::from_utf8(&h.preview_name[..end]) else { continue };
            let folded = name.to_lowercase();
            let edition = match ladder.game_version {
                game_version::CLASSIC if h.class <= 4 => Some(game_version::CLASSIC),
                game_version::EXPANSION if h.class <= 6 => Some(game_version::EXPANSION),
                game_version::WARLOCK if h.class <= 7 => Some(game_version::WARLOCK),
                _ => None,
            };
            by_name
                .entry(folded)
                .and_modify(|slot| *slot = None)
                .or_insert(edition);
        }
    }
    by_name
        .into_iter()
        .filter_map(|(name, ed)| ed.map(|e| (name, e)))
        .collect()
}

/// Lowercase character names and editions of unambiguous convertible v105 saves
/// (edition 1 Classic -> Expansion, edition 2 Expansion -> RotW) in nearby `d2r-saves/` directories.
pub(super) fn nearby_convertible_editions() -> std::collections::HashMap<String, u8> {
    use d2_save::d2r::game_version;
    nearby_native_editions()
        .into_iter()
        .filter(|&(_, ed)| matches!(ed, game_version::CLASSIC | game_version::EXPANSION))
        .collect()
}

pub(super) fn plain_save_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("d2s"))
        && !path.components().any(|c| c == std::path::Component::ParentDir)
        && path.parent().is_some_and(plain_directory)
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !is_link(&m))
}

/// Only staged copies belong to the default roster. A loose file is never a
/// candidate, even when both save directories are absent.
pub(super) fn nearby_saves() -> Vec<LocalCharacter> {
    Roster::current().nearby_in(nearby_roots())
}

fn nearby_roots() -> impl Iterator<Item = PathBuf> {
    create_scan::executable_dir()
        .into_iter()
        .chain(std::env::current_dir().ok())
}

/// Explicit directories (the TCP/IP fixtures) already name the save folders.
pub(super) fn saves_in(directories: impl IntoIterator<Item = PathBuf>) -> Vec<LocalCharacter> {
    Roster::current().scan(directories)
}

#[derive(Clone, Copy)]
enum Roster {
    Classic,
    // Use the same policy as choose() without switching process rules in tests.
    Native(fn(&[u8], &str, u8, Option<u8>) -> Result<(), String>),
}

impl Roster {
    fn current() -> Self {
        if crate::ruleset::d2r() {
            Self::Native(crate::open_game::validate_upload)
        } else {
            Self::Classic
        }
    }

    fn nearby_dirs(self, roots: impl IntoIterator<Item = PathBuf>) -> impl Iterator<Item = PathBuf> {
        let leaf = match self {
            Self::Classic => CLASSIC_DIR,
            Self::Native(_) => NATIVE_DIR,
        };
        roots.into_iter().map(move |dir| dir.join(leaf))
    }

    fn nearby_in(self, roots: impl IntoIterator<Item = PathBuf>) -> Vec<LocalCharacter> {
        self.scan(self.nearby_dirs(roots))
    }

    fn scan(self, directories: impl IntoIterator<Item = PathBuf>) -> Vec<LocalCharacter> {
        self.scan_with_headers(directories, |_, _, _| {})
    }

    fn scan_with_headers(
        self,
        directories: impl IntoIterator<Item = PathBuf>,
        mut observe: impl FnMut(&Path, &str, &[u8]),
    ) -> Vec<LocalCharacter> {
        let mut rows = BTreeMap::new();
        let mut seen_dirs = std::collections::BTreeSet::new();
        let mut seen_files = std::collections::BTreeSet::new();
        for dir in directories {
            if !plain_directory(&dir) {
                continue;
            }
            // Executable and working directories can name the same root (even with different drive casing or slashes).
            // Do not mistake a second visit for a duplicate identity.
            if !seen_dirs.insert(canonical_path_key(&dir)) {
                continue;
            }
            let Ok(files) = read_dir(dir) else { continue };
            let mut entries: Vec<_> = files.flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("d2s")))
                .collect();
            // The worker scans again on Play / Join. Keep the same winner for
            // two copies with the same internal name in the same directory.
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let Ok(metadata) = entry.metadata() else { continue };
                if !metadata.is_file() || is_link(&metadata) {
                    continue;
                }
                let path = entry.path();
                if !seen_files.insert(canonical_path_key(&path)) {
                    continue;
                }
                // Only an eligible save can claim a name, even across folders.
                if let Some(c) = self.read(path, &mut observe) {
                    // Keep the display winner. A second eligible native file
                    // makes the name unsafe for Play and Join until refreshed.
                    rows.entry(c.row.name.to_lowercase())
                        .and_modify(|winner: &mut LocalCharacter| {
                            if c.native_edition.is_some() {
                                winner.native_birth = None;
                            }
                        })
                        .or_insert(c);
                }
            }
        }
        rows.into_values().collect()
    }

    fn read(
        self,
        path: PathBuf,
        observe: &mut impl FnMut(&Path, &str, &[u8]),
    ) -> Option<LocalCharacter> {
        let mut file = create_scan::open_file(&path).ok()?;
        let size = file.metadata().ok()?.len();
        match self {
            Self::Classic => {
                // Keep the lightweight v96 preview. The server validates the body.
                use d2_save::layout::head::{Header, Params, Reader};
                if size < 765 {
                    return None;
                }
                let mut bytes = [0; d2_save::save_header::HEADER_LEN];
                file.read_exact(&mut bytes).ok()?;
                let h = Header::read(&mut Reader::new(&bytes), &Params::default()).ok()?;
                if h.version != d2_save::save_header::VERSION || u64::from(h.size) != size || h.class > 6 {
                    return None;
                }
                let name = h.name.split(|&b| b == 0).next()?;
                let (row, progression) = row(
                    name,
                    h.class,
                    h.level,
                    d2_tables::DataProfile::Legacy114d.max_character_level(),
                    h.status,
                    h.progression,
                    h.status & 0x20 != 0,
                    false,
                )?;
                observe(&path, &row.name, &bytes);
                Some(LocalCharacter { row, path, progression, native_edition: None, native_birth: None, baal: [false; 3] })
            }
            Self::Native(validate) => {
                let limit = u64::from(d2_gs::open_game::D2R_UPLOAD_LIMIT);
                if size >= limit {
                    return None;
                }
                let mut bytes = Vec::with_capacity(size as usize);
                file.take(limit).read_to_end(&mut bytes).ok()?;
                if bytes.len() as u64 != size {
                    return None;
                }
                let c = LocalCharacter::native(path, &bytes)?;
                validate(&bytes, &c.row.name, c.row.class, c.native_edition).ok()?;
                Some(c)
            }
        }
    }
}

// The ordinary scan determines membership and the first winner. The title
// listing and clean return retain exact headers only until previewing.
// A second eligible file under a folded name invalidates the evidence.
#[cfg(d2r_world_host)]
pub(super) fn classic_entry(dirs: Option<&[PathBuf]>) -> Vec<(LocalCharacter, Option<Vec<u8>>)> {
    classic_entry_from(dirs, nearby_roots)
}

#[cfg(d2r_world_host)]
fn classic_entry_from<I: IntoIterator<Item = PathBuf>>(
    dirs: Option<&[PathBuf]>,
    roots: impl FnOnce() -> I,
) -> Vec<(LocalCharacter, Option<Vec<u8>>)> {
    let roots = dirs.map_or_else(|| Roster::Classic.nearby_dirs(roots()).collect(), |dirs| dirs.to_vec());
    let mut headers = BTreeMap::<String, Option<(PathBuf, Vec<u8>)>>::new();
    let saves = Roster::Classic.scan_with_headers(roots, |path, name, bytes| {
        headers
            .entry(name.to_lowercase())
            .and_modify(|prior| {
                if prior
                    .as_ref()
                    .is_some_and(|(first, head)| first.as_path() != path || head.as_slice() != bytes)
                {
                    *prior = None;
                }
            })
            .or_insert_with(|| Some((path.to_owned(), bytes.to_vec())));
    });
    saves
        .into_iter()
        .map(|save| {
            let head = headers
                .remove(&save.row.name.to_lowercase())
                .flatten()
                .map(|(_, head)| head);
            (save, head)
        })
        .collect()
}

// The shape of a path the pinned read accepts. Windows: a drive letter, then names that are neither reserved device
// names nor carry `:`, control characters or a trailing dot or space. Unix: an absolute path of plain names.
#[cfg(all(windows, d2r_world_host))]
fn save_path_shape(path: &Path) -> Option<()> {
    let text = path.to_str()?;
    let b = text.as_bytes();
    let unsafe_part = |s: &str| {
        let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        s.is_empty()
            || s.ends_with(['.', ' '])
            || s.chars().any(|c| c.is_control() || r#"<>:"|?*"#.contains(c))
            || matches!(stem.as_str(), "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
            || ["COM", "LPT"].iter().any(|prefix| {
                stem.strip_prefix(*prefix).is_some_and(|tail| {
                    matches!(
                        tail,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{b9}" | "\u{b2}" | "\u{b3}"
                    )
                })
            })
    };
    if b.len() < 3
        || !b[0].is_ascii_alphabetic()
        || b[1] != b':'
        || !matches!(b[2], b'/' | b'\\')
        || !path.extension()?.eq_ignore_ascii_case("d2s")
        || text[3..].split(['/', '\\']).any(unsafe_part)
    {
        return None;
    }
    Some(())
}

#[cfg(all(unix, d2r_world_host))]
fn save_path_shape(path: &Path) -> Option<()> {
    (path.extension()?.eq_ignore_ascii_case("d2s") && crate::unix_fs_compat::is_plain_absolute(path)).then_some(())
}

// Pin every parent through the read. No new inventory reads through links,
// alternate streams, a device path, or a changing file. The ordinary listing
// and the server's admission checks remain independent of this refinement.
#[cfg(d2r_world_host)]
pub(super) fn snapshot_file(path: &Path) -> Option<(File, Vec<File>)> {
    use std::fs::OpenOptions;
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    #[cfg(unix)]
    use crate::unix_fs_compat::OpenOptionsExt;

    const NO_FOLLOW: u32 = 0x0020_0000;
    const DIRECTORY: u32 = 0x0200_0000;
    save_path_shape(path)?;
    let mut pins = Vec::new();
    for dir in path.parent()?.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(DIRECTORY | NO_FOLLOW)
            .open(dir)
            .ok()?;
        let meta = handle.metadata().ok()?;
        if !meta.is_dir() || is_link(&meta) {
            return None;
        }
        pins.push(handle);
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(NO_FOLLOW)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && !is_link(&meta)).then_some((file, pins))
}

// Inspect parents first so a junction in the path cannot redirect the scan.
fn plain_directory(dir: &Path) -> bool {
    // macOS `/var`, `/tmp` and `/etc` are symlinks to `/private/...`. Check the
    // resolved prefix; a symlink in any later component is still refused.
    #[cfg(target_os = "macos")]
    let rewritten = crate::unix_fs_compat::macos_system_prefix(dir);
    #[cfg(target_os = "macos")]
    let dir = rewritten.as_path();
    if dir.components().any(|c| c == std::path::Component::ParentDir) {
        return false;
    }
    let parents: Vec<_> = dir.ancestors().filter(|p| !p.as_os_str().is_empty()).collect();
    parents.into_iter().rev().all(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !is_link(&m)))
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn native_row(bytes: &[u8]) -> Option<(CharacterRow, u8, u8, u32, [bool; 3])> {
    native_row_for(bytes, crate::native_profile::data_profile())
}

fn native_row_for(bytes: &[u8], profile: d2_tables::DataProfile) -> Option<(CharacterRow, u8, u8, u32, [bool; 3])> {
    use d2_save::d2r::game_version;
    use d2_save::layout::d2r_head::{D2rHead, HeaderLadder, Params, Reader};

    // Read the fixed head only. The upload validator checks the complete image.
    let head = D2rHead::read(&mut Reader::new(bytes), &Params::default()).ok()?;
    let h = head.header;
    if h.version != crate::ruleset::save_version_for(profile) || h.size as usize != bytes.len() {
        return None;
    }
    let HeaderLadder::LadderV104(ladder) = h.ladder else { return None };
    let expansion = match ladder.game_version {
        game_version::CLASSIC if h.class <= 4 => false,
        game_version::EXPANSION if h.class <= 6 => true,
        game_version::WARLOCK if h.class <= 7 => true,
        _ => return None,
    };
    // Read the entire 96-byte field. A longer name must never alias a
    // joinable prefix, even when the extra bytes follow the first NUL.
    let end = h.preview_name.iter().position(|&b| b == 0)?;
    if h.preview_name[end..].iter().any(|&b| b != 0) {
        return None;
    }
    // A5Q6 (Eve of Destruction), completed or finished previously.
    // The title alone cannot distinguish entering Hell from completing it.
    let baal = std::array::from_fn(|i| {
        head.quests.records.get(i).and_then(|r| r.words.get(40)).is_some_and(|word| word & 0x8001 != 0)
    });
    row(
        &h.preview_name[..end],
        h.class,
        h.level,
        profile.max_character_level(),
        h.status,
        h.progression & 0x1f,
        expansion,
        h.status & 0x40 != 0,
    )
    .map(|(row, progression)| (row, progression, ladder.game_version, h.create_time, baal))
}

fn row(
    name: &[u8],
    class: u8,
    level: u8,
    max_level: u8,
    status: u8,
    progression: u8,
    expansion: bool,
    ladder: bool,
) -> Option<(CharacterRow, u8)> {
    if !(1..=15).contains(&name.len()) || !(1..=max_level).contains(&level) {
        return None;
    }
    let name = std::str::from_utf8(name).ok()?;
    if name.chars().any(char::is_control) {
        return None;
    }
    let hardcore = status & 0x04 != 0;
    Some((CharacterRow {
        name: name.into(),
        class,
        level,
        hardcore,
        dead: hardcore && status & 0x08 != 0,
        expansion,
        ladder,
        title: d2r_ui::frontend::title_key(class, expansion, hardcore, progression).map(str::to_string),
    }, progression))
}

#[cfg(test)]
mod native_save_qa;

#[cfg(test)]
mod tests {
    use super::*;
    use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
    use d2_save::save_header::{MAGIC, checksum};
    use std::fs;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(case: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("roster-{case}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn seal(bytes: &mut [u8]) {
        let size = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&size.to_le_bytes());
        let sum = checksum(bytes);
        bytes[12..16].copy_from_slice(&sum.to_le_bytes());
    }

    fn classic(class: u8) -> Vec<u8> {
        let mut bytes = vec![0; 765];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&96u32.to_le_bytes());
        bytes[0x14..0x19].copy_from_slice(b"Scout");
        bytes[0x24] = 0x2c;
        bytes[0x25] = 5;
        bytes[0x28] = class;
        bytes[0x2b] = 45;
        seal(&mut bytes);
        bytes
    }

    fn native(name: &[u8], class: u8, edition: u8) -> Vec<u8> {
        let mut bytes = vec![0; 833];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&105u32.to_le_bytes());
        bytes[0x14..0x16].copy_from_slice(&[0x4c, 4]);
        bytes[0x18..0x1c].copy_from_slice(&[class, 16, 30, 42]);
        bytes[0xf8] = edition;
        bytes[0x12b..0x12b + name.len()].copy_from_slice(name);
        bytes[403..413].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
        bytes[701..709].copy_from_slice(b"WS\x01\0\0\0\x50\0");
        bytes[781..785].copy_from_slice(b"\x01\x77\x34\0");
        // A roster candidate must survive the complete native parser. Empty
        // stat, inventory and corpse lists need no installed table records.
        bytes.extend_from_slice(b"gf\xff\x01if");
        bytes.extend_from_slice(&[0; 30]);
        bytes.extend_from_slice(b"JM\0\0JM\0\0");
        if matches!(edition, EXPANSION | WARLOCK) {
            bytes.extend_from_slice(b"jfkf\0");
        }
        if edition == WARLOCK {
            bytes.extend_from_slice(b"\x01\0lf\0\0");
        }
        seal(&mut bytes);
        bytes
    }

    // Use the same structural and checksum checks as validate_upload without
    // changing the process-wide rules or requiring an installed game.
    const NATIVE: Roster = Roster::Native(|bytes, name, class, edition| {
        let save = d2_save::d2r::D2rSave::parse_native(bytes, &d2_tables::TxtSaveTables::default())
            .map_err(|e| e.to_string())?;
        assert_eq!(save.class(), class);
        assert_eq!(Some(save.game_version()), edition);
        let mut expected = [0; 96];
        expected[..name.len()].copy_from_slice(name.as_bytes());
        assert_eq!(save.head.header.preview_name.as_slice(), expected.as_slice());
        Ok(())
    });

    #[test]
    fn native_resealed_truncation_cannot_hide_a_joinable_utf8_warlock() {
        let root = Scratch::new("full-parse");
        let name = "1234567890123\u{e9}";
        let mut valid = native(name.as_bytes(), 7, WARLOCK);
        valid[0x14] = 0x04; // Living hardcore, available to choose.
        seal(&mut valid);
        let mut short = valid.clone();
        short.pop(); // Incomplete empty demon section, with a matching length and checksum.
        seal(&mut short);
        assert!(native_row(&short).is_some());
        fs::write(root.0.join("a.d2s"), short).unwrap();
        fs::write(root.0.join("b.d2s"), native("12345678901234\u{e9}".as_bytes(), 7, WARLOCK)).unwrap();
        assert!(NATIVE.scan([root.0.clone()]).is_empty());

        let path = root.0.join("z.d2s");
        fs::write(&path, valid).unwrap();
        let roster = NATIVE.scan([root.0.clone()]);
        assert_eq!(roster.len(), 1);
        let selected = &roster[0];
        assert_eq!(selected.path, path);
        assert_eq!((selected.row.name.as_str(), selected.row.class), (name, 7));
        assert!(selected.row.hardcore && !selected.row.dead);
    }

    #[test]
    fn formats_and_upload_policy_filter_before_name_deduplication() {
        let root = Scratch::new("mixed");
        let dirs = ["one", "two", "three"].map(|d| root.0.join(d));
        for dir in &dirs {
            fs::create_dir(dir).unwrap();
        }
        let legacy = dirs[0].join("first.d2s");
        let warlock = dirs[1].join("second.D2S");
        let valid = native(b"scout", 7, WARLOCK);
        let mut corrupt = valid.clone();
        corrupt[833] ^= 1;
        fs::write(&legacy, classic(1)).unwrap();
        fs::write(&warlock, &valid).unwrap();
        fs::write(dirs[2].join("bad.d2s"), corrupt).unwrap();
        for order in [[2usize, 0, 1], [1, 0, 2]] {
            let folders = order.map(|i| dirs[i].clone());
            let old = Roster::Classic.scan(folders.clone());
            assert_eq!(old.len(), 1);
            assert_eq!(old[0].path, legacy);
            assert_eq!(old[0].native_edition, None);
            assert_eq!((old[0].row.name.as_str(), old[0].row.class, old[0].row.level), ("Scout", 1, 45));
            assert!(old[0].row.hardcore && old[0].row.dead && old[0].row.expansion);
            assert_eq!(old[0].max_difficulty(), 1);
            let new = NATIVE.scan(folders);
            assert_eq!(new.len(), 1);
            assert_eq!(new[0].path, warlock);
            assert_eq!(new[0].native_edition, Some(WARLOCK));
            assert_eq!((new[0].row.name.as_str(), new[0].row.class), ("scout", 7));
        }
    }

    #[test]
    fn native_birth_tracks_the_image_and_a_late_peer_blocks_the_display_winner() {
        let root = Scratch::new("birth");
        let primary = root.0.join("primary");
        let other = root.0.join("other");
        fs::create_dir(&primary).unwrap();
        fs::create_dir(&other).unwrap();
        let dirs = [primary.clone(), primary.clone(), other.clone()];
        let path = primary.join("first.d2s");
        let mut bytes = native(b"Ash", 7, WARLOCK);
        bytes[0x1c..0x20].copy_from_slice(&1234u32.to_le_bytes());
        seal(&mut bytes);
        fs::write(&path, &bytes).unwrap();
        let before = NATIVE.scan(dirs.clone());
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].native_birth, Some(1234));
        let peer = other.join("late.d2s");
        fs::write(&peer, native(b"aSH", 7, WARLOCK)).unwrap();
        let conflicted = NATIVE.scan(dirs.clone());
        assert_eq!(conflicted.len(), 1);
        assert_eq!(conflicted[0].path, path);
        assert_eq!(conflicted[0].row, before[0].row);
        assert_eq!(conflicted[0].native_birth, None);
        fs::remove_file(peer).unwrap();
        assert_eq!(NATIVE.scan(dirs), before);
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn split_saves_same_slot_never_falls_back_to_loose_or_wrong_mode_files() {
        let root = Scratch::new("split");
        let roots = ["exe", "cwd"].map(|part| root.0.join(part));
        let old = classic(1);
        let new = native(b"Scout", 7, WARLOCK);
        for dir in &roots {
            fs::create_dir(dir).unwrap();
            fs::write(dir.join("loose-old.d2s"), &old).unwrap();
            fs::write(dir.join("loose-new.d2s"), &new).unwrap();
        }
        let classic_rows = || Roster::Classic.nearby_in(roots.clone());
        let native_rows = || NATIVE.nearby_in(roots.clone());
        assert!(classic_rows().is_empty() && native_rows().is_empty());
        // Explicit fixture paths already name their folders.
        assert_eq!(saves_in(roots.clone())[0].path, roots[0].join("loose-old.d2s"));
        assert_eq!(NATIVE.scan(roots.clone())[0].path, roots[0].join("loose-new.d2s"));

        for dir in &roots {
            let legacy = dir.join("1.14d-saves");
            let modern = dir.join("d2r-saves");
            fs::create_dir(&legacy).unwrap();
            fs::create_dir(&modern).unwrap();
            fs::write(legacy.join("wrong.d2s"), &new).unwrap();
            fs::write(modern.join("wrong.d2s"), &old).unwrap();
        }
        assert!(classic_rows().is_empty() && native_rows().is_empty());
        let first = roots[0].join("1.14d-saves").join("Scout.d2s");
        let peer = roots[1].join("1.14d-saves").join("Scout.d2s");
        let other = roots[0].join("d2r-saves").join("Scout.d2s");
        fs::write(&first, &old).unwrap();
        fs::write(&peer, &old).unwrap();
        fs::write(&other, &new).unwrap();
        let legacy = classic_rows();
        let modern = native_rows();
        assert_eq!((legacy.len(), modern.len()), (1, 1));
        assert_eq!(legacy[0].row.name, modern[0].row.name);
        assert_eq!(legacy[0].path, first);
        assert_eq!(modern[0].path, other);
        assert_eq!(modern[0].native_birth, Some(0));
        #[cfg(d2r_world_host)]
        {
            let entry = classic_entry_from(None, || roots.clone());
            assert_eq!(entry[0].0, legacy[0]);
            assert!(entry[0].1.is_none(), "a duplicate suppresses preview evidence");
        }

        fs::remove_file(first).unwrap();
        assert_eq!(classic_rows()[0].path, peer);
        #[cfg(d2r_world_host)]
        {
            let refreshed = classic_entry_from(None, || roots.clone());
            assert_eq!(refreshed[0].0.path, peer);
            assert_eq!(refreshed[0].1.as_deref(), Some(&old[..d2_save::save_header::HEADER_LEN]));
        }
        assert_eq!(native_rows(), modern);
        fs::remove_file(peer).unwrap();
        fs::remove_file(other).unwrap();
        assert!(classic_rows().is_empty() && native_rows().is_empty());
        for dir in &roots {
            assert_eq!(fs::read(dir.join("loose-old.d2s")).unwrap(), old);
            assert_eq!(fs::read(dir.join("loose-new.d2s")).unwrap(), new);
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn split_saves_classic_rejects_redirected_roots_selection_and_writeback() {
        let root = Scratch::new("classic-links");
        let real = root.0.join("real");
        let copies = real.join("1.14d-saves");
        fs::create_dir_all(&copies).unwrap();
        let original = classic(1);
        let slot = copies.join("Scout.d2s");
        fs::write(&slot, &original).unwrap();
        let direct = root.0.join("1.14d-saves");
        let ancestor = root.0.join("linked-parent");
        for (link, target) in [(&direct, &copies), (&ancestor, &real)] {
            #[cfg(windows)]
            crate::open_game::test_junction::create(link, target);
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, link).unwrap();
        }
        assert!(Roster::Classic.nearby_in([root.0.clone(), ancestor.clone()]).is_empty());
        for path in [direct.join("Scout.d2s"), ancestor.join("1.14d-saves").join("Scout.d2s")] {
            assert!(create_scan::read_selected(&path).is_err());
            assert!(crate::open_game::write_back(&path, &classic(2)).is_err());
        }
        assert_eq!(fs::read(&slot).unwrap(), original);
        assert_eq!(fs::read_dir(&copies).unwrap().count(), 1);
        #[cfg(windows)]
        for link in [direct, ancestor] {
            fs::remove_dir(link).unwrap();
        }
        #[cfg(unix)]
        {
            let leaf = copies.join("link.d2s");
            std::os::unix::fs::symlink(&slot, &leaf).unwrap();
            assert!(create_scan::read_selected(&leaf).is_err());
            assert!(crate::open_game::write_back(&leaf, &classic(2)).is_err());
            assert_eq!(Roster::Classic.nearby_in([real])[0].path, slot);
        }
    }

    #[test]
    fn nearby_native_requires_staged_copies_and_preserves_folder_priority() {
        let root = Scratch::new("staged");
        let roots = ["exe", "cwd"].map(|d| root.0.join(d));
        let save = native(b"Scout", 0, EXPANSION);
        for dir in &roots {
            fs::create_dir(dir).unwrap();
            fs::write(dir.join("original.d2s"), &save).unwrap();
        }
        assert!(NATIVE.nearby_in(roots.clone()).is_empty());
        assert!(Roster::Classic.nearby_in(roots.clone()).is_empty());
        for dir in &roots {
            let copies = dir.join("d2r-saves");
            fs::create_dir(&copies).unwrap();
            for name in ["z.d2s", "a.d2s"] {
                fs::write(copies.join(name), &save).unwrap();
            }
        }
        let roster = NATIVE.nearby_in(roots.clone());
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].path, roots[0].join("d2r-saves").join("a.d2s"));
        assert_eq!(fs::read(roots[0].join("original.d2s")).unwrap(), save);
    }

    #[cfg(all(windows, feature = "world"))]
    #[test]
    fn startup_preserves_winner_but_suppresses_duplicate_evidence_and_links() {
        let root = Scratch::new("entry");
        // Scratch canonicalizes to a Windows verbatim path. Exercise the
        // ordinary drive path supplied by a title launch.
        let base = std::env::temp_dir().join(root.0.file_name().unwrap());
        let primary = base.join("primary");
        let other = base.join("other");
        fs::create_dir(&primary).unwrap();
        fs::create_dir(&other).unwrap();
        let path = primary.join("first.d2s");
        let bytes = classic(1);
        fs::write(&path, &bytes).unwrap();
        let same = classic_entry(Some(&[primary.clone(), primary.clone()]));
        assert_eq!(same.len(), 1);
        assert_eq!(same[0].1.as_deref(), Some(&bytes[..d2_save::save_header::HEADER_LEN]));
        let mut copy = bytes;
        copy[20] = b's';
        seal(&mut copy);
        fs::write(other.join("other.d2s"), copy).unwrap();
        let rows = classic_entry(Some(&[primary.clone(), other]));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.path, path);
        assert!(rows[0].1.is_none());
        assert!(snapshot_file(&path).is_some());
        assert!(snapshot_file(&primary.join("../primary/first.d2s")).is_none());
        let link = base.join("linked");
        crate::open_game::test_junction::create(&link, &primary);
        assert!(snapshot_file(&link.join("first.d2s")).is_none());
        fs::remove_dir(link).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn native_skips_a_junction_at_or_above_the_save_root() {
        let root = Scratch::new("junction");
        let real = root.0.join("real");
        let copies = real.join("d2r-saves");
        fs::create_dir_all(&copies).unwrap();
        let save = native(b"Scout", 0, EXPANSION);
        let slot = copies.join("slot.d2s");
        fs::write(&slot, &save).unwrap();
        let direct = root.0.join("d2r-saves");
        let ancestor = root.0.join("linked-parent");
        crate::open_game::test_junction::create(&direct, &copies);
        crate::open_game::test_junction::create(&ancestor, &real);
        assert!(NATIVE.nearby_in([root.0.clone()]).is_empty());
        assert!(NATIVE.nearby_in([ancestor.clone()]).is_empty());
        let rows = NATIVE.nearby_in([ancestor.clone(), real]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, slot);
        fs::remove_dir(ancestor).unwrap();
        fs::remove_dir(direct).unwrap();
        assert_eq!(fs::read(slot).unwrap(), save);
    }

    #[cfg(unix)]
    #[test]
    fn native_rejects_linked_directories_ancestors_and_files() {
        use std::os::unix::fs::symlink;
        let root = Scratch::new("links");
        let original = root.0.join("original.d2s");
        fs::write(&original, native(b"Scout", 0, EXPANSION)).unwrap();
        let link = root.0.join("linked");
        symlink(&root.0, &link).unwrap();
        assert!(NATIVE.scan([link.clone()]).is_empty());
        let copies = root.0.join("copies");
        fs::create_dir(&copies).unwrap();
        symlink(&original, copies.join("copy.d2s")).unwrap();
        assert!(NATIVE.scan([copies.clone()]).is_empty());
        fs::copy(&original, copies.join("plain.d2s")).unwrap();
        assert!(NATIVE.scan([link.join("copies")]).is_empty());
        assert_eq!(NATIVE.scan([copies]).len(), 1);
    }

    #[test]
    fn terror_choice_uses_baal_for_each_difficulty_not_the_title() {
        use d2_save::layout::d2r_head::D2rHead;

        let mut head = D2rHead::decode(&native(b"Scout", 1, WARLOCK)).unwrap();
        head.header.progression = 15;
        head.header.status = 0;
        for (i, word) in [1, 0x7ffe, 0x8000].into_iter().enumerate() {
            head.quests.records[i].words[40] = word;
            head.quests.records[i].words[39] = 1;
        }
        let mut image = head.encode();
        seal(&mut image);
        let mut c = LocalCharacter::native(PathBuf::new(), &image).unwrap();
        assert_eq!(c.terror_difficulties(), Some([true, false, true]));
        c.progression = 5;
        assert_eq!(c.terror_difficulties(), Some([true, false, false]));
        c.native_birth = None;
        assert_eq!(c.terror_difficulties(), None);
        c.native_birth = Some(0);
        c.native_edition = Some(EXPANSION);
        assert_eq!(c.terror_difficulties(), Some([true, false, false]));
        c.progression = 15;
        assert_eq!(c.terror_difficulties(), Some([true, false, true]));
        c.native_edition = Some(CLASSIC);
        assert_eq!(c.terror_difficulties(), None);
    }

    #[test]
    fn native_edition_controls_class_title_and_difficulty() {
        for (edition, class, expansion) in [(CLASSIC, 4, false), (EXPANSION, 6, true), (WARLOCK, 7, true)] {
            let mut save = native(b"Scout", class, edition);
            save[0x14] |= 0x20; // obsolete expansion bit
            let (row, progression, actual, birth, baal) = native_row(&save).unwrap();
            assert_eq!(actual, edition);
            assert!(row.hardcore && row.dead && row.ladder);
            assert_eq!((row.expansion, row.level, progression), (expansion, 42, 4));
            assert_eq!(row.title.as_deref(), if expansion { None } else { Some("@CountPlayerTitle") });
            let c = LocalCharacter { row, path: PathBuf::new(), progression, native_edition: Some(actual), native_birth: Some(birth), baal };
            assert_eq!(c.max_difficulty(), if expansion { 0 } else { 1 });
            save[0x14] = 0x08;
            assert!(!native_row(&save).unwrap().0.dead);
        }
        for (edition, class) in [(0, 0), (4, 0), (CLASSIC, 5), (EXPANSION, 7), (WARLOCK, 8)] {
            assert!(native_row(&native(b"Scout", class, edition)).is_none());
        }
    }

    #[test]
    fn native_names_fit_the_join_without_truncating_the_preview() {
        let name = "1234567890123\u{e9}";
        assert_eq!(name.len(), 15);
        assert_eq!(native_row(&native(name.as_bytes(), 7, WARLOCK)).unwrap().0.name, name);
        for invalid in [b"".as_slice(), b"\xff", b"Hi\n", b"1234567890123456", "12345678901234\u{e9}".as_bytes(), &[b'A'; 96]] {
            assert!(native_row(&native(invalid, 7, WARLOCK)).is_none());
        }
        let mut bytes = native(b"Scout", 7, WARLOCK);
        bytes[0x12b + 95] = b'X';
        assert!(native_row(&bytes).is_none());
    }

    #[test]
    fn unsupported_versions_malformed_headers_and_classic_warlock_are_excluded() {
        let root = Scratch::new("invalid");
        let mut bad_size = classic(0);
        bad_size.pop();
        let mut short = classic(0);
        short.truncate(335);
        seal(&mut short);
        let mut cases = vec![classic(7), bad_size, short, vec![]];
        let mut bad_native_size = native(b"Scout", 7, WARLOCK);
        bad_native_size.pop();
        cases.push(bad_native_size);
        for version in [97u32, 99, 104, 106] {
            let mut bytes = native(b"Scout", 1, EXPANSION);
            bytes[4..8].copy_from_slice(&version.to_le_bytes());
            seal(&mut bytes);
            cases.push(bytes);
        }
        for (offset, bad) in [(0, 0), (0x1b, 0), (0x1b, 100), (403, 0), (701, 0), (781, 0)] {
            let mut bytes = native(b"Scout", 7, WARLOCK);
            bytes[offset] = bad;
            seal(&mut bytes);
            cases.push(bytes);
        }
        for (i, bytes) in cases.into_iter().enumerate() {
            fs::write(root.0.join(format!("{i}.d2s")), bytes).unwrap();
        }
        assert!(Roster::Classic.scan([root.0.clone()]).is_empty());
        assert!(NATIVE.scan([root.0.clone()]).is_empty());
    }

    #[test]
    fn native_upload_limit_is_exclusive_before_validation() {
        let root = Scratch::new("limit");
        let path = root.0.join("limit.d2s");
        let mut bytes = native(b"Scout", 1, EXPANSION);
        bytes.resize(1_048_575, 0);
        seal(&mut bytes);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(NATIVE.scan([root.0.clone()]).len(), 1);
        bytes.push(0);
        seal(&mut bytes);
        fs::write(&path, &bytes).unwrap();
        let reject = Roster::Native(|_, _, _, _| panic!("over-limit save reached validation"));
        assert!(reject.scan([root.0.clone()]).is_empty());
    }

    #[test]
    fn max_difficulty_follows_the_title() {
        let at = |expansion, progression| LocalCharacter { row: CharacterRow { expansion, ..Default::default() }, path: PathBuf::new(), progression, native_edition: None, native_birth: None, baal: [false; 3] }.max_difficulty();
        assert_eq!([at(true, 0), at(true, 4), at(true, 5), at(true, 9), at(true, 10), at(true, 15)], [0, 0, 1, 1, 2, 2]);
        assert_eq!([at(false, 3), at(false, 4), at(false, 7), at(false, 8)], [0, 1, 1, 2]);
    }

    #[test]
    fn native_row_level_ceiling_follows_data_profile() {
        use d2_tables::DataProfile;

        let make = |profile: DataProfile, level: u8| {
            let mut bytes = native(b"Scout", 7, WARLOCK);
            bytes[4..8].copy_from_slice(&crate::ruleset::save_version_for(profile).to_le_bytes());
            bytes[0x1b] = level;
            seal(&mut bytes);
            bytes
        };

        for level in [1, 99, 120, 127] {
            let row = native_row_for(&make(DataProfile::D2r34Extended, level), DataProfile::D2r34Extended)
                .expect("extended level accepted")
                .0;
            assert_eq!(row.level, level);
        }
        for level in [0, 128] {
            assert!(native_row_for(&make(DataProfile::D2r34Extended, level), DataProfile::D2r34Extended).is_none());
        }

        assert_eq!(
            native_row_for(&make(DataProfile::D2r34Vanilla, 99), DataProfile::D2r34Vanilla).unwrap().0.level,
            99
        );
        for level in [0, 100] {
            assert!(native_row_for(&make(DataProfile::D2r34Vanilla, level), DataProfile::D2r34Vanilla).is_none());
        }
    }
}
