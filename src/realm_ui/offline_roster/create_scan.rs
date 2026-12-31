//! Fallible v105 roster for one serialized starter submission. Ordinary UI
//! listings skip unreadable files and collapse names, so they cannot prove
//! that a new name is free. Keep all evidence private to this submission.

use super::{CLASSIC_DIR, LocalCharacter, NATIVE_DIR, Roster, is_link};
use d2_save::{FormatError, SaveFormat};
use d2_tables::DataProfile;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, String>;
type Validate = fn(&[u8], &str, u8, Option<u8>) -> Result<()>;
type Images = BTreeMap<PathBuf, Vec<u8>>;

const CHANGED: &str = "The 3.4 roster changed during creation. Refresh the roster.";
const UNSAFE: &str = "A local save or its directory has an unsafe path.";

fn io_error(error: io::Error) -> String {
    // Do not surface the path, a candidate name or the saved image.
    format!("Cannot complete the local roster scan ({:?}).", error.kind())
}

struct Root {
    path: PathBuf,
    pin: platform::Pin,
}

/// Keep direct launches on the original path. Only the launcher's own
/// junction may be resolved, before appending either save directory.
pub(in crate::realm_ui) fn executable_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(io_error)?;
    let dir = exe.parent().ok_or(UNSAFE)?;
    #[cfg(windows)]
    if fs::symlink_metadata(dir).is_ok_and(|meta| is_link(&meta)) {
        check_path(&exe)?;
        if !dir.parent().is_some_and(super::plain_directory) {
            return Err(UNSAFE.into());
        }
        let physical = d2r_client_core::stablepath::original_program(&exe).ok_or(UNSAFE)?;
        check_path(&physical)?;
        return Ok(physical.parent().ok_or(UNSAFE)?.to_owned());
    }
    Ok(dir.to_owned())
}

/// Only the default TCP/IP worker provisions folders, once before listing.
/// Never create anything under a distinct working directory. Failure to
/// prepare either sibling must not prevent a read-only scan of the other.
pub(in crate::realm_ui) fn prepare_nearby() {
    if let Ok(parent) = executable_dir() {
        prepare_folders(&parent);
    }
}

fn prepare_folders(parent: &Path) {
    for leaf in [CLASSIC_DIR, NATIVE_DIR] {
        let path = parent.join(leaf);
        if check_path(&path).is_err() {
            continue;
        }
        // Pin every ancestor before creating just the absent final component.
        // Never follow, replace or remove an occupied entry.
        if let Ok(pin) = platform::pin(&path, true, None)
            && pin.dir.is_none()
        {
            let _ = platform::create_primary(&Root { path, pin });
        }
    }
}

#[derive(Default)]
struct History {
    passes: u8,
    images: Option<Images>,
}

/// Construct once for the current idle worker generation. A failed scan
/// invalidates this submission, including any earlier successful snapshots.
pub(in crate::realm_ui) struct Roots {
    roots: Vec<Root>,
    validate: Validate,
    cwd: Option<PathBuf>,
    history: Cell<Option<History>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForeignSave {
    Version(u32),
    SharedStash,
}

/// Classify a save belonging to another version, data profile, or shared stash, else None.
fn foreign_save(bytes: &[u8], data: DataProfile) -> Option<ForeignSave> {
    match SaveFormat::detect_for_profile(bytes, data) {
        Ok(fmt) if fmt != SaveFormat::D2r(crate::ruleset::save_version_for(data)) => {
            Some(ForeignSave::Version(fmt.version()))
        }
        Err(
            FormatError::Extended
            | FormatError::OfflineExtended
            | FormatError::RequiresImport { .. }
            | FormatError::Version(_),
        ) => Some(ForeignSave::Version(u32::from_le_bytes(
            bytes[4..8].try_into().expect("a detected version"),
        ))),
        Err(FormatError::SharedStash) => Some(ForeignSave::SharedStash),
        Ok(_) | Err(FormatError::Magic | FormatError::Short(_)) => None,
    }
}

impl Roots {
    pub(in crate::realm_ui) fn nearby() -> Result<Self> {
        let validate = native_validator()?;
        let first = executable_dir()?.join(NATIVE_DIR);
        let cwd = std::env::current_dir().map_err(io_error)?;
        let mut roots = Self::open(&[first, cwd.join(NATIVE_DIR)], true, validate)?;
        roots.cwd = Some(cwd);
        Ok(roots)
    }

    /// The caller already supplied save directories, including the primary.
    pub(in crate::realm_ui) fn explicit(dirs: &[PathBuf]) -> Result<Self> {
        Self::open(dirs, false, native_validator()?)
    }

    fn open(dirs: &[PathBuf], nearby: bool, validate: Validate) -> Result<Self> {
        let first = dirs.first().ok_or(UNSAFE)?;
        if first.file_name().and_then(|n| n.to_str()) != Some(NATIVE_DIR) {
            return Err(UNSAFE.into());
        }
        let mut roots: Vec<Root> = Vec::new();
        for (index, path) in dirs.iter().enumerate() {
            check_path(path)?;
            if roots.iter().any(|r| r.path == *path) {
                continue;
            }
            // Nearby can offer creation against a verified, absent final leaf.
            // Retain its parent pin. Explicit directories must already exist.
            let primary = roots.first().map(|root| &root.pin);
            let optional = nearby && index < 2 && path.file_name().and_then(|n| n.to_str()) == Some(NATIVE_DIR);
            let pin = platform::pin(path, optional, primary).map_err(io_error)?;
            roots.push(Root {
                path: path.clone(),
                pin,
            });
        }
        Ok(Self {
            roots,
            validate,
            cwd: None,
            history: Cell::new(Some(History::default())),
        })
    }

    pub(in crate::realm_ui) fn directory(&self) -> &Path {
        &self.roots[0].path
    }

    /// If still absent after startup, only a validated submission may create
    /// the primary. Readiness, F5 and cancellation never create a directory.
    pub(in crate::realm_ui) fn prepare_for_publish(mut self) -> Result<Self> {
        if self.roots[0].pin.dir.is_some() {
            return Ok(self);
        }
        let history = self.history.get_mut().as_ref().ok_or(CHANGED)?;
        if history.passes != 0 || history.images.is_none() {
            return Err(CHANGED.into());
        }
        // Check the final slot length and revalidate every original pin and
        // image before the only mkdir. A racing creator is never adopted.
        check_path(&self.directory().join("warlock-00000000-00000000.d2s"))?;
        self.read()?;
        let (primary, others) = self.roots.split_first_mut().ok_or(UNSAFE)?;
        let created = platform::create_primary(primary).map_err(io_error)?;
        if created.dir.is_none() {
            return Err(UNSAFE.into());
        }
        if !pinned_names(&created)?.is_empty() {
            return Err(CHANGED.into());
        }
        // Two spellings of the same pinned parent and fixed leaf can both
        // have been absent. Only that alias may change with the primary.
        for other in others {
            if other.pin.key == primary.pin.key {
                let alias = platform::pin(&other.path, false, Some(&created)).map_err(io_error)?;
                if alias.key != created.key {
                    return Err(CHANGED.into());
                }
                other.pin = alias;
            }
        }
        primary.pin = created;
        self.read()?;
        Ok(self)
    }

    /// The three callbacks in create_new run before encoding, immediately
    /// before publication, and after the writer has verified the published file.
    pub(in crate::realm_ui) fn refresh(&self) -> Result<Vec<(String, PathBuf)>> {
        Ok(self.scan(true)?.into_iter().map(|c| (c.row.name, c.path)).collect())
    }

    /// A private worker read does not advance the publication sequence.
    pub(in crate::realm_ui) fn read(&self) -> Result<Vec<LocalCharacter>> {
        self.scan(false)
    }

    fn check_cwd(&self) -> Result<()> {
        if let Some(cwd) = &self.cwd {
            if std::env::current_dir().map_err(io_error)? != *cwd {
                return Err(CHANGED.into());
            }
        }
        Ok(())
    }

    fn scan(&self, callback: bool) -> Result<Vec<LocalCharacter>> {
        let mut state = self.history.take().ok_or(CHANGED)?;
        if callback && self.roots[0].pin.dir.is_none() {
            return Err(CHANGED.into());
        }
        self.check_cwd()?;
        let mut rows = Vec::new();
        let published = callback && state.passes == 2;
        let mut addition = false;
        let mut images = Images::new();
        for (index, root) in self.roots.iter().enumerate() {
            root.check(&self.roots[0].pin)?;
            if root.pin.dir.is_none() {
                continue;
            }
            // The executable directory and working directory can coincide.
            // Compare pinned directory identities, never case-fold pathnames.
            if self.roots[..index].iter().any(|r| r.pin.key == root.pin.key) {
                continue;
            }
            let files = pinned_names(&root.pin)?;
            for leaf in &files {
                let path = root.path.join(leaf);
                check_path(&path)?;
                let bytes = pinned_image(&root.pin, leaf)?;
                // Skip valid-magic saves outside the active version so foreign saves or misnamed stashes never disable Create New.
                if let Some(foreign) = foreign_save(&bytes, crate::native_profile::data_profile()) {
                    match foreign {
                        ForeignSave::Version(version) => eprintln!(
                            "tcpip-ui: skipping non-3.4 save {} (version {version} / {version:#x}) during 3.4 roster scan",
                            path.display()
                        ),
                        ForeignSave::SharedStash => eprintln!(
                            "tcpip-ui: skipping shared stash {} during 3.4 roster scan",
                            path.display()
                        ),
                    }
                    continue;
                }
                let c = LocalCharacter::native(path.clone(), &bytes).ok_or_else(|| {
                    eprintln!("tcpip-ui: create_scan rejected {}: invalid 3.4 save header", path.display());
                    "Invalid 3.4 save header.".to_owned()
                })?;
                (self.validate)(&bytes, &c.row.name, c.row.class, c.native_edition).map_err(|why| {
                    eprintln!("tcpip-ui: create_scan rejected {}: {why}", path.display());
                    "Cannot validate a complete 3.4 save.".to_owned()
                })?;
                // Consume each old image during comparison. The submission
                // retains one bounded image per save, never two entire rosters.
                if let Some(prior) = &mut state.images {
                    match prior.remove(&path) {
                        Some(old) if old == bytes => {}
                        None if published
                            && !addition
                            && index == 0
                            && c.native_edition
                                .is_some_and(|ed| crate::warlock_writer::check_edition_class(ed, c.row.class).is_ok()) =>
                        {
                            // The writer also verifies name, contents and exact path.
                            addition = true;
                        }
                        _ => return Err(CHANGED.into()),
                    }
                }
                images.insert(path, bytes);
                rows.push(c);
            }
            if files != pinned_names(&root.pin)? {
                return Err(CHANGED.into());
            }
        }
        for root in &self.roots {
            root.check(&self.roots[0].pin)?;
        }
        self.check_cwd()?;
        if callback {
            state.passes += 1;
            if state.passes > 3 {
                return Err(CHANGED.into());
            }
        }
        if published != addition || state.images.is_some_and(|prior| !prior.is_empty()) {
            return Err(CHANGED.into());
        }
        state.images = Some(images);
        self.history.set(Some(state));
        // Keep configured precedence and stable filename order within a name.
        rows.sort_by_cached_key(|c| c.row.name.to_lowercase());
        Ok(rows)
    }
}

fn native_validator() -> Result<Validate> {
    match Roster::current() {
        Roster::Native(validate) => Ok(validate),
        Roster::Classic => Err("Creation requires offline TCP/IP with 3.4 rules.".into()),
    }
}

impl Root {
    fn check(&self, primary: &platform::Pin) -> Result<()> {
        let current = platform::pin(&self.path, self.pin.dir.is_none(), Some(primary)).map_err(io_error)?;
        if current.key != self.pin.key {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

fn pinned_names(pin: &platform::Pin) -> Result<Vec<PathBuf>> {
    #[cfg(target_os = "macos")]
    {
        platform::names(pin).map_err(io_error)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let dir = pin.dir.as_deref().ok_or(UNSAFE)?;
        candidates(dir)
    }
}

fn pinned_image(pin: &platform::Pin, leaf: &Path) -> Result<Vec<u8>> {
    #[cfg(target_os = "macos")]
    {
        read_bounded(platform::open_leaf(pin, leaf).map_err(io_error)?)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let dir = pin.dir.as_deref().ok_or(UNSAFE)?;
        read_image(&dir.join(leaf))
    }
}

fn candidates(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let meta = entry.metadata().map_err(io_error)?;
        if is_link(&meta) {
            return Err(UNSAFE.into());
        }
        let leaf = PathBuf::from(entry.file_name());
        let name = leaf.to_str().ok_or(UNSAFE)?;
        if name.ends_with(['.', ' ']) {
            return Err(UNSAFE.into());
        }
        if leaf.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("d2s")) {
            if !meta.is_file() {
                return Err(UNSAFE.into());
            }
            files.push(leaf);
        }
    }
    files.sort();
    Ok(files)
}

pub(in crate::realm_ui) fn read_selected(path: &Path) -> Result<Vec<u8>> {
    if !path.parent().is_some_and(super::plain_directory) {
        return Err(UNSAFE.into());
    }
    read_bounded(open_file(path).map_err(io_error)?)
}

// The parent was checked by the listing or selection. Open the final
// component without following a substituted link on supported platforms.
pub(in crate::realm_ui) fn open_file(path: &Path) -> io::Result<File> {
    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
    let file = platform::file(path)?;
    // Creation is unavailable on other targets. Preserve ordinary selection
    // there without requiring creation support or enabling publication.
    #[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos")))]
    let file = {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() || is_link(&meta) {
            return Err(io::Error::other(UNSAFE));
        }
        File::open(path)?
    };
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(io::Error::other(UNSAFE));
    }
    Ok(file)
}

fn read_image(path: &Path) -> Result<Vec<u8>> {
    read_bounded(platform::file(path).map_err(io_error)?)
}

fn read_bounded(file: File) -> Result<Vec<u8>> {
    let meta = file.metadata().map_err(io_error)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(UNSAFE.into());
    }
    let size = meta.len();
    if size >= u64::from(d2_gs::open_game::D2R_UPLOAD_LIMIT) {
        return Err("A local save exceeds the upload limit.".into());
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(size + 1).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 != size {
        return Err("The local save changed while being read. Refresh the roster.".into());
    }
    Ok(bytes)
}

fn check_path(path: &Path) -> Result<()> {
    d2r_client_core::save_path::ordinary(path).then_some(()).ok_or_else(|| UNSAFE.into())
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    const SHARE_WRITE: u32 = 2;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;

    pub(super) struct Pin {
        pub(super) dir: Option<PathBuf>,
        pub(super) key: (bool, PathBuf),
        _guards: Vec<File>,
    }

    pub(super) fn pin(path: &Path, optional: bool, primary: Option<&Pin>) -> io::Result<Pin> {
        let mut guards = Vec::new();
        // The first root is the only destination. It can also be an ancestor
        // of a secondary root. Every pin must allow FileRenameInfo to add the
        // new entry there, while still denying delete sharing everywhere.
        // An absent primary must not confer destination sharing on the CWD.
        let destination = primary.map_or(Some(path), |pin| pin.dir.as_deref());
        for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let opened = OpenOptions::new()
                .read(true)
                .share_mode(if Some(part) == destination {
                    SHARE_READ | SHARE_WRITE
                } else {
                    SHARE_READ
                })
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .open(part);
            let handle = match opened {
                Err(e) if optional && part == path && e.kind() == io::ErrorKind::NotFound => {
                    // A dangling junction must not count as an absent leaf.
                    match fs::symlink_metadata(part) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                        Ok(_) => return Err(io::Error::other(UNSAFE)),
                    }
                    let parent = part.parent().ok_or_else(|| io::Error::other(UNSAFE))?;
                    return Ok(Pin {
                        dir: None,
                        key: (false, fs::canonicalize(parent)?),
                        _guards: guards,
                    });
                }
                other => other?,
            };
            let meta = handle.metadata()?;
            if !meta.is_dir() || is_link(&meta) {
                return Err(io::Error::other(UNSAFE));
            }
            // A differently spelled path can reach the same directory. Check
            // its identity only after opening the component without following
            // links. The original pin already protects it for the whole scan.
            if let Some(first) = primary
                && destination.is_some_and(|dest| !dest.starts_with(part))
                && fs::canonicalize(part)? == first.key.1
            {
                continue;
            }
            guards.push(handle);
        }
        Ok(Pin {
            dir: Some(path.to_owned()),
            key: (true, fs::canonicalize(path)?),
            _guards: guards,
        })
    }

    pub(super) fn create_primary(root: &Root) -> io::Result<Pin> {
        // The missing-leaf pin still denies replacement of every ancestor.
        fs::create_dir(&root.path)?;
        pin(&root.path, false, None)
    }

    pub(super) fn file(path: &Path) -> io::Result<File> {
        // Keep default sharing: the publisher still owns its read/write/delete
        // handle during the third refresh.
        OpenOptions::new()
            .read(true)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(path)
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod platform {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    const NOFOLLOW: i32 = 0o400000;
    const DIRECTORY: i32 = 0o200000;
    const NONBLOCK: i32 = 0o4000;

    pub(super) struct Pin {
        pub(super) dir: Option<PathBuf>,
        pub(super) key: (bool, u64, u64),
        _guard: File,
    }

    fn descriptor(file: &File) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    pub(super) fn pin(path: &Path, optional: bool, _: Option<&Pin>) -> io::Result<Pin> {
        let mut handle = File::open("/")?;
        let mut parts = path.strip_prefix("/").map_err(io::Error::other)?.iter().peekable();
        while let Some(part) = parts.next() {
            let opened = OpenOptions::new()
                .read(true)
                .custom_flags(DIRECTORY | NOFOLLOW)
                .open(descriptor(&handle).join(part));
            handle = match opened {
                Err(e) if optional && parts.peek().is_none() && e.kind() == io::ErrorKind::NotFound => {
                    let meta = handle.metadata()?;
                    return Ok(Pin {
                        dir: None,
                        key: (false, meta.dev(), meta.ino()),
                        _guard: handle,
                    });
                }
                other => other?,
            };
        }
        pinned(handle)
    }

    pub(super) fn create_primary(root: &Root) -> io::Result<Pin> {
        use std::os::unix::fs::DirBuilderExt;

        // Create relative to the retained parent, even if a pathname moves.
        // The next scan independently reopens the configured path by identity.
        let name = match root.path.file_name().and_then(|n| n.to_str()) {
            Some(name @ (CLASSIC_DIR | NATIVE_DIR)) => name,
            _ => return Err(io::Error::other(UNSAFE)),
        };
        let leaf = descriptor(&root.pin._guard).join(name);
        fs::DirBuilder::new().mode(0o700).create(&leaf)?;
        pinned(
            OpenOptions::new()
                .read(true)
                .custom_flags(DIRECTORY | NOFOLLOW)
                .open(leaf)?,
        )
    }

    fn pinned(handle: File) -> io::Result<Pin> {
        let meta = handle.metadata()?;
        Ok(Pin {
            dir: Some(descriptor(&handle)),
            key: (true, meta.dev(), meta.ino()),
            _guard: handle,
        })
    }

    pub(super) fn file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(NOFOLLOW | NONBLOCK)
            .open(path)
    }
}

// macOS has no /proc/self/fd. Walk from `/` with openat(O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
// and list or open leaves through that directory descriptor. `/var`, `/tmp` and `/etc` are
// rewritten to `/private/...` first; every later component is still refused if it is a symlink.
#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::ffi::{CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;

    pub(super) struct Pin {
        pub(super) dir: Option<PathBuf>,
        pub(super) key: (bool, u64, u64),
        _guard: File,
    }

    fn owned(fd: i32) -> io::Result<File> {
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    }

    fn c_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| io::Error::other(UNSAFE))
    }

    fn open_root() -> io::Result<File> {
        let root = CString::new("/").unwrap();
        owned(unsafe { libc::open(root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) })
    }

    fn open_dir(parent: &File, name: &OsStr) -> io::Result<File> {
        let name = c_name(name)?;
        owned(unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })
    }

    fn identity(file: &File, present: bool) -> io::Result<(bool, u64, u64)> {
        let meta = file.metadata()?;
        if !meta.is_dir() {
            return Err(io::Error::other(UNSAFE));
        }
        Ok((present, meta.dev(), meta.ino()))
    }

    fn pinned(handle: File) -> io::Result<Pin> {
        Ok(Pin {
            dir: Some(PathBuf::from("pinned")),
            key: identity(&handle, true)?,
            _guard: handle,
        })
    }

    pub(super) fn pin(path: &Path, optional: bool, _: Option<&Pin>) -> io::Result<Pin> {
        let walked = crate::unix_fs_compat::macos_system_prefix(path);
        if !walked.is_absolute()
            || walked.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        {
            return Err(io::Error::other(UNSAFE));
        }
        let mut handle = open_root()?;
        let mut parts = walked.components().filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        }).peekable();
        while let Some(part) = parts.next() {
            handle = match open_dir(&handle, part) {
                Err(e) if optional && parts.peek().is_none() && e.kind() == io::ErrorKind::NotFound => {
                    return Ok(Pin {
                        dir: None,
                        key: identity(&handle, false)?,
                        _guard: handle,
                    });
                }
                other => other?,
            };
        }
        pinned(handle)
    }

    pub(super) fn create_primary(root: &Root) -> io::Result<Pin> {
        let name = match root.path.file_name().and_then(|n| n.to_str()) {
            Some(name @ (CLASSIC_DIR | NATIVE_DIR)) => name,
            _ => return Err(io::Error::other(UNSAFE)),
        };
        let leaf = c_name(OsStr::new(name))?;
        if unsafe { libc::mkdirat(root.pin._guard.as_raw_fd(), leaf.as_ptr(), 0o700) } != 0 {
            return Err(io::Error::last_os_error());
        }
        pinned(open_dir(&root.pin._guard, OsStr::new(name))?)
    }

    pub(super) fn file(path: &Path) -> io::Result<File> {
        let name = c_name(path.as_os_str())?;
        owned(unsafe { libc::open(name.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC) })
    }

    fn one_component(leaf: &Path) -> io::Result<CString> {
        let name = leaf.as_os_str();
        let bytes = name.as_bytes();
        if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
            return Err(io::Error::other(UNSAFE));
        }
        c_name(name)
    }

    pub(super) fn open_leaf(pin: &Pin, leaf: &Path) -> io::Result<File> {
        let name = one_component(leaf)?;
        owned(unsafe {
            libc::openat(pin._guard.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        })
    }

    pub(super) fn names(pin: &Pin) -> io::Result<Vec<PathBuf>> {
        if pin.dir.is_none() {
            return Err(io::Error::other(UNSAFE));
        }
        // /proc/self/fd does not exist. F_GETPATH names the pinned vnode; refuse the
        // listing if that path no longer is this descriptor.
        let path = crate::unix_fs_compat::fd_path(&pin._guard)?;
        let opened = File::open(&path)?;
        let held = pin._guard.metadata()?;
        let current = opened.metadata()?;
        if (held.dev(), held.ino()) != (current.dev(), current.ino()) {
            return Err(io::Error::other(UNSAFE));
        }
        super::candidates(&path).map_err(|error| io::Error::other(error))
    }
}

#[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos")))]
mod platform {
    use super::*;

    pub(super) struct Pin {
        pub(super) dir: Option<PathBuf>,
        pub(super) key: (),
    }
    pub(super) fn pin(_: &Path, _: bool, _: Option<&Pin>) -> io::Result<Pin> {
        Err(io::Error::other(UNSAFE))
    }
    pub(super) fn create_primary(_: &Root) -> io::Result<Pin> {
        Err(io::Error::other(UNSAFE))
    }
    pub(super) fn file(_: &Path) -> io::Result<File> {
        Err(io::Error::other(UNSAFE))
    }
}

#[cfg(all(test, any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos")))]
mod tests {
    use super::*;
    use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
    use d2_save::save_header::{MAGIC, checksum};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "create-scan-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            let case = Self(dir);
            fs::create_dir(case.primary()).unwrap();
            fs::create_dir(case.0.join("cwd")).unwrap();
            case
        }

        fn primary(&self) -> PathBuf {
            self.0.join("d2r-saves")
        }
        fn second(&self) -> PathBuf {
            self.0.join("cwd").join("d2r-saves")
        }
        fn nearby(&self) -> Result<Roots> {
            Roots::open(&[self.primary(), self.second()], true, validate)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    impl Roots {
        // Compare an outstanding offer with a fresh scan of the same synthetic
        // roots without redirecting the process CWD or looking beside the binary.
        pub(in crate::realm_ui) fn with_test_snapshot(
            seeded: bool,
            check: impl FnOnce(Self, &Path, &dyn Fn() -> Self),
        ) {
            let scratch = Scratch::new();
            if seeded {
                fs::write(scratch.primary().join("prior.d2s"), native(b"Prior", 7, WARLOCK)).unwrap();
            }
            let reopen = || scratch.nearby().unwrap();
            let root = reopen();
            assert_eq!(root.read().unwrap().len(), usize::from(seeded));
            check(root, &scratch.second(), &reopen);
        }
    }

    fn validate(bytes: &[u8], name: &str, class: u8, edition: Option<u8>) -> Result<()> {
        let save = d2_save::d2r::D2rSave::parse_native(bytes, &d2_tables::TxtSaveTables::default())
            .map_err(|e| e.to_string())?;
        assert_eq!((save.class(), Some(save.game_version())), (class, edition));
        let mut expected = [0; 96];
        expected[..name.len()].copy_from_slice(name.as_bytes());
        assert_eq!(save.head.header.preview_name.as_slice(), expected.as_slice());
        Ok(())
    }

    fn seal(bytes: &mut [u8]) {
        let size = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&size.to_le_bytes());
        let sum = checksum(bytes);
        bytes[12..16].copy_from_slice(&sum.to_le_bytes());
    }

    fn native(name: &[u8], class: u8, edition: u8) -> Vec<u8> {
        let mut bytes = vec![0; 833];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&105u32.to_le_bytes());
        bytes[0x18..0x1c].copy_from_slice(&[class, 16, 30, 1]);
        bytes[0xf8] = edition;
        bytes[0x12b..0x12b + name.len()].copy_from_slice(name);
        bytes[403..413].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
        bytes[701..709].copy_from_slice(b"WS\x01\0\0\0\x50\0");
        bytes[781..785].copy_from_slice(b"\x01\x77\x34\0");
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

    #[test]
    fn internal_names_and_paths_survive_multiple_roots_and_all_three_passes() {
        let s = Scratch::new();
        fs::create_dir(s.second()).unwrap();
        let a = s.primary().join("a.D2S");
        let b = s.primary().join("z.d2s");
        let c = s.second().join("other.d2s");
        fs::write(&a, native(b"Scout", 4, CLASSIC)).unwrap();
        fs::write(&b, native(b"scout", 6, EXPANSION)).unwrap();
        fs::write(&c, native(b"Scout", 7, WARLOCK)).unwrap();
        fs::write(s.primary().join(".warlock-creating"), []).unwrap();
        fs::write(s.second().join("ghost.d2s.bak"), []).unwrap();
        let scan = Roots::open(&[s.primary(), s.primary(), s.second()], false, validate).unwrap();
        assert_eq!(scan.directory(), s.primary());
        let expected = vec![
            ("Scout".to_owned(), a),
            ("scout".to_owned(), b),
            ("Scout".to_owned(), c),
        ];
        assert_eq!(scan.refresh().unwrap(), expected);
        assert_eq!(scan.refresh().unwrap(), expected);
        let target = s.primary().join("slot.d2s");
        let name = "1234567890123\u{e9}";
        fs::write(&target, native(name.as_bytes(), 7, WARLOCK)).unwrap();
        let final_rows = scan.refresh().unwrap();
        assert_eq!(final_rows.len(), 4);
        assert_eq!(final_rows[0], (name.to_owned(), target.clone()));
        let rows = scan.read().unwrap();
        assert_eq!(rows[0].path.as_os_str(), target.as_os_str());
        assert_eq!(rows[0].native_edition, Some(WARLOCK));
    }

    #[test]
    fn split_saves_startup_prepares_only_the_two_executable_siblings() {
        let s = Scratch::new();
        fs::remove_dir(s.primary()).unwrap();
        let loose = s.0.join("Hero.d2s");
        fs::write(&loose, b"preserve").unwrap();
        prepare_folders(&s.0);
        let legacy = s.0.join("1.14d-saves");
        assert!(legacy.is_dir() && s.primary().is_dir());
        let slot = s.primary().join("Hero.d2s");
        fs::write(&slot, native(b"Hero", 7, WARLOCK)).unwrap();
        fs::write(legacy.join("Hero.d2s"), b"classic").unwrap();
        prepare_folders(&s.0);
        assert_eq!(s.nearby().unwrap().read().unwrap()[0].path, slot);
        assert_eq!(fs::read(legacy.join("Hero.d2s")).unwrap(), b"classic");
        assert_eq!(fs::read(loose).unwrap(), b"preserve");
        assert_eq!(fs::read_dir(s.0.join("cwd")).unwrap().count(), 0);
    }

    #[test]
    fn split_saves_startup_skips_occupied_leaves_and_linked_parents_independently() {
        let s = Scratch::new();
        fs::remove_dir(s.primary()).unwrap();
        let legacy = s.0.join("1.14d-saves");
        fs::write(&legacy, b"occupied").unwrap();
        prepare_folders(&s.0);
        assert_eq!(fs::read(legacy).unwrap(), b"occupied");
        assert!(s.primary().is_dir());

        let outside = s.0.join("cwd");
        let link = s.0.join("linked");
        #[cfg(windows)]
        crate::open_game::test_junction::create(&link, &outside);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        prepare_folders(&link);
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
        #[cfg(windows)]
        fs::remove_dir(link).unwrap();
    }

    #[test]
    fn first_use_waits_for_submit_and_pins_the_empty_primary_through_publication() {
        let s = Scratch::new();
        fs::remove_dir(s.primary()).unwrap();
        let dirs = [s.primary(), s.primary()];
        assert!(Roots::open(&dirs, false, validate).is_err());
        let open = || Roots::open(&dirs, true, validate).unwrap();
        assert!(open().prepare_for_publish().is_err());
        let cancelled = open();
        assert!(cancelled.read().unwrap().is_empty());
        drop(cancelled);
        let offer = open();
        let stale = open();
        assert!(stale.read().unwrap().is_empty());
        assert!(offer.read().unwrap().is_empty());
        assert!(offer.read().unwrap().is_empty());
        assert!(!s.primary().exists());

        let scan = offer.prepare_for_publish().unwrap();
        assert!(s.primary().is_dir());
        assert!(stale.prepare_for_publish().is_err());
        assert!(scan.read().unwrap().is_empty());
        #[cfg(windows)]
        let slot = {
            assert!(fs::remove_dir(s.primary()).is_err());
            crate::open_game::create_new::publish_synthetic(scan.directory(), || scan.refresh()).unwrap()
        };
        #[cfg(unix)]
        let slot = {
            assert!(scan.refresh().unwrap().is_empty());
            assert!(scan.refresh().unwrap().is_empty());
            let slot = s.primary().join("slot.d2s");
            fs::write(&slot, native(b"Hero", 7, WARLOCK)).unwrap();
            assert_eq!(scan.refresh().unwrap(), vec![("Hero".to_owned(), slot.clone())]);
            slot
        };
        let rows = scan.read().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, slot);
        drop(scan);
        assert_eq!(open().read().unwrap(), rows);
    }

    #[test]
    fn first_use_creates_only_the_primary_and_keeps_secondary_evidence() {
        let s = Scratch::new();
        fs::remove_dir(s.primary()).unwrap();
        let stale = s.nearby().unwrap();
        assert!(stale.read().unwrap().is_empty());
        fs::create_dir(s.second()).unwrap();
        assert!(stale.prepare_for_publish().is_err());
        assert!(!s.primary().exists());

        let prior = s.second().join("prior.d2s");
        fs::write(&prior, native(b"Prior", 7, WARLOCK)).unwrap();
        let stale = s.nearby().unwrap();
        let rows = stale.read().unwrap();
        assert_eq!(rows.len(), 1);
        let mut changed = fs::read(&prior).unwrap();
        changed[0x1c] ^= 1;
        seal(&mut changed);
        fs::write(&prior, &changed).unwrap();
        assert!(stale.prepare_for_publish().is_err());
        assert!(!s.primary().exists());

        let offer = s.nearby().unwrap();
        let current = offer.read().unwrap();
        let scan = offer.prepare_for_publish().unwrap();
        assert_eq!(scan.read().unwrap(), current);
        assert!(fs::read_dir(s.primary()).unwrap().next().is_none());
        assert_eq!(fs::read(&prior).unwrap(), changed);
        fs::write(&prior, native(b"Prior", 7, WARLOCK)).unwrap();
        assert!(scan.refresh().is_err());
        drop(scan);

        let other = Scratch::new();
        fs::remove_dir(other.primary()).unwrap();
        let offer = other.nearby().unwrap();
        assert!(offer.read().unwrap().is_empty());
        let scan = offer.prepare_for_publish().unwrap();
        assert_eq!(scan.directory(), other.primary());
        assert!(other.primary().is_dir());
        assert!(!other.second().exists());
    }

    #[test]
    fn first_use_rejects_missing_parents_and_racing_files_or_links() {
        let s = Scratch::new();
        let missing = s.0.join("missing");
        assert!(Roots::open(&[missing.join("d2r-saves"), s.second()], true, validate).is_err());
        assert!(!missing.exists());
        assert!(Roots::open(&[s.0.join("unexpected")], true, validate).is_err());
        fs::remove_dir(s.primary()).unwrap();
        let offer = s.nearby().unwrap();
        offer.read().unwrap();
        fs::write(s.primary(), b"occupied").unwrap();
        assert!(offer.prepare_for_publish().is_err());
        assert_eq!(fs::read(s.primary()).unwrap(), b"occupied");
        fs::remove_file(s.primary()).unwrap();

        let target = s.0.join("target");
        fs::create_dir(&target).unwrap();
        let offer = s.nearby().unwrap();
        offer.read().unwrap();
        #[cfg(windows)]
        crate::open_game::test_junction::create(&s.primary(), &target);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, s.primary()).unwrap();
        assert!(offer.prepare_for_publish().is_err());
        assert!(s.nearby().is_err());
        assert!(fs::read_dir(&target).unwrap().next().is_none());
        fs::remove_dir(&target).unwrap();
        assert!(s.nearby().is_err());
        #[cfg(windows)]
        fs::remove_dir(s.primary()).unwrap();
        #[cfg(unix)]
        fs::remove_file(s.primary()).unwrap();
    }

    #[test]
    fn only_a_stably_absent_nearby_secondary_is_optional() {
        let s = Scratch::new();
        assert!(Roots::open(&[], false, validate).is_err());
        assert!(Roots::open(&[s.primary(), s.second()], false, validate).is_err());
        assert!(Roots::open(&[s.second(), s.primary()], false, validate).is_err());
        let pending = Roots::open(&[s.second(), s.primary()], true, validate).unwrap();
        assert!(pending.read().unwrap().is_empty());
        assert!(pending.refresh().is_err());
        assert!(pending.prepare_for_publish().is_err());
        assert!(!s.second().exists());
        assert!(Roots::open(&[s.primary(), s.0.join("absent/d2r-saves")], true, validate).is_err());
        let scan = s.nearby().unwrap();
        assert!(scan.refresh().unwrap().is_empty());
        fs::create_dir(s.second()).unwrap();
        assert!(scan.refresh().is_err());
        let present = s.nearby().unwrap();
        assert!(present.refresh().unwrap().is_empty());
        #[cfg(windows)]
        {
            assert!(fs::remove_dir(s.second()).is_err(), "directory must remain pinned");
            drop(present);
        }
        fs::remove_dir(s.second()).unwrap();
        #[cfg(unix)]
        assert!(present.refresh().is_err());
        assert!(scan.refresh().is_err());
        let stable = s.nearby().unwrap();
        stable.refresh().unwrap();
        stable.refresh().unwrap();
        fs::write(s.primary().join("new.d2s"), native(b"New", 7, WARLOCK)).unwrap();
        assert_eq!(stable.refresh().unwrap().len(), 1);
    }

    #[test]
    fn invalid_identity_incomplete_body_and_unreadable_entries_abort_every_root() {
        let s = Scratch::new();
        fs::create_dir(s.second()).unwrap();
        fs::write(s.primary().join("valid.d2s"), native(b"Hero", 7, WARLOCK)).unwrap();
        let path = s.second().join("other.d2s");
        let mut short = native(b"Hero", 7, WARLOCK);
        short.pop();
        seal(&mut short);
        assert!(super::super::native_row(&short).is_some());
        for bad in [
            native(b"Hero", 7, EXPANSION),
            native(b"Hero", 8, WARLOCK),
            native(b"Hero", 0, 4),
            native(b"Hero\0Hidden", 7, WARLOCK),
            native(b"Hero\n", 7, WARLOCK),
            native(b"\xff", 7, WARLOCK),
            native("12345678901234\u{e9}".as_bytes(), 7, WARLOCK),
            short,
            vec![0; d2_gs::open_game::D2R_UPLOAD_LIMIT as usize],
        ] {
            fs::write(&path, bad).unwrap();
            assert!(s.nearby().unwrap().refresh().is_err());
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(s.nearby().unwrap().refresh().is_err());
    }

    #[test]
    fn replacement_new_duplicate_and_unexpected_publication_invalidate_the_scan() {
        let s = Scratch::new();
        fs::create_dir(s.second()).unwrap();
        let path = s.second().join("existing.d2s");
        let bytes = native(b"Hero", 7, WARLOCK);
        fs::write(&path, &bytes).unwrap();
        let scan = s.nearby().unwrap();
        scan.refresh().unwrap();
        let mut different = bytes.clone();
        // Change just the creation timestamp. The listed name, class, level,
        // progression and filename remain unchanged.
        different[0x1c] ^= 1;
        seal(&mut different);
        fs::write(&path, &different).unwrap();
        assert!(scan.refresh().is_err());
        fs::write(&path, &bytes).unwrap();
        assert!(scan.read().is_err());
        let early = s.nearby().unwrap();
        early.refresh().unwrap();
        fs::write(s.primary().join("duplicate.d2s"), &bytes).unwrap();
        assert!(early.refresh().is_err());
        let late = s.nearby().unwrap();
        late.refresh().unwrap();
        late.refresh().unwrap();
        fs::write(s.second().join("new.d2s"), native(b"New", 7, WARLOCK)).unwrap();
        assert!(late.refresh().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn pinned_primary_allows_publication_with_nested_and_duplicate_roots() {
        use crate::open_game::create_new::publish_synthetic;
        use std::os::windows::fs::OpenOptionsExt;

        const ADD_FILE: u32 = 2;
        const DELETE: u32 = 0x0001_0000;
        let probe = |path: &Path, access| {
            OpenOptions::new()
                .read(true)
                .access_mode(access)
                .custom_flags(0x0200_0000 | 0x0020_0000)
                .open(path)
                .map(drop)
        };
        let s = Scratch::new();
        let primary = s.primary();
        let nested = primary.join("d2r-saves");
        let secondary = s.second();
        fs::create_dir(&nested).unwrap();
        let mut dirs = vec![primary.clone(), primary.clone(), nested.clone(), secondary.clone()];
        // On a case-sensitive directory this could be another physical root.
        let alias = s.0.join("D2R-SAVES");
        if fs::canonicalize(&alias).ok() == Some(fs::canonicalize(&primary).unwrap()) {
            dirs.push(alias.join("d2r-saves"));
            dirs.push(alias);
        }

        // A failed refresh must release partial guards before the repair.
        assert!(Roots::open(&dirs, false, validate).is_err());
        probe(&primary, DELETE).unwrap();
        fs::create_dir(&secondary).unwrap();
        let scan = Roots::open(&dirs, false, validate).unwrap();
        assert!(scan.read().unwrap().is_empty());
        probe(&primary, ADD_FILE).unwrap();
        for path in [&s.0, &secondary, &nested] {
            assert_eq!(probe(path, ADD_FILE).unwrap_err().raw_os_error(), Some(32));
        }
        for path in [&s.0, &primary, &secondary, &nested] {
            assert_eq!(probe(path, DELETE).unwrap_err().raw_os_error(), Some(32));
        }
        let slot = publish_synthetic(scan.directory(), || scan.refresh()).unwrap();
        let listed = scan.read().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, slot);
        assert_eq!(listed[0].row.name, "Hero");
        assert_eq!(slot.parent(), Some(primary.as_path()));
        let original = fs::read(&slot).unwrap();
        drop(scan);

        let fresh = Roots::open(&dirs, false, validate).unwrap();
        assert_eq!(fresh.read().unwrap(), listed);
        assert!(publish_synthetic(fresh.directory(), || fresh.refresh()).is_err());
        assert_eq!(fs::read(&slot).unwrap(), original);
        drop(fresh);
        probe(&primary, DELETE).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn denied_secondary_read_is_sticky_but_the_publishers_handle_is_compatible() {
        use std::os::windows::fs::OpenOptionsExt;
        let s = Scratch::new();
        fs::create_dir(s.second()).unwrap();
        let other = s.second().join("other.d2s");
        fs::write(&other, native(b"Other", 0, CLASSIC)).unwrap();
        let scan = s.nearby().unwrap();
        scan.refresh().unwrap();
        let locked = OpenOptions::new().read(true).share_mode(0).open(&other).unwrap();
        let error = scan.refresh().unwrap_err();
        assert!(!error.contains("other.d2s"));
        drop(locked);
        assert!(scan.read().is_err());

        let scan = s.nearby().unwrap();
        scan.refresh().unwrap();
        scan.refresh().unwrap();
        let published = s.primary().join("slot.d2s");
        fs::write(&published, native(b"Hero", 7, WARLOCK)).unwrap();
        let _held = OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(0xc001_0000)
            .share_mode(1)
            .open(&published)
            .unwrap();
        assert_eq!(scan.refresh().unwrap().len(), 2);
    }

    #[test]
    fn unsafe_roots_ancestors_and_dangling_links_cannot_be_optional() {
        let s = Scratch::new();
        for bad in [
            PathBuf::from("d2r-saves"),
            s.0.join("cwd/../d2r-saves"),
            s.0.join("NUL/d2r-saves"),
        ] {
            assert!(check_path(&bad).is_err());
        }
        let target = s.0.join("target");
        fs::create_dir(&target).unwrap();
        #[cfg(windows)]
        crate::open_game::test_junction::create(&s.second(), &target);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, s.second()).unwrap();
        assert!(s.nearby().is_err());
        let nested = s.second().join("d2r-saves");
        assert!(Roots::open(&[s.primary(), nested], true, validate).is_err());
        fs::remove_dir(&target).unwrap();
        assert!(s.nearby().is_err());
        #[cfg(windows)]
        fs::remove_dir(s.second()).unwrap();
        #[cfg(unix)]
        fs::remove_file(s.second()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, s.primary().join("dangling.d2s")).unwrap();
            assert!(s.nearby().unwrap().refresh().is_err());
        }
    }

    fn foreign_header(version: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(16);
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes
    }

    fn shared_stash_header(save_version: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(16);
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&save_version.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes
    }

    #[test]
    fn foreign_save_classifies_versions_shared_stash_and_malformed_headers_for_both_profiles() {
        use d2_save::d2r::{EXTENDED_VERSION, OFFLINE_EXTENDED_VERSION};
        let vanilla_ver = crate::ruleset::D2R_SAVE_VERSION;

        for (profile, active, inactive) in [
            (DataProfile::D2r34Vanilla, vanilla_ver, EXTENDED_VERSION),
            (DataProfile::D2r34Extended, EXTENDED_VERSION, vanilla_ver),
        ] {
            assert_eq!(foreign_save(&foreign_header(active), profile), None);
            assert_eq!(foreign_save(&foreign_header(inactive), profile), Some(ForeignSave::Version(inactive)));
            assert_eq!(
                foreign_save(&foreign_header(OFFLINE_EXTENDED_VERSION), profile),
                Some(ForeignSave::Version(OFFLINE_EXTENDED_VERSION))
            );
            assert_eq!(foreign_save(&foreign_header(106), profile), Some(ForeignSave::Version(106)));
            assert_eq!(foreign_save(&foreign_header(96), profile), Some(ForeignSave::Version(96)));
            assert_eq!(foreign_save(&foreign_header(104), profile), Some(ForeignSave::Version(104)));
            assert_eq!(foreign_save(&foreign_header(71), profile), Some(ForeignSave::Version(71)));
            assert_eq!(
                foreign_save(&shared_stash_header(vanilla_ver), profile),
                Some(ForeignSave::SharedStash)
            );
            assert_eq!(
                foreign_save(&shared_stash_header(EXTENDED_VERSION), profile),
                Some(ForeignSave::SharedStash)
            );
            assert_eq!(foreign_save(b"not-a-save", profile), None);
            assert_eq!(foreign_save(&MAGIC, profile), None);
            assert_eq!(foreign_save(&[0x55, 0xaa, 0x55, 0xaa, 0x69, 0x00, 0x00], profile), None);
            assert_eq!(foreign_save(&[], profile), None);
        }
        assert_eq!(foreign_save(&native(b"Hero", 7, WARLOCK), DataProfile::D2r34Vanilla), None);
        assert_eq!(
            foreign_save(&native(b"Hero", 7, WARLOCK), DataProfile::D2r34Extended),
            Some(ForeignSave::Version(vanilla_ver))
        );
    }

    #[test]
    fn foreign_versions_and_misnamed_shared_stash_do_not_block_roster_scan() {
        use d2_save::d2r::{EXTENDED_VERSION, OFFLINE_EXTENDED_VERSION};
        let s = Scratch::new();
        fs::create_dir(s.second()).unwrap();
        let valid = s.primary().join("valid.d2s");
        fs::write(&valid, native(b"Hero", 7, WARLOCK)).unwrap();
        fs::write(s.primary().join("offline_ext.d2s"), foreign_header(OFFLINE_EXTENDED_VERSION)).unwrap();
        fs::write(s.primary().join("extended.d2s"), foreign_header(EXTENDED_VERSION)).unwrap();
        fs::write(s.primary().join("future.d2s"), foreign_header(106)).unwrap();
        fs::write(s.primary().join("classic.d2s"), foreign_header(96)).unwrap();
        fs::write(s.second().join("older_d2r.d2s"), foreign_header(104)).unwrap();
        fs::write(
            s.second().join("stash.d2s"),
            shared_stash_header(crate::ruleset::D2R_SAVE_VERSION),
        )
        .unwrap();

        let scan = s.nearby().unwrap();
        let rows = scan.read().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].row.name, "Hero");
        assert_eq!(rows[0].path, valid);

        let expected = vec![("Hero".to_owned(), valid.clone())];
        assert_eq!(scan.refresh().unwrap(), expected);
        assert_eq!(scan.refresh().unwrap(), expected);

        let created = s.primary().join("created.d2s");
        fs::write(&created, native(b"Created", 7, WARLOCK)).unwrap();
        assert_eq!(
            scan.refresh().unwrap(),
            vec![("Created".to_owned(), created), ("Hero".to_owned(), valid)]
        );
    }

    #[test]
    fn bad_magic_and_truncated_saves_still_abort_roster_scan() {
        let s = Scratch::new();
        fs::create_dir(s.second()).unwrap();
        fs::write(s.primary().join("valid.d2s"), native(b"Hero", 7, WARLOCK)).unwrap();
        let corrupt = s.second().join("corrupt.d2s");
        for bad in [
            b"not-a-save".as_slice(),
            &MAGIC,
            &[0x55, 0xaa, 0x55, 0xaa, 0x69, 0x00, 0x00],
            b"",
        ] {
            fs::write(&corrupt, bad).unwrap();
            assert!(s.nearby().unwrap().refresh().is_err());
            assert!(s.nearby().unwrap().read().is_err());
        }
    }
}
