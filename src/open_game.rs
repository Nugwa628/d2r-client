//! tcpip-ui: the client side of an open (TCP/IP) game's character save.
//!
//! After joining (`Session::connect_open`), the client uploads C2S 0x6C save parts.
//! The server returns S2C 0xB3 parts every 8192 frames, after death, at quest saves, when another
//! player leaves, on the player's own departure (before 0xB0) and at game end. [`SaveSink`] uses
//! [`ReturnAssembler`] to join parts and [`replace_save`] to replace the character's local file
//! only after a complete save arrives. See `d2_gs::open_game`.
//!
//! [`observe`] forwards admission, save and exit frames to the active open game.
//! After a leave or 0xB0, [`drain_after_leave`] reads until a rejected upload, 0x06,
//! the end of the connection or a deadline so the last save can finish.
//! On host shutdown a legacy save can follow 0xB0. A shared final pair can precede
//! 0xB0 for both host and guests. In either order wait for 0x06.
//! Keep draining after 0xB0. Remaining players receive 0x5C on every departure.
//! A hardcore character that died comes back with save status 0x0C (hardcore, dead); the save is written like any
//! other and the roster then lists the character as dead (`offline_roster`), the classic way.

use std::io::{self, Write as _};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use d2_gs::d2gs_messages::{ServerMessage, s2c};
use d2_gs::open_game::{D2R_UPLOAD_LIMIT, ReturnAssembler};
use d2_gs::system_error::code::BAD_FILE;
use d2_save::SaveFormat;
use d2_tables::TxtSaveTables;

pub(crate) mod create_new;
mod confirmed_gear;
#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/open_game/_hook_open_game.rs"));
#[cfg(d2r_world_host)]
pub(crate) use confirmed_gear::snapshot_worn;
#[cfg(d2r_world_host)]
mod stash_slot;
#[cfg(d2r_world_host)]
mod stash_pair;
#[cfg(d2r_world_host)]
mod shared_save;
mod worn_receipt;
use worn_receipt::WornReceipt;
#[cfg(test)]
mod native_fixture_tests;

// The first player assignment follows successful native character admission.
const CREATE_PLAYER: u8 = 0x59;
const SYSTEM_ERROR: u8 = 0xB4;
/// The return opcode.
pub const SAVE_PART: u8 = 0xB3;
/// The server's game end (the save may still follow).
pub const GAME_END: u8 = 0xB0;
/// The server's game exit: the last frame of an open game's connection.
pub const GAME_EXIT: u8 = 0x06;
/// How long the network thread waits for the save after its leave.
pub const LEAVE_DRAIN: Duration = Duration::from_secs(10);

/// A v105 character can change level, progression, death status and all of its opaque
/// payload during play. The creation time distinguishes different runs of the same name.
#[derive(Debug, PartialEq, Eq)]
struct Identity {
    name: String,
    class: u8,
    created: u32,
    edition: u8,
    mode: u8,
}

// Set only in a dedicated test process with empty stat and item lists.
#[cfg(all(test, windows, feature = "world"))]
pub(crate) static SYNTHETIC_TABLES: std::sync::OnceLock<TxtSaveTables> = std::sync::OnceLock::new();

/// Read installed widths once, before the upload. A return must be readable by
/// the same native codec even if its length and checksum are internally consistent.
fn native_tables() -> Result<&'static TxtSaveTables, String> {
    use d2_tables::table::Table;
    use d2r_assets::gamefiles;
    use d2r_assets::item_catalog::{ARMOR, ITEMSTATCOST, ITEMTYPES, MISC, WEAPONS};

    #[cfg(all(test, windows, feature = "world"))]
    if let Some(tables) = SYNTHETIC_TABLES.get() {
        return Ok(tables);
    }

    static TABLES: std::sync::OnceLock<TxtSaveTables> = std::sync::OnceLock::new();
    if let Some(tables) = TABLES.get() {
        return Ok(tables);
    }
    let files = match gamefiles::active() {
        Some(files) => files,
        None => gamefiles::init_from_env().map_err(|e| e.to_string())?.ok_or("no active D2R game files")?,
    };
    let read = |path: &str| {
        let bytes = files.read(path).map_err(|e| format!("{path}: {e}"))?;
        Ok::<_, String>(Table::parse(path, bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)))
    };
    let bases = [read(WEAPONS)?, read(ARMOR)?, read(MISC)?];
    let data = crate::native_profile::data_profile();
    let tables = TxtSaveTables::from_d2r_with_profile(&read(ITEMSTATCOST)?, &read(ITEMTYPES)?, bases.each_ref(), data)?;
    Ok(TABLES.get_or_init(|| tables))
}

#[derive(Debug, Default)]
struct OverlayExcelLayer {
    root: PathBuf,
    has_base_bank: bool,
    base_tables: std::collections::BTreeMap<String, PathBuf>,
    top_tables: std::collections::BTreeMap<String, PathBuf>,
}

/// Mirror `d2-server`'s `AssetOverlays::resolve_native_base` rule for edition 1 & 2 save tables:
/// walk overlay layers from highest to lowest priority; a dual-bank layer (`has_base_bank`) only
/// resolves `data/global/excel/base/<name>.txt`, while a single-bank layer falls back to
/// `data/global/excel/<name>.txt` at its own priority rank.
///
/// Returns the exact winning `(virtual_path, layer_root, file_path)` so callers read the winning
/// layer directly instead of re-entering the flattened overlay map, or `None` when no overlay layer
/// matches (falling through to `GameFiles::read("data/global/excel/base/<name>.txt")`).
fn resolve_native_base_table_override<'a>(
    layers: &'a [OverlayExcelLayer],
    table_name: &str,
) -> Option<(String, &'a Path, &'a Path)> {
    let key = table_name.to_ascii_lowercase();
    for layer in layers.iter().rev() {
        if let Some(path) = layer.base_tables.get(&key) {
            return Some((
                format!("data/global/excel/base/{table_name}.txt"),
                layer.root.as_path(),
                path.as_path(),
            ));
        }
        if !layer.has_base_bank
            && let Some(path) = layer.top_tables.get(&key)
        {
            return Some((
                format!("data/global/excel/{table_name}.txt"),
                layer.root.as_path(),
                path.as_path(),
            ));
        }
    }
    None
}

fn scan_overlay_excel_layer(root: &Path, virtual_prefix: &str) -> OverlayExcelLayer {
    fn walk(
        bound: &Path,
        dir: &Path,
        prefix: &str,
        ancestors: &mut Vec<PathBuf>,
        layer: &mut OverlayExcelLayer,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        ancestors.push(dir.to_path_buf());
        for entry in entries.flatten() {
            let Ok(path) = entry.path().canonicalize() else { continue };
            if !path.starts_with(bound) || ancestors.iter().any(|a| a == &path) {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else { continue };
            let candidate = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            let Ok(key) = d2_mod::normalize_virtual_asset_path(&candidate) else { continue };
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if meta.is_dir() {
                const EXCEL: &str = "data/global/excel";
                let leads_to_excel = key == EXCEL
                    || EXCEL.strip_prefix(key.as_str()).is_some_and(|rest| rest.starts_with('/'))
                    || key == "data/global/excel/base"
                    || key.starts_with("data/global/excel/base/");
                if leads_to_excel {
                    walk(bound, &path, &key, ancestors, layer);
                }
            } else if meta.is_file() {
                if let Some(rest) = key.strip_prefix("data/global/excel/base/") {
                    layer.has_base_bank = true;
                    if !rest.contains('/')
                        && let Some(stem) = rest.strip_suffix(".txt")
                    {
                        layer.base_tables.insert(stem.to_owned(), path);
                    }
                } else if let Some(rest) = key.strip_prefix("data/global/excel/")
                    && !rest.contains('/')
                    && let Some(stem) = rest.strip_suffix(".txt")
                {
                    layer.top_tables.insert(stem.to_owned(), path);
                }
            }
        }
        ancestors.pop();
    }

    let mut layer = OverlayExcelLayer::default();
    let Ok(bound) = root.canonicalize() else { return layer };
    layer.root = bound.clone();
    let prefix = d2_mod::normalize_virtual_asset_path(virtual_prefix).unwrap_or_default();
    walk(&bound, &bound, &prefix, &mut Vec::new(), &mut layer);
    layer
}

fn active_overlay_excel_layers() -> Vec<OverlayExcelLayer> {
    d2r_client_core::mods::with_manager(|manager| {
        let dirs: std::collections::HashMap<_, _> = manager
            .statuses()
            .into_iter()
            .filter_map(|status| match status.source {
                d2_mod::ModSource::Directory(dir) => Some((status.id, dir)),
                _ => None,
            })
            .collect();
        let mut mods = Vec::new();
        for id in manager.enabled_mods() {
            let Some(dir) = dirs.get(id) else { continue };
            let Ok(manifest) = d2_mod::ModManifest::load_from_file(&dir.join("mod.toml")) else { continue };
            if manifest.id != id.as_str() {
                continue;
            }
            mods.push((dir.as_path(), manifest));
        }
        let Ok(roots) = d2_mod::resolve_asset_overlays(mods.iter().map(|(dir, m)| (*dir, m))) else {
            return Vec::new();
        };
        roots
            .iter()
            .filter_map(|root| {
                let base = mods[root.mod_order].0.canonicalize().ok()?;
                let dir = root.dir.canonicalize().ok()?;
                if !dir.starts_with(&base) {
                    return None;
                }
                Some(scan_overlay_excel_layer(&dir, &root.virtual_prefix))
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Read installed `data/global/excel/base/` widths once for Classic (edition 1) and
/// Expansion (edition 2) native v105 saves.
fn native_base_tables() -> Result<&'static TxtSaveTables, String> {
    use d2_tables::table::Table;
    use d2r_assets::gamefiles;

    #[cfg(all(test, windows, feature = "world"))]
    if let Some(tables) = SYNTHETIC_TABLES.get() {
        return Ok(tables);
    }

    static BASE_TABLES: std::sync::OnceLock<TxtSaveTables> = std::sync::OnceLock::new();
    if let Some(tables) = BASE_TABLES.get() {
        return Ok(tables);
    }
    let files = match gamefiles::active() {
        Some(files) => files,
        None => gamefiles::init_from_env().map_err(|e| e.to_string())?.ok_or("no active D2R game files")?,
    };
    let overlay_layers = if files.has_overlays() {
        active_overlay_excel_layers()
    } else {
        Vec::new()
    };
    let read = |name: &str| {
        if let Some((virtual_path, root, file_path)) =
            resolve_native_base_table_override(&overlay_layers, name)
        {
            let checked = file_path
                .canonicalize()
                .map_err(|e| format!("{virtual_path}: {e}"))?;
            if !checked.starts_with(root) {
                return Err(format!("{virtual_path}: overlay file escapes layer root"));
            }
            let raw = std::fs::read(&checked).map_err(|e| format!("{virtual_path}: {e}"))?;
            let (bytes, _) = d2r_assets::mod_hooks::apply_global_asset_hooks(&virtual_path, raw);
            return Ok::<_, String>(Table::parse(
                &virtual_path,
                bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
            ));
        }
        let path = format!("data/global/excel/base/{name}.txt");
        let bytes = files.read(&path).map_err(|e| format!("{path}: {e}"))?;
        Ok::<_, String>(Table::parse(&path, bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)))
    };
    let bases = [read("weapons")?, read("armor")?, read("misc")?];
    let data = crate::native_profile::data_profile();
    let tables = TxtSaveTables::from_d2r_base_with_profile(&read("itemstatcost")?, &read("itemtypes")?, bases.each_ref(), data)?;
    Ok(BASE_TABLES.get_or_init(|| tables))
}

/// Select the installed native D2R save table bank for a v105 edition:
/// `excel/base/` for editions 1 (Classic) and 2 (Expansion), `excel/` for edition 3 (Reign of the Warlock).
pub(crate) fn native_tables_for_edition(edition: u8) -> Result<&'static TxtSaveTables, String> {
    use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
    match edition {
        CLASSIC | EXPANSION => native_base_tables(),
        WARLOCK => native_tables(),
        _ => Err(format!("Unsupported 3.4 save edition {edition}.")),
    }
}

fn peek_native_edition(bytes: &[u8]) -> Result<u8, String> {
    use d2_save::layout::d2r_head::{D2rHead, HeaderLadder, Params, Reader};
    let head = D2rHead::read(&mut Reader::new(bytes), &Params::default())
        .map_err(|e| format!("Invalid 3.4 save header: {e}"))?;
    let expected = crate::ruleset::native_save_version();
    if head.header.version != expected {
        return Err(format!("3.4 requires save version {expected}. This save is version {}.", head.header.version));
    }
    match head.header.ladder {
        HeaderLadder::LadderV104(ladder) => Ok(ladder.game_version),
        _ => Err("Invalid 3.4 save header: missing v105 ladder block.".into()),
    }
}

#[derive(Debug)]
struct NativeImage {
    identity: Identity,
    dead_hardcore: bool,
}

fn native_image(bytes: &[u8], tables: &TxtSaveTables) -> Result<NativeImage, String> {
    if bytes.len() >= D2R_UPLOAD_LIMIT as usize {
        return Err(format!("An open game takes saves below {D2R_UPLOAD_LIMIT} bytes."));
    }
    let format = SaveFormat::detect_for_profile(bytes, tables.profile()).map_err(|e| e.to_string())?;
    let expected = crate::ruleset::save_version_for(tables.profile());
    if format != SaveFormat::D2r(expected) {
        return Err(format!("3.4 requires save version {expected}. This save is version {}.", format.version()));
    }
    // Never re-encode. A complete 0xB3 sequence can still contain a truncated
    // item list, corpse, hireling or bound demon followed by a fresh checksum.
    let save = d2_save::d2r::D2rSave::parse_native(bytes, tables).map_err(|e| format!("Invalid 3.4 save: {e}"))?;
    let edition = save.game_version();
    let h = save.head.header;
    if !(1..=tables.profile().max_character_level()).contains(&h.level) {
        return Err("Invalid 3.4 character level.".into());
    }
    // The v105 preview has 96 bytes. The logon field has 15 plus a terminator.
    // Check the entire field before comparing it to the roster, including bytes
    // beyond the roster's preview. A NUL may only introduce zero padding.
    let end = h.preview_name.iter().position(|&b| b == 0).unwrap_or(h.preview_name.len());
    let (raw, padding) = h.preview_name.split_at(end);
    if !(1..=15).contains(&raw.len()) || padding.iter().any(|&b| b != 0) {
        return Err("The 3.4 character name must be 1 to 15 UTF-8 bytes with no embedded NUL.".into());
    }
    let name = std::str::from_utf8(raw).map_err(|_| "The 3.4 character name is not valid UTF-8.")?;
    if name.chars().any(char::is_control) {
        return Err("The 3.4 character name contains a control character.".into());
    }
    Ok(NativeImage {
        identity: Identity {
            name: name.to_owned(),
            class: h.class,
            created: h.create_time,
            edition,
            mode: h.status & (0x04 | 0x40), // hardcore and ladder
        },
        dead_hardcore: h.status & 0x0c == 0x0c,
    })
}

fn classic_only(bytes: &[u8]) -> Result<(), String> {
    if matches!(SaveFormat::detect(bytes), Ok(SaveFormat::D2r(_))) {
        return Err("A 3.4 character cannot join a 1.14d game.".into());
    }
    Ok(())
}

/// Check the exact file read for the join against the selected roster entry.
pub fn validate_upload(bytes: &[u8], name: &str, class: u8, native_edition: Option<u8>) -> Result<(), String> {
    if !crate::ruleset::d2r() {
        return classic_only(bytes);
    }
    let edition = native_edition.ok_or("Missing 3.4 edition for the selected character.")?;
    validate_with_tables(bytes, name, class, edition, native_tables_for_edition(edition)?)
}

fn validate_with_tables(bytes: &[u8], name: &str, class: u8, edition: u8, tables: &TxtSaveTables) -> Result<(), String> {
    let identity = native_image(bytes, tables)?.identity;
    if identity.name.as_bytes() != name.as_bytes() || identity.class != class {
        return Err("The 3.4 save does not match the selected character's name and class.".into());
    }
    if identity.edition != edition {
        return Err("The 3.4 save does not match the selected character's edition.".into());
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Own only a file we created. An existing temporary file may belong to another
/// writer or be a link to a save and must never be truncated or removed.
struct Staged(Option<PathBuf>);

impl Staged {
    fn new(path: PathBuf, bytes: &[u8]) -> io::Result<Self> {
        let file = std::fs::File::create_new(&path)?;
        let staged = Self(Some(path));
        let mut file = file;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(staged)
    }

    fn install(&mut self, path: &Path) -> io::Result<()> {
        let source = self.0.as_ref().unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
            }
            let from: Vec<u16> = source.as_os_str().encode_wide().chain([0]).collect();
            let to: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // MOVEFILE_REPLACE_EXISTING (1) | MOVEFILE_WRITE_THROUGH (8).
            // SAFETY: both NUL-terminated buffers live for the duration of this call.
            if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 1 | 8) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        #[cfg(not(windows))]
        std::fs::rename(source, path)?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn save_parents(path: &Path) -> io::Result<Vec<&Path>> {
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("d2s"))
        || path.components().any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(invalid("invalid local save path"));
    }
    Ok(path.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty()).collect())
}

/// A directory checked by the roster can be replaced while the player is in game.
/// Check from the root down before creating any file. On Windows, hold
/// each directory against replacement through both renames and any rollback.
fn guard_save_path(path: &Path) -> io::Result<Vec<std::fs::File>> {
    // macOS `/var`, `/tmp` and `/etc` are root symlinks. Pin `/private/...` so
    // O_NOFOLLOW still rejects a symlink introduced below that prefix.
    #[cfg(target_os = "macos")]
    let rewritten = crate::unix_fs_compat::macos_system_prefix(path);
    #[cfg(target_os = "macos")]
    let path = rewritten.as_path();
    #[cfg(any(windows, unix))]
    let mut guards = Vec::new();
    #[cfg(not(any(windows, unix)))]
    let guards = Vec::new();
    for dir in save_parents(path)?.into_iter().rev() {
        #[cfg(windows)]
        let meta = {
            use std::os::windows::fs::OpenOptionsExt;
            const BACKUP_SEMANTICS: u32 = 0x0200_0000;
            const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1 | 2) // allow reads and writes, deny delete
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .open(dir)?;
            let meta = file.metadata()?;
            guards.push(file);
            meta
        };
        // Unix: an open directory handle (no symlink followed, read-only) gives the parents a stable identity
        // for the reservation keys; it cannot deny replacement the way a Windows share mode does.
        #[cfg(unix)]
        let meta = {
            use crate::unix_fs_compat::OpenOptionsExt as _;
            let plain = || invalid("the save directory is no longer a plain directory");
            if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && !linked(&meta)) {
                return Err(plain());
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
                .open(dir)
                .map_err(|e| match e.raw_os_error() {
                    Some(libc::ELOOP | libc::ENOTDIR) => plain(),
                    _ => e,
                })?;
            let meta = file.metadata()?;
            guards.push(file);
            meta
        };
        #[cfg(not(any(windows, unix)))]
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.is_dir() || linked(&meta) {
            return Err(invalid("the save directory is no longer a plain directory"));
        }
    }
    Ok(guards)
}

fn linked(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn existing(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() || linked(&meta) => {
            Err(invalid(format!("{} is not a regular file", path.display())))
        }
        Ok(meta) if meta.len() >= D2R_UPLOAD_LIMIT as u64 => {
            Err(invalid(format!("{} is too large to back up safely", path.display())))
        }
        Ok(_) => std::fs::read(path).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Classic write-back retains the old contract, including creating a new file.
pub fn write_back(path: &Path, bytes: &[u8]) -> io::Result<()> {
    classic_only(bytes).map_err(invalid)?;
    replace_save(path, bytes, None)
}

/// Stage and sync both files before publishing either. A native sink must still
/// own exactly the bytes it uploaded or last wrote, even after a same-name swap.
fn replace_save(path: &Path, bytes: &[u8], expected: Option<&NativeTarget>) -> io::Result<()> {
    if bytes.is_empty() {
        return Err(invalid("an empty save"));
    }
    // Use only the roster's .d2s entry and fixed suffixes. A valid UTF-8
    // character name can itself contain path separators.
    let _guards = guard_save_path(path)?;
    let mut next = Staged::new(sibling(path, "tmp"), bytes)?;
    let current = existing(path)?;
    if let Some(target) = expected {
        if current.as_deref() != Some(target.expected.as_slice()) {
            return Err(invalid("the local 3.4 save changed or disappeared during play"));
        }
    } else if let Some(old) = &current {
        classic_only(old).map_err(invalid)?;
    }
    let Some(current) = current else {
        return next.install(path);
    };
    let bak = sibling(path, "bak");
    let previous = existing(&bak)?;
    if let Some(old) = &previous {
        if let Some(target) = expected {
            if native_image(old, target.tables).map_err(invalid)?.identity != target.image.identity {
                return Err(invalid("the backup belongs to a different character"));
            }
        } else {
            classic_only(old).map_err(invalid)?;
        }
    }
    // A replay of the same checkpoint still satisfies the server's return,
    // but rotating the backup would erase the last distinct recovery point.
    if expected.is_some() && bytes == current.as_slice() && previous.is_some() {
        return Ok(());
    }
    let mut backup = Staged::new(sibling(&bak, "tmp"), &current)?;
    let mut rollback = previous
        .as_deref()
        .map(|old| Staged::new(sibling(&bak, "prev"), old))
        .transpose()?;
    if existing(&bak)? != previous {
        return Err(invalid("the backup changed during write-back"));
    }
    backup.install(&bak)?;
    let mut publish = || {
        if existing(path)?.as_deref() != Some(current.as_slice()) {
            return Err(invalid("the local save changed during write-back"));
        }
        next.install(path)
    };
    if let Err(e) = publish() {
        let restored = match &mut rollback {
            Some(old) => old.install(&bak),
            None => std::fs::remove_file(&bak),
        };
        if let Err(restore) = restored {
            if let Some(old) = &mut rollback {
                let _ = old.0.take(); // keep the previous backup for recovery
            }
            return Err(io::Error::other(format!(
                "save replacement failed ({e}) and backup restore failed ({restore})"
            )));
        }
        return Err(e);
    }
    Ok(())
}

/// The fixed stage and rollback names of [`replace_save`], which creates them exclusively and
/// never removes one it did not create. A crash or power loss between staging and publishing
/// leaves one behind, and every later write-back of that character then fails. Check before
/// the upload, so the player is not sent into a game whose progress cannot be saved.
/// Report the file and keep it: it can hold the newest image or the only rollback copy.
pub fn check_write_back_ready(path: &Path) -> Result<(), String> {
    let bak = sibling(path, "bak");
    for leftover in [sibling(path, "tmp"), sibling(&bak, "tmp"), sibling(&bak, "prev")] {
        // A dangling link also blocks the exclusive create.
        match std::fs::symlink_metadata(&leftover) {
            Ok(_) => {
                return Err(format!(
                    "An interrupted save left {} beside this character. Its saves cannot be written \
                     while that file exists. Move or delete it, then try again.",
                    leftover.display()
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot check {} before the game: {e}", leftover.display())),
        }
    }
    Ok(())
}

/// `path` with `.ext` appended to its file name (`Hero.d2s` -> `Hero.d2s.bak`).
pub fn sibling(path: &Path, ext: &str) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".");
    name.push(ext);
    path.with_file_name(name)
}

/// Delete a pinned local `.d2s` save file after verifying all parent directories and the file itself
/// are ordinary non-link entries.
pub(crate) fn delete_local_save(path: &Path) -> Result<(), String> {
    if !d2r_client_core::save_path::ordinary(path) {
        return Err("Refused to delete save: unsafe save path.".into());
    }
    let _guards = guard_save_path(path).map_err(|e| format!("Cannot verify save directory: {e}"))?;
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("Cannot access save file: {e}"))?;
    if !meta.is_file() || linked(&meta) {
        return Err("Refused to delete save: target is not a regular file.".into());
    }
    std::fs::remove_file(path).map_err(|e| format!("Failed to delete save file: {e}"))
}

/// Convert a v105 Classic (edition 1) save image in memory to Lord of Destruction (edition 2),
/// appending the empty expansion item tail, resealing size/checksum and verifying exact round-trip parse.
pub(crate) fn convert_edition1_bytes(bytes: &[u8], tables: &TxtSaveTables) -> Result<Vec<u8>, String> {
    use d2_save::d2r::{D2rSave, game_version};
    use d2_save::layout::d2r_head::HeaderLadder;

    let mut save = D2rSave::parse_native(bytes, tables).map_err(|e| format!("Cannot parse edition 1 save: {e}"))?;
    let expected = crate::ruleset::save_version_for(tables.profile());
    if save.version() != expected {
        return Err(format!("Expected save version {expected}, found {}.", save.version()));
    }
    if save.game_version() != game_version::CLASSIC {
        return Err(format!("Expected Classic save (edition 1), found edition {}.", save.game_version()));
    }
    if save.class() > 4 {
        return Err(format!("Unexpected class {} in edition 1 save.", save.class()));
    }
    if !save.items.trailing.is_empty() {
        return Err("Cannot safely convert save: unexpected trailing bytes after item sections.".into());
    }
    match &mut save.head.header.ladder {
        HeaderLadder::LadderV104(ladder) => ladder.game_version = game_version::EXPANSION,
        _ => return Err("Cannot safely convert save: missing v105 ladder header.".into()),
    }
    save.head.header.status |= 0x20;
    save.items.tail = Some(Default::default());
    let converted = save
        .encode_native(tables)
        .map_err(|e| format!("Edition 2 round-trip verification failed: {e}"))?;
    if converted.len() >= D2R_UPLOAD_LIMIT as usize {
        return Err("Converted save exceeds the 3.4 upload limit.".into());
    }
    Ok(converted)
}

/// Safely convert a pinned local v105 edition-1 `.d2s` file to edition 2 (Lord of Destruction):
/// verifies round-trip parse first, writes and verifies an `.edition1.bak` backup, then atomically replaces the save.
pub(crate) fn convert_edition1_file(path: &Path, expected_name: &str, expected_class: u8) -> Result<PathBuf, String> {
    use d2_save::d2r::game_version;

    if !d2r_client_core::save_path::ordinary(path) {
        return Err("Refused to convert save: unsafe save path.".into());
    }
    check_write_back_ready(path)?;
    let _guards = guard_save_path(path).map_err(|e| format!("Cannot verify save directory: {e}"))?;
    let bytes = existing(path)
        .map_err(|e| format!("Cannot read save file: {e}"))?
        .ok_or_else(|| format!("{expected_name}'s save file no longer exists."))?;
    let base_tables = native_tables_for_edition(game_version::CLASSIC)?;
    validate_with_tables(&bytes, expected_name, expected_class, game_version::CLASSIC, base_tables)?;
    let converted = convert_edition1_bytes(&bytes, base_tables)?;
    validate_with_tables(&converted, expected_name, expected_class, game_version::EXPANSION, base_tables)?;

    let backup_path = {
        let primary = sibling(path, "edition1.bak");
        if std::fs::symlink_metadata(&primary).is_err() {
            primary
        } else {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            sibling(path, &format!("edition1.{stamp}.bak"))
        }
    };
    {
        let mut bak_file = std::fs::File::create_new(&backup_path)
            .map_err(|e| format!("Failed to create backup {}: {e}", backup_path.display()))?;
        bak_file
            .write_all(&bytes)
            .and_then(|()| bak_file.sync_all())
            .map_err(|e| {
                let _ = std::fs::remove_file(&backup_path);
                format!("Failed to write backup {}: {e}", backup_path.display())
            })?;
    }
    let bak_check = std::fs::read(&backup_path)
        .map_err(|e| format!("Failed to verify backup {}: {e}", backup_path.display()))?;
    if bak_check != bytes {
        return Err(format!("Backup verification failed for {}. Original save left untouched.", backup_path.display()));
    }

    let mut staged = Staged::new(sibling(path, "tmp"), &converted)
        .map_err(|e| format!("Failed to stage converted save: {e}"))?;
    staged
        .install(path)
        .map_err(|e| format!("Failed to install converted save (backup kept at {}): {e}", backup_path.display()))?;
    Ok(backup_path)
}

/// Replaces a save with its edited version. The file must still hold `original`, which stays beside it as
/// `<name>.d2s.edited.<time>.bak`.
pub(crate) fn write_edited(path: &Path, original: &[u8], edited: &[u8], name: &str, class: u8, edition: Option<u8>) -> Result<PathBuf, String> {
    validate_upload(edited, name, class, edition)?;
    install_edited(path, original, edited, name, || {})
}

/// [`write_edited`] for a checked save. `before_install` runs when everything is ready.
fn install_edited(path: &Path, original: &[u8], edited: &[u8], name: &str, before_install: impl FnOnce()) -> Result<PathBuf, String> {
    if !d2r_client_core::save_path::ordinary(path) {
        return Err("Refused to edit the save: unsafe save path.".into());
    }
    check_write_back_ready(path)?;
    let _guards = guard_save_path(path).map_err(|e| format!("Cannot verify save directory: {e}"))?;
    let unchanged = || match existing(path) {
        Ok(Some(now)) if now == original => Ok(()),
        Ok(_) => Err(format!("{name}'s save file changed. Nothing was edited.")),
        Err(e) => Err(format!("Cannot read save file: {e}")),
    };
    unchanged()?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let backup = sibling(path, &format!("edited.{stamp}.bak"));
    let copied = std::fs::File::create_new(&backup).and_then(|mut f| f.write_all(original).and_then(|()| f.sync_all()));
    copied.map_err(|e| format!("Failed to write backup {}: {e}", backup.display()))?;
    if std::fs::read(&backup).ok().as_deref() != Some(original) {
        return Err(format!("Backup verification failed for {}. Nothing was edited.", backup.display()));
    }
    let mut staged = Staged::new(sibling(path, "tmp"), edited).map_err(|e| format!("Failed to stage the edited save: {e}"))?;
    before_install();
    // Writing the copies took a while. Another program may have saved the character meanwhile.
    unchanged()?;
    staged.install(path).map_err(|e| format!("Failed to install the edited save (backup at {}): {e}", backup.display()))?;
    Ok(backup)
}

/// Convert a v105 Lord of Destruction (edition 2) save image in memory to Reign of the Warlock (edition 3),
/// appending the empty demon section, resealing size/checksum and verifying exact round-trip parse.
#[cfg(test)]
pub(crate) fn convert_edition2_bytes(bytes: &[u8], tables: &TxtSaveTables) -> Result<Vec<u8>, String> {
    convert_edition2_bytes_with(bytes, tables, tables)
}

fn convert_edition2_bytes_with(
    bytes: &[u8],
    base_tables: &TxtSaveTables,
    rotw_tables: &TxtSaveTables,
) -> Result<Vec<u8>, String> {
    use d2_save::d2r::{D2rSave, game_version};
    use d2_save::layout::{d2r_head::HeaderLadder, d2r_item_lists::DemonSection};

    let mut save = D2rSave::parse_native(bytes, base_tables).map_err(|e| format!("Cannot parse edition 2 save: {e}"))?;
    let expected = crate::ruleset::save_version_for(base_tables.profile());
    if save.version() != expected {
        return Err(format!("Expected save version {expected}, found {}.", save.version()));
    }
    if rotw_tables.profile() != base_tables.profile() {
        return Err("Edition 2 and edition 3 tables must share the same data profile.".into());
    }
    if save.game_version() != game_version::EXPANSION {
        return Err(format!("Expected Lord of Destruction save (edition 2), found edition {}.", save.game_version()));
    }
    if save.class() > 6 {
        return Err(format!("Unexpected class {} in edition 2 save.", save.class()));
    }
    if !save.items.trailing.is_empty() {
        return Err("Cannot safely convert save: unexpected trailing bytes after item sections.".into());
    }
    match &mut save.head.header.ladder {
        HeaderLadder::LadderV104(ladder) => ladder.game_version = game_version::WARLOCK,
        _ => return Err("Cannot safely convert save: missing v105 ladder header.".into()),
    }
    save.items.tail.get_or_insert_default().demon = Some(DemonSection {
        section_version: 1,
        ..Default::default()
    });
    let converted = save
        .encode_native(rotw_tables)
        .map_err(|e| format!("Edition 3 round-trip verification failed: {e}"))?;
    if converted.len() >= D2R_UPLOAD_LIMIT as usize {
        return Err("Converted save exceeds the 3.4 upload limit.".into());
    }
    Ok(converted)
}

/// Safely convert a pinned local v105 edition-2 `.d2s` file to edition 3 (Reign of the Warlock):
/// verifies round-trip parse first, writes and verifies a `.edition2.bak` backup, then atomically replaces the save.
pub(crate) fn convert_edition2_file(path: &Path, expected_name: &str, expected_class: u8) -> Result<PathBuf, String> {
    use d2_save::d2r::game_version;

    if !crate::ruleset::edition_available(game_version::WARLOCK) {
        return Err(crate::ruleset::ROTW_UNAVAILABLE.into());
    }
    if !d2r_client_core::save_path::ordinary(path) {
        return Err("Refused to convert save: unsafe save path.".into());
    }
    check_write_back_ready(path)?;
    let _guards = guard_save_path(path).map_err(|e| format!("Cannot verify save directory: {e}"))?;
    let bytes = existing(path)
        .map_err(|e| format!("Cannot read save file: {e}"))?
        .ok_or_else(|| format!("{expected_name}'s save file no longer exists."))?;
    let base_tables = native_tables_for_edition(game_version::EXPANSION)?;
    let rotw_tables = native_tables_for_edition(game_version::WARLOCK)?;
    validate_with_tables(&bytes, expected_name, expected_class, game_version::EXPANSION, base_tables)?;
    let converted = convert_edition2_bytes_with(&bytes, base_tables, rotw_tables)?;
    validate_with_tables(&converted, expected_name, expected_class, game_version::WARLOCK, rotw_tables)?;

    // Always write and verify a fresh .edition2.bak backup before replacing the .d2s file.
    let backup_path = {
        let primary = sibling(path, "edition2.bak");
        if std::fs::symlink_metadata(&primary).is_err() {
            primary
        } else {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            sibling(path, &format!("edition2.{stamp}.bak"))
        }
    };
    {
        let mut bak_file = std::fs::File::create_new(&backup_path)
            .map_err(|e| format!("Failed to create backup {}: {e}", backup_path.display()))?;
        bak_file
            .write_all(&bytes)
            .and_then(|()| bak_file.sync_all())
            .map_err(|e| {
                let _ = std::fs::remove_file(&backup_path);
                format!("Failed to write backup {}: {e}", backup_path.display())
            })?;
    }
    let bak_check = std::fs::read(&backup_path)
        .map_err(|e| format!("Failed to verify backup {}: {e}", backup_path.display()))?;
    if bak_check != bytes {
        return Err(format!("Backup verification failed for {}. Original save left untouched.", backup_path.display()));
    }

    let mut staged = Staged::new(sibling(path, "tmp"), &converted)
        .map_err(|e| format!("Failed to stage converted save: {e}"))?;
    staged
        .install(path)
        .map_err(|e| format!("Failed to install converted save (backup kept at {}): {e}", backup_path.display()))?;
    Ok(backup_path)
}

/// Exclusively write a newly created 1.14d v96 save file into `dir` without overwriting any existing save.
pub(crate) fn write_new_classic_save(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    classic_only(bytes)?;
    if !dir.is_absolute() || !d2r_client_core::save_path::ordinary(dir) {
        return Err("Choose an absolute local 1.14d-saves directory.".into());
    }
    if !dir.exists() {
        std::fs::create_dir(dir).map_err(|e| format!("Cannot create save directory {}: {e}", dir.display()))?;
    }
    let filename = format!("{name}.d2s");
    let target = dir.join(&filename);
    if !d2r_client_core::save_path::ordinary(&target) {
        return Err("Unsafe save filename.".into());
    }
    let _guards = guard_save_path(&target).map_err(|e| format!("Cannot verify save directory: {e}"))?;
    let folded = filename.to_lowercase();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("Cannot read save directory: {e}"))? {
        let entry = entry.map_err(|e| format!("Cannot inspect save directory: {e}"))?;
        if entry.file_name().to_string_lossy().to_lowercase() == folded {
            return Err(format!("A save file for {name} already exists in {}.", dir.display()));
        }
    }
    let mut file = std::fs::File::create_new(&target)
        .map_err(|e| format!("Cannot create save {}: {e}", target.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = std::fs::remove_file(&target);
            format!("Cannot write save {}: {e}", target.display())
        })?;
    let verify = std::fs::read(&target).map_err(|e| format!("Cannot verify save {}: {e}", target.display()))?;
    if verify != bytes {
        let _ = std::fs::remove_file(&target);
        return Err("New save verification failed.".into());
    }
    Ok(target)
}

/// Only a full-sized, plausible native checkpoint prefix may be superseded.
/// Remember the phase of the first part even if Leave arrives between parts.
#[derive(Debug, Default, Clone, Copy)]
enum NativeStart {
    #[default]
    Other,
    Checkpoint(usize),
    /// Drop count at the last delivered message *before* this first part.
    Drain(usize),
}

/// The save with which a game surely ended. It is stricter than the write-back, which also keeps a classic checkpoint
/// that only ended after the leave, and a classic game whose exit never came.
#[derive(Debug)]
struct FinalImage {
    /// The advertised size, the same in every part.
    size: u32,
    /// The drop count before the first part. A block skipped since may have held a part or a newer save.
    drops: usize,
    /// The whole save, once it is written.
    written: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
struct SinkState {
    target: Target,
    #[cfg(d2r_world_host)]
    shared: Option<shared_save::SharedState>,
    assembler: ReturnAssembler,
    native_start: NativeStart,
    game_end_seen: bool,
    /// A superseded or straddling checkpoint needs an independently confirmed final save.
    require_drain_image: bool,
    /// Cumulative Session count at the last complete message, across play and drain.
    delivered_drops: usize,
    /// A skipped compressed block may have contained a newer return.
    dropped_since_save: bool,
    receipt: Option<WornReceipt>,
    /// Readiness (0x02) can precede the server's decision on the uploaded save.
    awaiting_native_admission: bool,
    /// complete saves written
    written: u32,
    /// The newest save that started after the leave, until something speaks against it.
    final_image: Option<FinalImage>,
    /// Native character-only saves must start and finish in the drain. A shared
    /// final committed before the drain counts only after host termination and exit.
    after_leave: u32,
    left: bool,
    /// 0x06 seen, the connection ended or the drain gave up
    ended: bool,
    errors: Vec<String>,
    /// the join failed: the server's 0xB4 code when it refused, and the error
    join_failed: Option<(Option<u32>, String)>,
    /// Who owns the game this sink belongs to: set by the local worker that started it, never by the wire.
    session_policy: d2_mod::SessionPolicy,
}

#[derive(Debug)]
struct NativeTarget {
    tables: &'static TxtSaveTables,
    image: NativeImage,
    expected: Vec<u8>,
}

#[derive(Debug, Default)]
enum Target {
    #[default]
    Classic,
    Native(NativeTarget),
    Refused(String),
}

impl NativeTarget {
    /// A native checkpoint can be replaced between flushes. Check only the v105
    /// identity fields already present. The checksum may change with the snapshot.
    /// A completed image still goes through native_image and the file ownership checks.
    fn checkpoint_part(&self, offset: usize, part: &s2c::SavePart) -> bool {
        use d2_gs::open_game::PART_MAX;
        let data = &part.data;
        // The server sends full parts until the last one.
        if data.len() != PART_MAX {
            return false;
        }
        let id = &self.image.identity;
        match offset {
            0 => {
                // v105 header through the edition. The fixed head through NPC introductions occupies 833 bytes.
                part.save_size > 833
                    && data[..8] == self.expected[..8]
                    && data[8..12] == part.save_size.to_le_bytes()
                    && data[0x14] & 0x44 == id.mode
                    && (!self.image.dead_hardcore || data[0x14] & 0x0c == 0x0c)
                    && data[0x18] == id.class
                    && (1..=self.tables.profile().max_character_level()).contains(&data[0x1b])
                    && data[0x1c..0x20] == id.created.to_le_bytes()
                    && data[0xf8] == id.edition
            }
            PART_MAX => {
                // The complete padded v105 preview name lies in the second part.
                data[0x12b - PART_MAX..0x18b - PART_MAX] == self.expected[0x12b..0x18b]
            }
            _ => true,
        }
    }
}

impl Target {
    fn native(bytes: &[u8], tables: &'static TxtSaveTables) -> Self {
        match native_image(bytes, tables) {
            Ok(image) => Self::Native(NativeTarget { tables, image, expected: bytes.to_vec() }),
            Err(e) => Self::Refused(e),
        }
    }

    fn write(&mut self, path: &Path, save: &[u8]) -> io::Result<()> {
        match self {
            Self::Classic => write_back(path, save),
            Self::Refused(reason) => Err(invalid(reason.clone())),
            Self::Native(target) => {
                let returned = native_image(save, target.tables).map_err(invalid)?;
                if returned.identity != target.image.identity {
                    return Err(invalid("the returned 3.4 save belongs to a different character"));
                }
                // A later leave or checkpoint must not undo a confirmed hardcore death.
                // Keep this fact even if the first write failed and needs a retry.
                if target.image.dead_hardcore && !returned.dead_hardcore {
                    return Err(invalid("a 3.4 save attempted to reverse a hardcore death"));
                }
                target.image.dead_hardcore = returned.dead_hardcore;
                replace_save(path, save, Some(target))?;
                target.expected = save.to_vec();
                Ok(())
            }
        }
    }
}

impl SinkState {
    fn reset_parts(&mut self) {
        self.native_start = NativeStart::Other;
        self.assembler = match self.target {
            Target::Classic => ReturnAssembler::new(),
            _ => ReturnAssembler::new_d2r(),
        };
    }

    /// Follows the save that may be the last one. Parts of a save from before the leave never belong to it.
    fn follow_final(&mut self, part: &s2c::SavePart, prior_drops: usize) {
        if part.first_part == 1 {
            self.final_image = self.left.then(|| FinalImage { size: part.save_size, drops: prior_drops, written: None });
        } else if part.first_part != 0 || self.final_image.as_ref().is_some_and(|f| f.written.is_some() || f.size != part.save_size) {
            self.final_image = None;
        }
    }

    fn push(&mut self, part: &s2c::SavePart, prior_drops: usize) -> Result<Option<Vec<u8>>, String> {
        // Classic write-back permits restarts and varying totals. A preview
        // needs a single uninterrupted image with a consistent advertised size.
        if let Some(receipt) = &mut self.receipt
            && !receipt.accepts(part, self.assembler.in_progress(), self.left)
        {
            self.receipt = None;
        }
        let first = part.first_part == 1;
        if matches!(self.target, Target::Native(_)) && first && self.assembler.in_progress() {
            // A survivor can get two checkpoints on another player's departure.
            // A fresh final image can also replace a checkpoint already in flight.
            if matches!(self.native_start, NativeStart::Checkpoint(_)) {
                self.require_drain_image = true;
            } else {
                self.errors.push("a new 3.4 save interrupted an incomplete return".into());
            }
        }
        let image = self.assembler.push(part).map_err(|e| e.to_string())?;
        if let Target::Native(target) = &self.target {
            if first {
                self.native_start = if self.left {
                    NativeStart::Drain(prior_drops)
                } else if !self.game_end_seen && self.errors.is_empty() {
                    NativeStart::Checkpoint(0)
                } else {
                    NativeStart::Other
                };
            }
            if image.is_none()
                && let NativeStart::Checkpoint(offset) = self.native_start
            {
                self.native_start = if target.checkpoint_part(offset, part) {
                    NativeStart::Checkpoint(offset + part.data.len())
                } else {
                    NativeStart::Other
                };
            }
        }
        Ok(image)
    }
}

/// The returned saves of one open game: joined from their parts and written over the character's file.
#[derive(Debug)]
pub struct SaveSink {
    pub path: PathBuf,
    state: Mutex<SinkState>,
    changed: Condvar,
}

/// What the sink saw, for the worker and the log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SinkReport {
    pub written: u32,
    pub after_leave: u32,
    pub ended: bool,
    pub errors: Vec<String>,
    /// the join failed: the server's 0xB4 code when it refused, and the error
    pub join_failed: Option<(Option<u32>, String)>,
}

impl SaveSink {
    pub fn new(path: PathBuf) -> Arc<Self> {
        let target = if crate::ruleset::d2r() {
            Target::Refused("missing 3.4 upload for this save".into())
        } else {
            Target::Classic
        };
        Self::with_target(path, target)
    }

    /// Bind the sink to the original bytes passed to the join, never to a filename alone.
    pub fn for_upload(path: PathBuf, bytes: &[u8]) -> Arc<Self> {
        if !crate::ruleset::d2r() {
            return match classic_only(bytes) {
                Ok(()) => {
                    let sink = Self::new(path);
                    sink.lock().receipt = WornReceipt::new(bytes);
                    sink
                }
                Err(e) => Self::with_target(path, Target::Refused(e)),
            };
        }
        let target = match peek_native_edition(bytes).and_then(native_tables_for_edition) {
            Ok(tables) => Target::native(bytes, tables),
            Err(e) => Target::Refused(e),
        };
        Self::with_target(path, target)
    }

    fn with_target(path: PathBuf, target: Target) -> Arc<Self> {
        let awaiting_native_admission = matches!(target, Target::Native(_));
        let mut state = SinkState { target, awaiting_native_admission, ..Default::default() };
        state.reset_parts();
        Arc::new(Self { path, state: Mutex::new(state), changed: Condvar::new() })
    }

    /// Marks the game as hosted by this client (private play or a LAN host); a joined game stays server-managed.
    pub fn set_session_policy(&self, policy: d2_mod::SessionPolicy) {
        self.lock().session_policy = policy;
    }

    /// Who owns the game of this sink; [`d2_mod::SessionPolicy::ServerManaged`] unless the local worker hosted it.
    pub fn session_policy(&self) -> d2_mod::SessionPolicy {
        self.lock().session_policy
    }

    /// Native v105 edition pinned by this sink (`1` Classic, `2` Expansion, `3` Reign of the Warlock).
    pub(crate) fn native_edition(&self) -> Option<u8> {
        match &self.lock().target {
            Target::Native(target) => Some(target.image.identity.edition),
            _ => None,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SinkState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The play loop and the leave drain can both receive the server's admission decision.
    pub fn frame(&self, frame: &[u8]) {
        self.frame_with_drops(frame, None);
    }

    fn frame_with_drops(&self, frame: &[u8], drops: Option<usize>) {
        let Some(&opcode) = frame.first() else { return };
        let mut s = self.lock();
        if s.ended {
            return;
        }
        // Session can join a buffered prefix to bytes following a skipped block.
        // Only a delivered message establishes a new boundary, never a timeout or Leave.
        let prior_drops = s.delivered_drops;
        if let Some(current) = drops {
            s.delivered_drops = current;
            s.dropped_since_save |= current != prior_drops;
        }
        #[cfg(d2r_world_host)]
        if s.shared.is_some() {
            if s.dropped_since_save {
                s.fail_shared("a dropped network block interrupted the shared save");
            }
            if opcode == GAME_END && frame != [GAME_END] {
                s.fail_shared("malformed shared game end");
                return;
            }
            if opcode == SYSTEM_ERROR && !s.awaiting_native_admission {
                s.fail_shared("server error during shared play");
            }
            if opcode == SAVE_PART {
                s.fail_shared("unexpected character-only save during shared play");
                return;
            }
        }
        if opcode == GAME_EXIT {
            return self.finish(s, Some(frame));
        }
        match opcode {
            SYSTEM_ERROR => {
                (s.receipt, s.final_image) = (None, None);
                if s.awaiting_native_admission
                    && let Ok(ServerMessage::SystemError(s2c::SystemError { error_code: BAD_FILE })) = ServerMessage::decode(frame)
                {
                    s.join_failed = Some((Some(BAD_FILE), format!(
                        "The server rejected your character save (error {BAD_FILE}). Your local save is unchanged."
                    )));
                    s.ended = true;
                    drop(s);
                    self.changed.notify_all();
                }
                return;
            }
            CREATE_PLAYER | GAME_END => {
                s.game_end_seen |= opcode == GAME_END;
                s.awaiting_native_admission = false;
                return;
            }
            // Even a partial or malformed return must retain its own write-back warning.
            SAVE_PART => s.awaiting_native_admission = false,
            _ => return,
        }
        let part = match ServerMessage::decode(frame) {
            Ok(ServerMessage::SavePart(part)) => part,
            Ok(_) => return,
            Err(e) => {
                s.reset_parts();
                s.final_image = None;
                s.errors.push(format!("0xB3 did not decode: {e:?}"));
                return;
            }
        };
        s.follow_final(&part, prior_drops);
        match s.push(&part, prior_drops) {
            Ok(Some(save)) => match s.target.write(&self.path, &save) {
                Ok(()) => {
                    s.written += 1;
                    if let Some(image) = &mut s.final_image {
                        image.written = Some(save.clone());
                    }
                    if s.left {
                        if matches!(s.target, Target::Native(_)) && !matches!(s.native_start, NativeStart::Drain(_)) {
                            // Persist a valid crossing checkpoint, but do not credit it as a new final image.
                            s.require_drain_image = true;
                        } else {
                            s.after_leave += 1;
                            // Count an actual write even if a gap makes that image inconclusive.
                            s.dropped_since_save = matches!(s.native_start, NativeStart::Drain(before) if before != s.delivered_drops);
                        }
                    }
                    eprintln!("tcpip-ui: save {} of {} bytes written to {}", s.written, save.len(), self.path.display());
                    if s.left && let Some(receipt) = &mut s.receipt {
                        receipt.written(save);
                    }
                }
                Err(e) => s.errors.push(format!("the save was not written to {}: {e}", self.path.display())),
            },
            Ok(None) => {}
            Err(e) => {
                s.reset_parts();
                s.errors.push(format!("0xB3 parts do not join: {e}"));
            }
        }
        drop(s);
        self.changed.notify_all();
    }

    /// The game ended on the client's side (its leave or the server's 0xB0): a save from now on is the last one.
    pub fn left(&self) {
        self.lock().left = true;
    }

    /// Both 0x06 and the drain's cleanup can end the same transfer. Record any
    /// incomplete save once, before a waiting worker can see the final report.
    pub fn end(&self) {
        self.finish(self.lock(), None);
    }

    fn finish(&self, mut s: std::sync::MutexGuard<'_, SinkState>, exit: Option<&[u8]>) {
        if s.ended {
            return;
        }
        #[cfg(d2r_world_host)]
        if s.shared.is_some() {
            s.finish_shared(exit);
        }
        if s.assembler.in_progress() {
            s.errors.push("the game ended before all parts of the save arrived".into());
        } else if matches!(s.target, Target::Native(_)) && s.errors.is_empty() {
            if s.written == 0 {
                s.errors.push("the server did not return a 3.4 save. Your local save is unchanged.".into());
            } else if s.require_drain_image && s.after_leave == 0 {
                s.errors.push("the game ended without a final 3.4 save after the checkpoint".into());
            } else if s.left && !matches!(exit, Some([GAME_EXIT])) {
                // EOF, a failed read and a drain deadline all end without a confirmed exit.
                s.errors.push("the connection ended before confirming a final 3.4 save".into());
            } else if s.dropped_since_save {
                s.errors.push("a dropped network block left the final 3.4 save unconfirmed".into());
            }
        }
        if !matches!(exit, Some([GAME_EXIT])) || s.after_leave == 0 || !s.errors.is_empty() {
            s.receipt = None;
        }
        let drops = s.delivered_drops;
        if !matches!(exit, Some([GAME_EXIT])) || !s.errors.is_empty() || s.final_image.as_ref().is_some_and(|f| f.drops != drops) {
            s.final_image = None;
        }
        s.ended = true;
        drop(s);
        self.changed.notify_all();
    }

    pub fn report(&self) -> SinkReport {
        let s = self.lock();
        SinkReport { written: s.written, after_leave: s.after_leave, ended: s.ended, errors: s.errors.clone(), join_failed: s.join_failed.clone() }
    }

    /// The save with which the hero surely left the game: it started after the leave, arrived and was written whole, and
    /// the server confirmed the exit. A save that this cannot tell about is not wrong, so the write-back does not ask.
    pub(crate) fn final_image(&self) -> Option<Vec<u8>> {
        let s = self.lock();
        s.final_image.as_ref().filter(|_| s.ended)?.written.clone()
    }

    /// Waits until the game ended (0x06, the connection's end or the drain's deadline) or `timeout` passed.
    pub fn wait_ended(&self, timeout: Duration) -> SinkReport {
        let deadline = Instant::now() + timeout;
        let mut s = self.lock();
        while !s.ended {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            s = self.changed.wait_timeout(s, deadline - now).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        }
        let unconfirmed = matches!(s.target, Target::Native(_)) && !s.ended;
        drop(s);
        let mut report = self.report();
        if unconfirmed && !report.ended && report.errors.is_empty() {
            report.errors.push("timed out waiting for the end of the 3.4 save transfer".into());
        }
        report
    }
}

/// The 0xB4 code of a refused join (`Session::connect_open`'s `ConnectionRefused` error names it:
/// "D2GS refused the join with code N (...)").
pub fn refusal_code(error: &io::Error) -> Option<u32> {
    if error.kind() != io::ErrorKind::ConnectionRefused {
        return None;
    }
    let text = error.to_string();
    let rest = &text[text.find("with code ")? + "with code ".len()..];
    rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// The join of the open game failed: the sink records why and the game ends without a save.
pub fn refused(sink: &SaveSink, error: &io::Error) {
    let mut s = sink.lock();
    s.receipt = None;
    s.join_failed = Some((refusal_code(error), error.to_string()));
    s.ended = true;
    drop(s);
    sink.changed.notify_all();
}

/// An open game the TCP/IP worker handed to the game host: the save to upload and the sink of its returns.
#[derive(Clone, Debug)]
pub struct OpenGame {
    pub address: Ipv4Addr,
    pub port: u16,
    pub character: String,
    pub save: Arc<Vec<u8>>,
    pub sink: Arc<SaveSink>,
}

#[cfg(all(test, windows, feature = "world"))]
impl OpenGame {
    pub(crate) fn synthetic_ticket(path: PathBuf) -> Self {
        let (mut sink, save) = SaveSink::synthetic_join_fixture();
        Arc::get_mut(&mut sink).unwrap().path = path;
        Self { address: Ipv4Addr::LOCALHOST, port: 4123, character: "Hero".into(), save: Arc::new(save), sink }
    }
}

// The upload handle denies replacement during logon. Another client opening
// that handle during our Leave could otherwise block even the final rename.
// Reserve the directory entry before opening the primary, through the drain.
// File IDs and contents change at each checkpoint. The pinned parent and
// roster filename stay the same, including when a new image is published.
//
// What a reservation holds: Windows, the handle of a named mutex; Unix, the lock file whose advisory exclusive
// lock is the reservation (it drops with the file, and with the process however it ends).
#[cfg(all(windows, d2r_world_host))]
pub(crate) type Reservation = std::os::windows::io::OwnedHandle;
#[cfg(all(unix, d2r_world_host))]
pub(crate) type Reservation = crate::unix_fs_compat::Reservation;

// Unix: the lock file's name is the same opaque key of the canonical slot path (case-sensitive here), in the user's
// runtime directory (`$XDG_RUNTIME_DIR`, else the temp dir). Existence of a holder, not of the file, is "in use".
#[cfg(all(unix, d2r_world_host))]
fn native_slot_lock(path: &Path) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let (Some(parent), Some(leaf)) = (path.parent(), path.file_name()) else {
        return Err(invalid("Invalid local 3.4 save path."));
    };
    let slot = std::fs::canonicalize(parent)?.join(leaf);
    let key = d2r_assets::pool::hex(&d2r_assets::pool::md5(slot.as_os_str().as_bytes()));
    Ok(crate::unix_fs_compat::lock_dir()?.join(format!("D2R-OpenSave-{key}.lock")))
}

#[cfg(all(unix, d2r_world_host))]
fn reserve_native_slot(path: &Path) -> io::Result<Reservation> {
    crate::unix_fs_compat::lock_file_exclusive(&native_slot_lock(path)?)
        .map_err(|why| invalid(format!("Cannot reserve the selected 3.4 save: {why}")))?
        .ok_or_else(|| invalid("This 3.4 save is already in use. Close the other game and retry."))
}

#[cfg(all(windows, d2r_world_host))]
fn reserve_native_slot(path: &Path) -> io::Result<Reservation> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16) -> *mut c_void;
    }

    let (Some(parent), Some(leaf)) = (path.parent(), path.file_name()) else {
        return Err(invalid("Invalid local 3.4 save path."));
    };
    // Never open the primary to compute the key. Use a short opaque name
    // for the local Windows object, independent of character or server.
    let slot = std::fs::canonicalize(parent)?.join(leaf);
    let bytes: Vec<u8> = slot
        .as_os_str()
        .to_ascii_lowercase()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    let key = d2r_assets::pool::hex(&d2r_assets::pool::md5(&bytes));
    let name: Vec<u16> = format!("Global\\D2R-OpenSave-{key}\0").encode_utf16().collect();

    // SAFETY: name is NUL terminated and lives through the call. Null
    // attributes give a non-inheritable handle. Only existence matters:
    // never take thread ownership or wait for another client.
    let (raw, status) = unsafe {
        SetLastError(0);
        let raw = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        (raw, GetLastError())
    };
    if raw.is_null() {
        let why = io::Error::from_raw_os_error(status as i32);
        return Err(invalid(format!("Cannot reserve the selected 3.4 save: {why}")));
    }
    // SAFETY: even an existing mutex returns a new handle owned by this
    // caller. Close it on refusal and on every exit from the accepted run.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    if status == ERROR_ALREADY_EXISTS {
        return Err(invalid(
            "This 3.4 save is already in use. Close the other game and retry.",
        ));
    }
    Ok(handle)
}

// Only the embedded Windows client takes an open ticket. Hold the selected
// image through logon, then keep the slot and directory handles through the leave drain.
#[cfg(d2r_world_host)]
pub(crate) struct NativeAdmission {
    upload: std::fs::File,
    guards: Arc<shared_save::Writeback>,
}

#[cfg(d2r_world_host)]
impl NativeAdmission {
    pub(crate) fn acquire(game: &OpenGame) -> io::Result<Self> {
        Self::acquire_mode(game, crate::ruleset::shared_stash())
    }

    fn acquire_mode(game: &OpenGame, shared: bool) -> io::Result<Self> {
        use std::fs::OpenOptions;
        use std::io::Read as _;
        #[cfg(unix)]
        use crate::unix_fs_compat::OpenOptionsExt;
        #[cfg(windows)]
        use std::os::windows::fs::OpenOptionsExt;

        const SHARE_READ: u32 = 1;
        const SHARE_WRITE: u32 = 2;
        const GENERIC_READ: u32 = 0x8000_0000;
        const FILE_ADD_FILE: u32 = 2;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const CHANGED: &str = "The selected 3.4 save changed. Refresh the character list.";

        let path = &game.sink.path;
        let bytes = game.save.as_slice();
        {
            let state = game.sink.lock();
            if state.ended || !matches!(&state.target, Target::Native(t) if t.expected.as_slice() == bytes) {
                return Err(invalid(CHANGED));
            }
        }
        if !path.is_absolute() || bytes.len() >= D2R_UPLOAD_LIMIT as usize {
            return Err(invalid(CHANGED));
        }
        let mut directories = Vec::new();
        for dir in save_parents(path)?.into_iter().rev() {
            // Reserve the access both staged renames need. An unrelated idle
            // creator can otherwise pin this directory read-only during play.
            let access = if Some(dir) == path.parent() { GENERIC_READ | FILE_ADD_FILE } else { GENERIC_READ };
            let handle = OpenOptions::new()
                .read(true)
                .access_mode(access)
                .share_mode(SHARE_READ | SHARE_WRITE)
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .open(dir)
                .map_err(|e| match e.raw_os_error() {
                    Some(32) => invalid("Cannot reserve the 3.4 save directory. Close other character lists using it and retry."),
                    _ => invalid(format!("Cannot reserve the 3.4 save directory for write-back: {e}")),
                })?;
            let meta = handle.metadata()?;
            if !meta.is_dir() || linked(&meta) {
                return Err(invalid("The 3.4 save directory is no longer a plain directory."));
            }
            directories.push(handle);
        }

        let slot = reserve_native_slot(path)?;
        check_write_back_ready(path).map_err(invalid)?;
        let guards = shared_save::Writeback::reserve(game, directories, slot, shared)?;
        let upload = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|e| invalid(format!("Cannot reopen the selected 3.4 save: {e}")))?;
        let meta = upload.metadata()?;
        if !meta.is_file() || linked(&meta) || meta.len() != bytes.len() as u64 {
            return Err(invalid(CHANGED));
        }
        let mut current = Vec::with_capacity(bytes.len());
        (&upload).take(meta.len() + 1).read_to_end(&mut current)?;
        if current.as_slice() != bytes {
            return Err(invalid(CHANGED));
        }
        if shared {
            game.sink.register_shared(&guards, bytes)?;
        }
        Ok(Self { upload, guards })
    }

    pub(crate) fn into_writeback(self) -> Arc<shared_save::Writeback> {
        // The primary must be replaceable even on cancellation before play.
        drop(self.upload);
        self.guards
    }
}

static PENDING: Mutex<Option<OpenGame>> = Mutex::new(None);
static ACTIVE: Mutex<Option<Arc<SaveSink>>> = Mutex::new(None);

/// The TCP/IP worker offers the open game of its next ticket.
pub fn offer(game: OpenGame) {
    // Share the ticket's allocation for the rest of play.
    {
        let mut s = game.sink.lock();
        if let Some(receipt) = &mut s.receipt {
            if receipt.upload.as_slice() == game.save.as_slice() {
                receipt.upload = Arc::clone(&game.save);
            } else {
                s.receipt = None;
            }
        }
    }
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(game);
}

/// The game host takes the open game of this ticket (address, port and character); None for a realm ticket. The
/// sink becomes the active one for [`observe`].
pub fn take(address: Ipv4Addr, port: u16, character: &str) -> Option<OpenGame> {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let game = pending.take_if(|g| g.address == address && g.port == port && g.character == character)?;
    *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = Some(game.sink.clone());
    Some(game)
}

/// The worker ends the open game: no sink is active any more. True when the window never took the game.
pub fn retire(sink: &Arc<SaveSink>) -> bool {
    // Match take's lock order. Release both before touching per-sink state.
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if active.as_ref().is_some_and(|a| Arc::ptr_eq(a, sink)) {
        *active = None;
    }
    let untaken = pending.as_ref().is_some_and(|g| Arc::ptr_eq(&g.sink, sink));
    if untaken {
        *pending = None;
    }
    drop((active, pending));
    let mut s = sink.lock();
    if !s.ended {
        // Retirement after a timeout cannot authorize a late write.
        #[cfg(d2r_world_host)]
        if s.shared.is_some() {
            s.fail_shared("the shared save was retired before exit");
        }
        s.receipt = None;
    } else if let Some(receipt) = &mut s.receipt {
        receipt.retired = true;
    }
    untaken
}

/// The window has not taken the open game of `sink` (its game never started its join).
pub fn is_pending(sink: &Arc<SaveSink>) -> bool {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|g| Arc::ptr_eq(&g.sink, sink))
}

fn active() -> Option<Arc<SaveSink>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Avoid taking the active ticket lock for unrelated gameplay frames.
pub fn observe(frame: &[u8]) {
    observe_with(frame, active);
}

/// The first message after a drop matters even if it is unrelated to saves.
pub fn observe_after_drop(frame: &[u8], drops: usize) {
    if let Some(sink) = active() {
        sink.frame_with_drops(frame, Some(drops));
    }
}

fn observe_with(frame: &[u8], current: impl FnOnce() -> Option<Arc<SaveSink>>) {
    if matches!(frame.first(), Some(&CREATE_PLAYER | &SYSTEM_ERROR | &SAVE_PART | &GAME_END | &GAME_EXIT))
        && let Some(sink) = current()
    {
        sink.frame(frame);
    }
}

/// A joined connection can still have readable return frames after a failed Leave write.
pub(crate) trait LeaveSession {
    fn send_leave(&mut self) -> io::Result<()>;
    fn set_drain_timeout(&self) -> io::Result<()>;
    fn read_return(&mut self, raw: &mut Vec<u8>, nonblocking: bool) -> io::Result<bool>;
    fn dropped_frames(&self) -> usize {
        0
    }
    /// A graceful QUIC stream drains its final `Leave`; the other transports have nothing to do.
    fn finish_quic_leave(&mut self) {}
}

impl LeaveSession for d2_gs::d2gs::Session {
    fn dropped_frames(&self) -> usize {
        d2_gs::d2gs::Session::dropped_frames(self)
    }

    fn send_leave(&mut self) -> io::Result<()> {
        self.send(d2_gs::d2gs::Command::Leave)
    }

    fn finish_quic_leave(&mut self) {
        crate::realm_proof::finish_quic_leave(self);
    }

    fn set_drain_timeout(&self) -> io::Result<()> {
        self.set_read_timeout(Duration::from_millis(250))
    }

    fn read_return(&mut self, raw: &mut Vec<u8>, nonblocking: bool) -> io::Result<bool> {
        let event = if nonblocking { self.try_next_world_frame(raw)? } else { self.next_world_frame(raw)? };
        Ok(event.is_some())
    }
}

/// After logon but before the play loop takes ownership, use the sink from this ticket only.
/// Always retain the write result, even if a pending save can still be recovered.
pub(crate) fn leave_before_play(session: &mut impl LeaveSession, sink: Option<&SaveSink>) -> io::Result<()> {
    let leave = session.send_leave();
    if let Some(sink) = sink {
        drain_to_sink(session, &mut Vec::new(), sink);
    }
    if leave.is_ok() {
        session.finish_quic_leave();
    }
    leave
}

/// After the game on the client's side in an open game (its leave, or the server's 0xB0): reads until 0x06, the end
/// of the connection or [`LEAVE_DRAIN`], so the last save arrives. A realm game returns at once.
pub fn drain_after_leave(session: &mut d2_gs::d2gs::Session, raw: &mut Vec<u8>) {
    let Some(sink) = active() else { return };
    drain_to_sink(session, raw, &sink);
}

fn drain_to_sink(session: &mut impl LeaveSession, raw: &mut Vec<u8>, sink: &SaveSink) {
    sink.left();
    if sink.report().ended {
        return;
    }
    let deadline = Instant::now() + LEAVE_DRAIN;
    // Setting a read timeout can itself be the preparation failure. Do not rely on
    // the previous socket timeout in that case, or spin on an empty receive queue.
    let nonblocking = session.set_drain_timeout().is_err();
    while Instant::now() < deadline {
        match session.read_return(raw, nonblocking) {
            Ok(true) => {
                let drops = session.dropped_frames();
                #[cfg(d2r_world_host)]
                if sink.is_shared() {
                    // receive may call back into shared_snapshot. Hold no sink lock here.
                    if let Err(error) = crate::play::shared_session::receive(raw, drops) {
                        sink.shared_failure(&error);
                    }
                }
                sink.frame_with_drops(raw, Some(drops));
                if raw.first() == Some(&GAME_EXIT) || (raw.first() == Some(&SYSTEM_ERROR) && sink.lock().ended) {
                    break;
                }
            }
            Ok(false) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                #[cfg(d2r_world_host)]
                if sink.is_shared()
                    && let Err(error) = crate::play::shared_session::check_timeout()
                {
                    sink.shared_failure(&error);
                    break;
                }
                if nonblocking {
                    std::thread::sleep(Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())));
                }
            }
            Err(e) => {
                eprintln!("tcpip-ui: the connection ended after the leave ({e})");
                break;
            }
        }
    }
    let r = sink.report();
    eprintln!("tcpip-ui: leave drain done: {} save(s) after the leave, {} in all", r.after_leave, r.written);
    sink.end();
    #[cfg(d2r_world_host)]
    if sink.is_shared() {
        let final_report = sink.report();
        if let Some(first) = final_report.errors.first() {
            crate::play::shared_session::retire_failed(&invalid(first.clone()));
        }
    }
}

// The binary test harness cannot opt the process-wide ruleset into a native game.
// Exercise the same native branch and installed tables without changing other tests.
#[cfg(test)]
pub(crate) fn validate_native_for_qa(bytes: &[u8], name: &str, class: u8, edition: Option<u8>) -> Result<(), String> {
    let edition = edition.ok_or("Missing native edition")?;
    validate_with_tables(bytes, name, class, edition, native_tables_for_edition(edition)?)
}

#[cfg(all(test, windows))]
pub(crate) mod test_junction;

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::open_game::return_parts;

    mod confirmed_worn;
    mod loopback;
    mod native;

    #[cfg(all(windows, feature = "world"))]
    mod same_slot;
    #[cfg(all(windows, feature = "world"))]
    mod supersede;
    mod final_image;
    #[cfg(all(windows, feature = "world"))]
    mod power_loss;

    #[test]
    fn an_edited_save_never_replaces_a_newer_one() {
        let d = dir("edited-save");
        let hero = d.join("Hero.d2s");
        std::fs::write(&hero, b"before").unwrap();
        let newer = || std::fs::write(&hero, b"newer").unwrap();
        let error = install_edited(&hero, b"before", b"edited", "Hero", newer).unwrap_err();
        assert!(error.contains("Hero's save file changed"), "{error}");
        assert_eq!(std::fs::read(&hero).unwrap(), b"newer");
        assert!(install_edited(&hero, b"before", b"edited", "Hero", || panic!("it was different from the start")).is_err());
        let gone = || std::fs::remove_file(&hero).unwrap();
        assert!(install_edited(&hero, b"newer", b"edited", "Hero", gone).is_err());
        assert!(!hero.exists(), "a deleted character does not come back");
        std::fs::write(&hero, b"before").unwrap();
        let backup = install_edited(&hero, b"before", b"edited", "Hero", || {}).unwrap();
        assert_eq!((std::fs::read(&hero).unwrap(), std::fs::read(backup).unwrap()), (b"edited".to_vec(), b"before".to_vec()));
        assert!(std::fs::read_dir(&d).unwrap().flatten().all(|e| !e.path().to_string_lossy().ends_with("tmp")));
    }

    #[cfg(all(unix, d2r_world_host))]
    #[test]
    fn native_slot_reservation_is_exclusive_per_slot_and_released_on_drop() {
        let d = dir("native-slot");
        let hero = d.join("Hero.d2s");
        let locks = [native_slot_lock(&hero).unwrap(), native_slot_lock(&d.join("Other.d2s")).unwrap()];
        let first = reserve_native_slot(&hero).unwrap();
        for same in [hero.clone(), d.join(".").join("Hero.d2s")] {
            let err = reserve_native_slot(&same).err().expect("the held slot was reserved twice");
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(err.to_string().contains("already in use"), "{err}");
        }
        // Another character slot is independent, and the lock is gone with its owner.
        let other = reserve_native_slot(&d.join("Other.d2s")).unwrap();
        drop(first);
        let again = reserve_native_slot(&hero).unwrap();
        assert!(reserve_native_slot(&hero).is_err());
        assert!(reserve_native_slot(Path::new("/")).is_err(), "a path without a leaf is invalid");
        drop((again, other));
        for lock in locks {
            let _ = std::fs::remove_file(lock);
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tcpip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn write_back_replaces_the_file_and_keeps_a_backup() {
        let d = dir("write");
        let save = d.join("Hero.d2s");
        std::fs::write(&save, b"old save").unwrap();
        write_back(&save, b"new save bytes").unwrap();
        assert_eq!(std::fs::read(&save).unwrap(), b"new save bytes");
        assert_eq!(std::fs::read(sibling(&save, "bak")).unwrap(), b"old save");
        assert!(!sibling(&save, "tmp").exists(), "no temporary file left");
        // a new file gets no backup
        let fresh = d.join("New.d2s");
        write_back(&fresh, b"x").unwrap();
        assert!(!sibling(&fresh, "bak").exists());
        assert!(write_back(&fresh, b"").is_err(), "an empty save is refused");
        assert_eq!(std::fs::read(&fresh).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn crash_leftover_stage_files_block_write_back_and_are_reported_before_play() {
        let d = dir("leftover");
        let save = d.join("Hero.d2s");
        let bak = sibling(&save, "bak");
        std::fs::write(&save, b"current").unwrap();
        check_write_back_ready(&save).unwrap();
        // An ordinary backup and other characters' stage files are not leftovers of this one.
        std::fs::write(&bak, b"previous").unwrap();
        std::fs::write(sibling(&d.join("Other.d2s"), "tmp"), b"other").unwrap();
        check_write_back_ready(&save).unwrap();
        for leftover in [sibling(&save, "tmp"), sibling(&bak, "tmp"), sibling(&bak, "prev")] {
            std::fs::write(&leftover, b"interrupted").unwrap();
            // The failure the check predicts: the write-back after play is refused.
            assert!(write_back(&save, b"progress").is_err(), "{}", leftover.display());
            let error = check_write_back_ready(&save).unwrap_err();
            let leaf = leftover.file_name().unwrap().to_str().unwrap();
            assert!(error.contains(leaf) && error.contains("Move or delete"), "{error}");
            // Reported, never removed or truncated, and the save and backup are unchanged.
            assert_eq!(std::fs::read(&leftover).unwrap(), b"interrupted");
            assert_eq!(std::fs::read(&save).unwrap(), b"current");
            assert_eq!(std::fs::read(&bak).unwrap(), b"previous");
            std::fs::remove_file(&leftover).unwrap();
            check_write_back_ready(&save).unwrap();
        }
        // A directory in the stage slot blocks the exclusive create as well.
        std::fs::create_dir(sibling(&save, "tmp")).unwrap();
        assert!(check_write_back_ready(&save).is_err());
        assert!(write_back(&save, b"progress").is_err());
        std::fs::remove_dir(sibling(&save, "tmp")).unwrap();
        write_back(&save, b"progress").unwrap();
        assert_eq!(std::fs::read(&save).unwrap(), b"progress");
        assert_eq!(std::fs::read(&bak).unwrap(), b"current");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn exit_during_a_save_reports_one_error_and_preserves_both_files() {
        let d = dir("partial-exit");
        let path = d.join("Hero.d2s");
        let backup = sibling(&path, "bak");
        std::fs::write(&path, b"uploaded").unwrap();
        std::fs::write(&backup, b"previous").unwrap();
        let sink = SaveSink::new(path.clone());
        sink.left();
        let parts = return_parts(&[7; 300]);
        sink.frame(&ServerMessage::SavePart(parts[0].clone()).encode());
        assert_eq!(sink.wait_ended(Duration::ZERO), SinkReport::default());

        sink.frame(&[GAME_EXIT, 0]);
        let r = sink.wait_ended(Duration::ZERO);
        assert!(r.ended);
        assert_eq!((r.written, r.after_leave), (0, 0));
        assert_eq!(r.errors.len(), 1);
        assert!(r.errors[0].contains("before all parts of the save arrived"));
        sink.end(); // drain cleanup after 0x06
        assert_eq!(sink.report(), r);
        assert_eq!(std::fs::read(&path).unwrap(), b"uploaded");
        assert_eq!(std::fs::read(&backup).unwrap(), b"previous");
        assert!(!sibling(&path, "tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn drain_ending_mid_save_without_exit_keeps_the_last_checkpoint() {
        let d = dir("partial-drain");
        let path = d.join("Hero.d2s");
        std::fs::write(&path, b"uploaded").unwrap();
        let sink = SaveSink::new(path.clone());
        for part in return_parts(b"checkpoint") {
            sink.frame(&ServerMessage::SavePart(part).encode());
        }
        sink.left();
        let parts = return_parts(&[9; 300]);
        sink.frame(&ServerMessage::SavePart(parts[0].clone()).encode());
        sink.end(); // EOF, socket error or drain deadline without 0x06
        sink.end();
        let r = sink.wait_ended(Duration::ZERO);
        assert!(r.ended);
        assert_eq!((r.written, r.after_leave), (1, 0));
        assert_eq!(r.errors.len(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"checkpoint");
        assert_eq!(std::fs::read(sibling(&path, "bak")).unwrap(), b"uploaded");
        assert!(!sibling(&path, "tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn leave_without_a_started_save_is_not_a_truncated_transfer() {
        let sink = SaveSink::new(PathBuf::from("unused.d2s"));
        sink.left();
        sink.end();
        assert_eq!(sink.report(), SinkReport { ended: true, ..Default::default() });
    }

    #[test]
    fn the_sink_joins_parts_writes_every_complete_save_and_counts_the_leave_save() {
        let d = dir("sink");
        let path = d.join("Hero.d2s");
        std::fs::write(&path, b"uploaded").unwrap();
        let sink = SaveSink::new(path.clone());
        let periodic: Vec<u8> = (0..700u32).map(|i| i as u8).collect();
        for part in return_parts(&periodic) {
            sink.frame(&ServerMessage::SavePart(part).encode());
        }
        assert_eq!(std::fs::read(&path).unwrap(), periodic);
        sink.frame(&[0x01, 0, 0, 0]); // other frames are ignored
        // a stopped host (--exit-on-input-end): 0xB0, then the save, then 0x06
        sink.frame(&[GAME_END]);
        sink.left();
        assert!(!sink.report().ended, "0xB0 does not end the game's saves");
        let leave: Vec<u8> = (0..300u32).map(|i| (i * 7) as u8).collect();
        for part in return_parts(&leave) {
            sink.frame(&ServerMessage::SavePart(part).encode());
        }
        sink.frame(&[GAME_EXIT, 0]);
        sink.end();
        let r = sink.wait_ended(Duration::from_millis(10));
        assert_eq!(r, SinkReport { written: 2, after_leave: 1, ended: true, errors: Vec::new(), join_failed: None });
        assert_eq!(std::fs::read(&path).unwrap(), leave);
        assert_eq!(std::fs::read(sibling(&path, "bak")).unwrap(), periodic);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_refused_join_names_its_code() {
        let refused = io::Error::new(io::ErrorKind::ConnectionRefused, "D2GS refused the join with code 6 (strgamefailillegal) while waiting for Greeting");
        assert_eq!(refusal_code(&refused), Some(6));
        assert_eq!(refusal_code(&io::Error::new(io::ErrorKind::ConnectionRefused, "connection refused")), None);
        assert_eq!(refusal_code(&io::Error::new(io::ErrorKind::TimedOut, "with code 4")), None);
        let sink = SaveSink::new(PathBuf::from("unused.d2s"));
        super::refused(&sink, &refused);
        let r = sink.wait_ended(Duration::from_millis(1));
        assert!(r.ended && r.join_failed.as_ref().is_some_and(|(code, _)| *code == Some(6)));
    }

    #[test]
    fn only_the_offered_ticket_takes_the_open_game() {
        let sink = SaveSink::new(PathBuf::from("unused.d2s"));
        let game = OpenGame { address: Ipv4Addr::LOCALHOST, port: 4123, character: "Hero".into(), save: Arc::new(vec![1]), sink: sink.clone() };
        offer(game);
        assert!(take(Ipv4Addr::LOCALHOST, 4000, "Hero").is_none(), "another port is a realm ticket");
        assert!(take(Ipv4Addr::LOCALHOST, 4123, "Hero").is_some());
        assert!(active().is_some_and(|a| Arc::ptr_eq(&a, &sink)));
        assert!(take(Ipv4Addr::LOCALHOST, 4123, "Hero").is_none(), "taken once");
        retire(&sink);
        assert!(active().is_none());
    }

    #[test]
    fn convert_edition1_bytes_upgrades_and_round_trips() {
        use d2_save::d2r::{D2rSave, game_version};
        use d2_save::save_header::{MAGIC, checksum};

        let mut bytes = vec![0u8; 833];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&105u32.to_le_bytes());
        bytes[0x18..0x1c].copy_from_slice(&[3, 16, 30, 12]); // Paladin, level 12
        bytes[0xf8] = game_version::CLASSIC;
        bytes[0x12b..0x12b + 7].copy_from_slice(b"Paladin");
        bytes[403..413].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
        bytes[701..709].copy_from_slice(b"WS\x01\0\0\0\x50\0");
        bytes[781..785].copy_from_slice(b"\x01\x77\x34\0");
        bytes.extend_from_slice(b"gf\xff\x01if");
        bytes.extend_from_slice(&[0; 30]);
        bytes.extend_from_slice(b"JM\0\0JM\0\0");
        let size = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&size.to_le_bytes());
        let sum = checksum(&bytes);
        bytes[12..16].copy_from_slice(&sum.to_le_bytes());

        let tables = TxtSaveTables::default();
        let converted = convert_edition1_bytes(&bytes, &tables).unwrap();
        let parsed = D2rSave::parse_native(&converted, &tables).unwrap();
        assert_eq!(parsed.name(), "Paladin");
        assert_eq!(parsed.class(), 3);
        assert_eq!(parsed.level(), 12);
        assert!(parsed.expansion());
        assert_eq!(parsed.game_version(), game_version::EXPANSION);
        assert!(parsed.items.tail.as_ref().is_some_and(|t| t.demon.is_none()));
        // Already edition 2 is refused by edition-1 converter, and can then upgrade to edition 3.
        assert!(convert_edition1_bytes(&converted, &tables).is_err());
        let rotw = convert_edition2_bytes(&converted, &tables).unwrap();
        assert_eq!(D2rSave::parse_native(&rotw, &tables).unwrap().game_version(), game_version::WARLOCK);
    }

    #[test]
    fn convert_edition2_bytes_upgrades_and_round_trips() {
        use d2_save::d2r::{D2rSave, game_version};
        use d2_save::save_header::{MAGIC, checksum};

        let mut bytes = vec![0u8; 833];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&105u32.to_le_bytes());
        bytes[0x18..0x1c].copy_from_slice(&[6, 16, 30, 12]); // Assassin, level 12
        bytes[0xf8] = game_version::EXPANSION;
        bytes[0x12b..0x12b + 8].copy_from_slice(b"Assassin");
        bytes[403..413].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
        bytes[701..709].copy_from_slice(b"WS\x01\0\0\0\x50\0");
        bytes[781..785].copy_from_slice(b"\x01\x77\x34\0");
        bytes.extend_from_slice(b"gf\xff\x01if");
        bytes.extend_from_slice(&[0; 30]);
        bytes.extend_from_slice(b"JM\0\0JM\0\0jfkf\0");
        let size = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&size.to_le_bytes());
        let sum = checksum(&bytes);
        bytes[12..16].copy_from_slice(&sum.to_le_bytes());

        let tables = TxtSaveTables::default();
        let converted = convert_edition2_bytes(&bytes, &tables).unwrap();
        let parsed = D2rSave::parse_native(&converted, &tables).unwrap();
        assert_eq!(parsed.name(), "Assassin");
        assert_eq!(parsed.class(), 6);
        assert_eq!(parsed.level(), 12);
        assert_eq!(parsed.game_version(), game_version::WARLOCK);
        assert!(parsed.items.tail.as_ref().and_then(|t| t.demon.as_ref()).is_some_and(|d| d.section_version == 1 && d.present == 0));
        // Already edition 3 is refused.
        assert!(convert_edition2_bytes(&converted, &tables).is_err());
    }

    #[test]
    fn convert_edition_bytes_support_extended_saves_and_reject_mismatched_versions() {
        use d2_save::d2r::{D2rSave, EXTENDED_VERSION, game_version};
        use d2_save::save_header::{MAGIC, checksum};
        use d2_tables::DataProfile;

        let build = |version: u32, edition: u8, class: u8, name: &[u8], extended: bool| {
            let mut bytes = vec![0u8; 833];
            bytes[..4].copy_from_slice(&MAGIC);
            bytes[4..8].copy_from_slice(&version.to_le_bytes());
            if edition != game_version::CLASSIC {
                bytes[0x14] = 0x20;
            }
            bytes[0x18..0x1c].copy_from_slice(&[class, 16, 30, 12]);
            bytes[0xf8] = edition;
            bytes[0x12b..0x12b + name.len()].copy_from_slice(name);
            bytes[403..413].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
            bytes[701..709].copy_from_slice(b"WS\x01\0\0\0\x50\0");
            bytes[781..785].copy_from_slice(b"\x01\x77\x34\0");
            bytes.extend_from_slice(if extended { b"gf\xff\x03if" } else { b"gf\xff\x01if" });
            bytes.extend_from_slice(&[0; 30]);
            match edition {
                game_version::CLASSIC => bytes.extend_from_slice(b"JM\0\0JM\0\0"),
                game_version::EXPANSION => bytes.extend_from_slice(b"JM\0\0JM\0\0jfkf\0"),
                _ => unreachable!(),
            }
            let size = bytes.len() as u32;
            bytes[8..12].copy_from_slice(&size.to_le_bytes());
            let sum = checksum(&bytes);
            bytes[12..16].copy_from_slice(&sum.to_le_bytes());
            bytes
        };

        let vanilla = TxtSaveTables::default();
        let extended = TxtSaveTables::default().with_profile(DataProfile::D2r34Extended);
        let vanilla_ver = crate::ruleset::save_version_for(DataProfile::D2r34Vanilla);
        let extended_ver = crate::ruleset::save_version_for(DataProfile::D2r34Extended);
        assert_eq!(extended_ver, EXTENDED_VERSION);

        let ext_ed1 = build(extended_ver, game_version::CLASSIC, 3, b"Paladin", true);
        let ext_ed2_from_1 = convert_edition1_bytes(&ext_ed1, &extended).unwrap();
        let parsed_ed2 = D2rSave::parse_native(&ext_ed2_from_1, &extended).unwrap();
        assert_eq!(parsed_ed2.version(), EXTENDED_VERSION);
        assert_eq!(parsed_ed2.name(), "Paladin");
        assert_eq!(parsed_ed2.class(), 3);
        assert!(parsed_ed2.expansion());
        assert_eq!(parsed_ed2.game_version(), game_version::EXPANSION);
        assert!(parsed_ed2.items.tail.as_ref().is_some_and(|t| t.demon.is_none()));
        validate_with_tables(&ext_ed2_from_1, "Paladin", 3, game_version::EXPANSION, &extended).unwrap();
        assert!(convert_edition1_bytes(&ext_ed2_from_1, &extended).is_err());

        let ext_ed3_from_1 = convert_edition2_bytes_with(&ext_ed2_from_1, &extended, &extended).unwrap();
        let parsed_ed3 = D2rSave::parse_native(&ext_ed3_from_1, &extended).unwrap();
        assert_eq!(parsed_ed3.version(), EXTENDED_VERSION);
        assert_eq!(parsed_ed3.game_version(), game_version::WARLOCK);
        assert!(parsed_ed3.items.tail.as_ref().and_then(|t| t.demon.as_ref()).is_some_and(|d| d.section_version == 1 && d.present == 0));
        validate_with_tables(&ext_ed3_from_1, "Paladin", 3, game_version::WARLOCK, &extended).unwrap();
        assert!(convert_edition2_bytes_with(&ext_ed3_from_1, &extended, &extended).is_err());

        let ext_ed2 = build(extended_ver, game_version::EXPANSION, 6, b"Assassin", true);
        let ext_ed3 = convert_edition2_bytes_with(&ext_ed2, &extended, &extended).unwrap();
        let parsed_assassin = D2rSave::parse_native(&ext_ed3, &extended).unwrap();
        assert_eq!((parsed_assassin.version(), parsed_assassin.name().as_str(), parsed_assassin.class(), parsed_assassin.game_version()), (EXTENDED_VERSION, "Assassin", 6, game_version::WARLOCK));
        validate_with_tables(&ext_ed3, "Assassin", 6, game_version::WARLOCK, &extended).unwrap();

        let vanilla_ed1 = build(vanilla_ver, game_version::CLASSIC, 3, b"Paladin", false);
        let vanilla_ed2 = build(vanilla_ver, game_version::EXPANSION, 6, b"Assassin", false);
        assert!(convert_edition1_bytes(&vanilla_ed1, &extended).is_err());
        assert!(convert_edition1_bytes(&ext_ed1, &vanilla).is_err());
        assert!(convert_edition2_bytes_with(&vanilla_ed2, &extended, &extended).is_err());
        assert!(convert_edition2_bytes_with(&ext_ed2, &vanilla, &vanilla).is_err());
        assert!(convert_edition2_bytes_with(&vanilla_ed2, &vanilla, &extended).is_err());
        assert!(convert_edition2_bytes_with(&ext_ed2, &extended, &vanilla).is_err());

        struct ResetRotw;
        impl Drop for ResetRotw {
            fn drop(&mut self) {
                crate::ruleset::override_rotw_for_thread(None);
            }
        }
        crate::ruleset::override_rotw_for_thread(Some(false));
        let _reset = ResetRotw;
        let err = convert_edition2_file(Path::new("/tmp/nonexistent.d2s"), "Assassin", 6).unwrap_err();
        assert_eq!(err, crate::ruleset::ROTW_UNAVAILABLE);
    }

    #[test]
    fn delete_local_save_removes_plain_d2s_and_rejects_traversal() {
        let d = dir("delete-local");
        let save = d.join("TempHero.d2s");
        std::fs::write(&save, b"save").unwrap();
        assert!(delete_local_save(&d.join("../TempHero.d2s")).is_err());
        assert!(delete_local_save(&d.join("TempHero.txt")).is_err());
        delete_local_save(&save).unwrap();
        assert!(!save.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn resolve_native_base_table_override_matches_server_overlay_precedence() {
        let d = dir("native-base-overlay-layers");
        let dual_root = d.join("dual");
        let single_root = d.join("single");
        let dual_rotw_weapons_root = d.join("dual-rotw-weapons");
        let write = |base: &Path, rel: &str| {
            let p = base.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"Code\r\n").unwrap();
            p.canonicalize().unwrap()
        };
        write(&dual_root, "data/global/excel/weapons.txt");
        let dual_base_weapons = write(&dual_root, "data/global/excel/base/weapons.txt");
        write(&dual_root, "data/global/excel/armor.txt");
        let single_weapons = write(&single_root, "data/global/excel/weapons.txt");
        write(&dual_rotw_weapons_root, "data/global/excel/base/colors.txt");
        write(&dual_rotw_weapons_root, "data/global/excel/weapons.txt");

        let dual = scan_overlay_excel_layer(&dual_root, "");
        let single = scan_overlay_excel_layer(&single_root, "");
        let dual_rotw_weapons = scan_overlay_excel_layer(&dual_rotw_weapons_root, "");
        assert!(dual.has_base_bank);
        assert!(!single.has_base_bank);
        assert!(dual_rotw_weapons.has_base_bank);

        assert!(resolve_native_base_table_override(&[], "weapons").is_none());

        // Dual-bank only -> selects its base/weapons.txt and returns None for top-level-only armor.txt.
        let (vpath, _, fpath) = resolve_native_base_table_override(std::slice::from_ref(&dual), "weapons").unwrap();
        assert_eq!(vpath, "data/global/excel/base/weapons.txt");
        assert_eq!(fpath, dual_base_weapons.as_path());
        assert!(resolve_native_base_table_override(std::slice::from_ref(&dual), "armor").is_none());

        // Single-bank only -> falls back to top-level excel/weapons.txt, None for untouched misc.txt.
        let (vpath, _, fpath) = resolve_native_base_table_override(std::slice::from_ref(&single), "weapons").unwrap();
        assert_eq!(vpath, "data/global/excel/weapons.txt");
        assert_eq!(fpath, single_weapons.as_path());
        assert!(resolve_native_base_table_override(std::slice::from_ref(&single), "misc").is_none());

        // Stacked [dual (low), single (high)] -> higher-priority single-bank wins.
        let stacked_single_top = [dual, single];
        let (vpath, _, fpath) = resolve_native_base_table_override(&stacked_single_top, "weapons").unwrap();
        assert_eq!(vpath, "data/global/excel/weapons.txt");
        assert_eq!(fpath, single_weapons.as_path());
        assert!(resolve_native_base_table_override(&stacked_single_top, "armor").is_none());

        // Stacked [single (low), dual_rotw_weapons (high)] -> higher dual-bank skips its RotW-only
        // weapons.txt and resolves directly to lower single-bank's exact file path.
        let single_low = scan_overlay_excel_layer(&single_root, "");
        let stacked_dual_top = [single_low, dual_rotw_weapons];
        let (vpath, _, fpath) = resolve_native_base_table_override(&stacked_dual_top, "weapons").unwrap();
        assert_eq!(vpath, "data/global/excel/weapons.txt");
        assert_eq!(fpath, single_weapons.as_path());

        let _ = std::fs::remove_dir_all(&d);
    }
}
