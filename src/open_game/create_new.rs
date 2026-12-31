//! Atomic publication of one initialized native starter in an existing, dedicated
//! offline directory. Only the idle roster worker should call this. Keep its
//! generation until the final refresh succeeds. Never pass a cached row list.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use crate::warlock_writer::{Request, Writer, check_new_name, supports_profile};
use d2_gs::d2r::Profile;
use d2_gs::open_game::D2R_UPLOAD_LIMIT;
use d2_save::d2r::game_version;

type Result<T> = std::result::Result<T, String>;
type Rows = Vec<(String, PathBuf)>;

/// Supply a fresh (internal name, absolute save path) scan of all roster roots
/// on each call. Fail the scan on an unavailable root or stale selection.
/// A failure after publication leaves the complete save alone. Refresh on error
/// before permitting another submission.
pub(crate) fn warlock(
    directory: &Path,
    writer: &Writer,
    request: Request<'_>,
    refresh: impl FnMut() -> Result<Rows>,
) -> Result<PathBuf> {
    native_character(directory, writer, 7, game_version::WARLOCK, request, refresh)
}

fn check_edition_and_class(edition: u8, class: u8) -> Result<()> {
    crate::warlock_writer::check_edition_class(edition, class)?;
    if !crate::ruleset::edition_available(edition) {
        return Err(crate::ruleset::ROTW_UNAVAILABLE.into());
    }
    Ok(())
}

pub(crate) fn native_character(
    directory: &Path,
    writer: &Writer,
    class: u8,
    edition: u8,
    request: Request<'_>,
    refresh: impl FnMut() -> Result<Rows>,
) -> Result<PathBuf> {
    if !crate::ruleset::d2r() || d2r_assets::gamefiles::active().is_none() {
        return Err("Character creation requires offline TCP/IP with 3.4 rules and installed game data.".into());
    }
    check_edition_and_class(edition, class)?;
    crate::ruleset::bind_installed_profile()?;
    let profile = crate::ruleset::d2r_profile();
    if writer.profile() != profile {
        return Err("Starter data does not match the installed profile.".into());
    }
    create(
        directory,
        profile,
        request,
        refresh,
        |occupied| writer.encode_for_edition(class, edition, request, occupied),
        |bytes, name| {
            writer.verify_for_edition(class, edition, request, bytes)?;
            super::validate_upload(bytes, name, class, Some(edition))
        },
    )
}

fn publish_served(
    directory: &Path,
    profile: Profile,
    class: u8,
    edition: u8,
    request: Request<'_>,
    refresh: impl FnMut() -> Result<Rows>,
    serve: impl FnOnce(&str) -> Result<Vec<u8>>,
    validate: impl Fn(&[u8], &str) -> Result<()>,
) -> Result<PathBuf> {
    check_edition_and_class(edition, class)?;
    if !profile.data_profile().is_extended() {
        return Err("Starter data does not match the installed profile.".into());
    }
    create(
        directory,
        profile,
        request,
        refresh,
        |_| serve(check_new_name(request.name, &[])?),
        validate,
    )
}

/// Publishes a starter the warm server built from the mod tables for any available edition after the usual native checks.
pub(crate) fn served_character(
    directory: &Path,
    class: u8,
    edition: u8,
    request: Request<'_>,
    refresh: impl FnMut() -> Result<Rows>,
    serve: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> Result<PathBuf> {
    if !crate::ruleset::d2r() || d2r_assets::gamefiles::active().is_none() {
        return Err("Character creation requires offline TCP/IP with 3.4 rules and installed game data.".into());
    }
    check_edition_and_class(edition, class)?;
    crate::ruleset::bind_installed_profile()?;
    let profile = crate::ruleset::d2r_profile();
    publish_served(
        directory,
        profile,
        class,
        edition,
        request,
        refresh,
        serve,
        |bytes, name| super::validate_upload(bytes, name, class, Some(edition)),
    )
}

fn io_error(e: io::Error) -> String {
    e.to_string()
}

fn legal_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with(['.', ' '])
        || part.chars().any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
    {
        return false;
    }
    let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(*prefix).is_some_and(|tail| {
                matches!(
                    tail,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{b9}" | "\u{b2}" | "\u{b3}"
                )
            })
        })
}

fn check_directory(directory: &Path) -> Result<()> {
    let bad = "Choose an existing, absolute local d2r-saves directory.";
    let text = directory.to_str().ok_or(bad)?;
    #[cfg(windows)]
    let relative = {
        let bytes = text.as_bytes();
        if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || !matches!(bytes[2], b'\\' | b'/')
        {
            return Err(bad.into());
        }
        &text[3..]
    };
    #[cfg(not(windows))]
    let relative = text.strip_prefix('/').ok_or(bad)?;
    if !directory.is_absolute()
        || directory.file_name() != Some(std::ffi::OsStr::new("d2r-saves"))
        || !relative.split(['/', '\\']).all(legal_component)
    {
        return Err(bad.into());
    }
    #[cfg(not(windows))]
    if relative.contains('\\') {
        return Err(bad.into());
    }
    Ok(())
}

// Use a fresh opaque slot. Neither the file nor the directory reservation
// contains any part of the display name. Refuse collisions without retrying.
fn leaf(request: Request<'_>) -> String {
    format!("warlock-{:08x}-{:08x}.d2s", request.created, request.item_seed)
}

const PENDING: &str = ".warlock-creating";

// Reserve both the generated filename and conventional imported-save spelling,
// including the entire .bak/.tmp family, directories and dangling links.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Before,
    Staged,
    Published,
}

#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
fn read_entry_names(directory: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(directory)? {
        let filename = entry?.file_name();
        let raw = filename.to_str().ok_or_else(|| io::Error::other("Unreadable save directory entry."))?;
        names.push(raw.to_owned());
    }
    Ok(names)
}

#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
fn check_entries(directory: &platform::Directory, name: &str, file: &str, phase: Phase) -> Result<()> {
    let conventional = format!("{}.d2s", name.to_lowercase());
    let published = phase == Phase::Published;
    let mut found = false;
    // Windows and macOS stage a named exclusive file. Linux keeps the staged
    // bytes in an anonymous O_TMPFILE inode, so that name is not visible yet.
    for raw in directory.entry_names().map_err(io_error)? {
        if published && raw == file {
            found = true;
            continue;
        }
        let folded = raw.trim_end_matches(['.', ' ']).to_lowercase();
        let staged_here = cfg!(any(windows, target_os = "macos")) && phase == Phase::Staged && raw == PENDING;
        if !published && folded == PENDING && !staged_here {
            return Err("A starter creation is already pending.".into());
        }
        if [file, &conventional].into_iter().any(|stem| {
            folded
                .strip_prefix(stem)
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('.'))
        }) {
            return Err("A save or recovery file already occupies this name.".into());
        }
    }
    if published && !found {
        return Err("Published save disappeared.".into());
    }
    Ok(())
}

fn read_back(file: &mut File, expected: &[u8], validate: &impl Fn(&[u8]) -> Result<()>) -> Result<()> {
    let meta = file.metadata().map_err(io_error)?;
    if !meta.is_file() || super::linked(&meta) || meta.len() != expected.len() as u64 {
        return Err("Unexpected save file or size.".into());
    }
    file.rewind().map_err(io_error)?;
    let mut actual = Vec::with_capacity(expected.len());
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut actual)
        .map_err(io_error)?;
    if actual != expected {
        return Err("The save changed during creation.".into());
    }
    validate(&actual)
}

#[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos")))]
fn create(
    _: &Path,
    _: Profile,
    _: Request<'_>,
    _: impl FnMut() -> Result<Rows>,
    _: impl FnOnce(&[&str]) -> Result<Vec<u8>>,
    _: impl Fn(&[u8], &str) -> Result<()>,
) -> Result<PathBuf> {
    Err("Exclusive save publication is unavailable on this platform.".into())
}

#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
fn create(
    directory: &Path,
    profile: Profile,
    request: Request<'_>,
    mut refresh: impl FnMut() -> Result<Rows>,
    encode: impl FnOnce(&[&str]) -> Result<Vec<u8>>,
    validate: impl Fn(&[u8], &str) -> Result<()>,
) -> Result<PathBuf> {
    if !supports_profile(profile) {
        return Err("Unsupported Warlock starter profile.".into());
    }
    let name = check_new_name(request.name, &[])?;
    if !legal_component(name) || request.created == 0 || request.item_seed == 0 {
        return Err("Invalid starter identity.".into());
    }
    check_directory(directory)?;
    let file = leaf(request);
    let path = directory.join(&file);
    let dir = platform::Directory::pin(directory).map_err(io_error)?;
    dir.check(&path).map_err(io_error)?;
    check_entries(&dir, name, &file, Phase::Before)?;
    // Serialize creators in this directory before consulting the live roster.
    let mut stage = dir.stage().map_err(io_error)?;
    let rows = refresh()?;
    let occupied: Vec<_> = rows.iter().map(|(n, _)| n.as_str()).collect();
    check_new_name(request.name, &occupied)?;
    let bytes = encode(&occupied)?;
    if bytes.is_empty() || bytes.len() >= D2R_UPLOAD_LIMIT as usize {
        return Err("Invalid starter length.".into());
    }
    let verify = |image: &[u8]| validate(image, name);
    verify(&bytes)?;
    stage.file.write_all(&bytes).map_err(io_error)?;
    stage.file.sync_all().map_err(io_error)?;
    read_back(&mut stage.file, &bytes, &verify)?;

    // Refresh external character names after staging. Publication itself must
    // refuse an existing destination even if a competitor wins after this scan.
    let rows = refresh()?;
    let occupied: Vec<_> = rows.iter().map(|(n, _)| n.as_str()).collect();
    check_new_name(request.name, &occupied)?;
    dir.check(&path).map_err(io_error)?;
    check_entries(&dir, name, &file, Phase::Staged)?;
    stage.publish(&dir, &file).map_err(io_error)?;

    let confirm_file = || -> Result<()> {
        dir.check(&path).map_err(io_error)?;
        check_entries(&dir, name, &file, Phase::Published)?;
        let mut saved = stage.reopen(&dir, &file).map_err(io_error)?;
        read_back(&mut saved, &bytes, &verify)
    };
    let mut confirm = || -> Result<()> {
        confirm_file()?;
        let rows = refresh()?;
        let folded = name.to_lowercase();
        let mut matches = rows.iter().filter(|(other, _)| other.to_lowercase() == folded);
        if !matches
            .next()
            .is_some_and(|(other, listed)| other == name && listed.as_os_str() == path.as_os_str())
            || matches.next().is_some()
        {
            return Err("The roster did not confirm the new character.".into());
        }
        confirm_file()
    };
    confirm().map_err(|why| format!("Save already published. Refresh the roster before retrying. {why}"))?;
    Ok(path)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};

    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const DELETE: u32 = 0x0001_0000;
    const SHARE_READ: u32 = 1;
    const SHARE_WRITE: u32 = 2;
    const GENERIC_READ_WRITE: u32 = 0xc000_0000;
    const FILE_RENAME_INFO: i32 = 3;
    const FILE_DISPOSITION_INFO: i32 = 4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(handle: *mut c_void, class: i32, info: *const c_void, size: u32) -> i32;
    }

    #[repr(C)]
    struct Rename {
        flags: u32,
        root: *mut c_void,
        bytes: u32,
        name: [u16; 260],
    }

    pub(super) struct Directory {
        pub(super) root: PathBuf,
        _guards: Vec<File>,
    }

    impl Directory {
        pub(super) fn pin(path: &Path) -> io::Result<Self> {
            // The absolute FileRenameInfo target requires write sharing on
            // its parent. Deny delete everywhere and keep ancestors read-only.
            let parts: Vec<_> = path.ancestors().collect();
            let mut guards = Vec::new();
            for ancestor in parts.into_iter().rev() {
                let handle = OpenOptions::new()
                    .read(true)
                    .share_mode(if ancestor == path {
                        SHARE_READ | SHARE_WRITE
                    } else {
                        SHARE_READ
                    })
                    .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                    .open(ancestor)?;
                let meta = handle.metadata()?;
                if !meta.is_dir() || super::super::linked(&meta) {
                    return Err(io::Error::other("Unsafe save directory."));
                }
                guards.push(handle);
            }
            Ok(Self {
                root: path.to_owned(),
                _guards: guards,
            })
        }

        pub(super) fn check(&self, path: &Path) -> io::Result<()> {
            super::super::guard_save_path(path).map(drop)
        }

        pub(super) fn entry_names(&self) -> io::Result<Vec<String>> {
            read_entry_names(&self.root)
        }

        pub(super) fn stage(&self) -> io::Result<Stage> {
            let path = self.root.join(PENDING);
            if self.root.as_os_str().encode_wide().count() + 1 + "warlock-00000000-00000000.d2s".len() >= 260 {
                return Err(io::Error::other("Save path too long."));
            }
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .access_mode(GENERIC_READ_WRITE | DELETE)
                .share_mode(SHARE_READ)
                .custom_flags(OPEN_REPARSE_POINT)
                .open(path)?;
            Ok(Stage { file, published: false })
        }
    }

    pub(super) struct Stage {
        pub(super) file: File,
        published: bool,
    }

    impl Stage {
        pub(super) fn publish(&mut self, dir: &Directory, leaf: &str) -> io::Result<()> {
            let target = dir.root.join(leaf);
            let name: Vec<_> = target
                .as_os_str()
                .encode_wide()
                .map(|u| if u == 47 { 92 } else { u })
                .collect();
            let mut info = Rename {
                flags: 0,
                root: std::ptr::null_mut(),
                bytes: (name.len() * 2) as u32,
                name: [0; 260],
            };
            if name.len() >= info.name.len() {
                return Err(io::Error::other("Save path too long."));
            }
            info.name[..name.len()].copy_from_slice(&name);
            // SAFETY: the live exclusive source handle has DELETE access. The
            // C-layout buffer holds the complete absolute UTF-16 destination.
            // Zero flags prohibit replacement, including a racing destination.
            if unsafe {
                SetFileInformationByHandle(
                    self.file.as_raw_handle(),
                    FILE_RENAME_INFO,
                    (&raw const info).cast(),
                    size_of::<Rename>() as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            self.published = true;
            Ok(())
        }

        pub(super) fn reopen(&self, dir: &Directory, leaf: &str) -> io::Result<File> {
            // Keep the original handle open. Its sharing mode prevents a swap.
            OpenOptions::new()
                .read(true)
                .custom_flags(OPEN_REPARSE_POINT)
                .open(dir.root.join(leaf))
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            if !self.published {
                let delete: u8 = 1;
                // SAFETY: only the newly created temporary handle can reach this
                // branch. Never remove by pathname, even if cleanup fails.
                unsafe {
                    SetFileInformationByHandle(
                        self.file.as_raw_handle(),
                        FILE_DISPOSITION_INFO,
                        (&raw const delete).cast(),
                        size_of::<u8>() as u32,
                    );
                }
            }
        }
    }
}

// Linux x86-64 hosts can run the same synthetic CPU controls. Require an
// anonymous inode and descriptor-relative, exclusive publication. Fail closed
// on filesystems without O_TMPFILE or when procfs is unavailable.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod platform {
    use super::*;
    use std::ffi::{CString, c_char};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    const NOFOLLOW: i32 = 0o400000;
    const DIRECTORY: i32 = 0o200000;
    const TMPFILE: i32 = 0o20200000;
    const NONBLOCK: i32 = 0o4000;
    const AT_FDCWD: i32 = -100;
    const AT_SYMLINK_FOLLOW: i32 = 0x400;

    unsafe extern "C" {
        fn linkat(from: i32, old: *const c_char, to: i32, new: *const c_char, flags: i32) -> i32;
    }

    fn descriptor(file: &File) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    fn same(a: &File, b: &File) -> io::Result<()> {
        let a = a.metadata()?;
        let b = b.metadata()?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(io::Error::other("Save location changed."));
        }
        Ok(())
    }

    pub(super) struct Directory {
        pub(super) root: PathBuf,
        handle: File,
    }

    impl Directory {
        pub(super) fn pin(path: &Path) -> io::Result<Self> {
            let mut handle = File::open("/")?;
            for component in path.strip_prefix("/").map_err(io::Error::other)?.iter() {
                handle = OpenOptions::new()
                    .read(true)
                    .custom_flags(DIRECTORY | NOFOLLOW)
                    .open(descriptor(&handle).join(component))?;
            }
            Ok(Self {
                root: descriptor(&handle),
                handle,
            })
        }

        pub(super) fn check(&self, path: &Path) -> io::Result<()> {
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("Missing save directory."))?;
            same(&self.handle, &Self::pin(parent)?.handle)
        }

        pub(super) fn entry_names(&self) -> io::Result<Vec<String>> {
            read_entry_names(&self.root)
        }

        pub(super) fn stage(&self) -> io::Result<Stage> {
            self.handle.try_lock().map_err(io::Error::other)?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .mode(0o600)
                .custom_flags(TMPFILE)
                .open(&self.root)?;
            Ok(Stage { file })
        }
    }

    pub(super) struct Stage {
        pub(super) file: File,
    }

    impl Stage {
        pub(super) fn publish(&mut self, dir: &Directory, leaf: &str) -> io::Result<()> {
            let old = CString::new(descriptor(&self.file).as_os_str().as_encoded_bytes())?;
            let new = CString::new(leaf)?;
            // SAFETY: both descriptors and terminated strings stay live. The
            // only followed symlink is our own anonymous source descriptor.
            if unsafe {
                linkat(
                    AT_FDCWD,
                    old.as_ptr(),
                    dir.handle.as_raw_fd(),
                    new.as_ptr(),
                    AT_SYMLINK_FOLLOW,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub(super) fn reopen(&self, dir: &Directory, leaf: &str) -> io::Result<File> {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(NOFOLLOW | NONBLOCK)
                .open(dir.root.join(leaf))?;
            same(&self.file, &file)?;
            dir.handle.sync_all()?;
            Ok(file)
        }
    }
}

// Darwin has no O_TMPFILE. Stage with openat(O_CREAT | O_EXCL | O_NOFOLLOW) in the
// pinned directory, then publish with renameatx_np(RENAME_EXCL) so an existing
// destination is never replaced. Drop unlinks the exclusive temporary by descriptor.
#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::ffi::{CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;

    pub(super) struct Directory {
        pub(super) root: PathBuf,
        handle: File,
    }

    pub(super) struct Stage {
        pub(super) file: File,
        dir: File,
        published: bool,
    }

    fn owned(fd: i32) -> io::Result<File> {
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    }

    fn c_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| io::Error::other("Unsafe save directory."))
    }

    fn one_component(name: &str) -> io::Result<CString> {
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            return Err(io::Error::other("Unsafe save directory."));
        }
        c_name(OsStr::new(name))
    }

    fn open_root() -> io::Result<File> {
        let root = CString::new("/").unwrap();
        owned(unsafe { libc::open(root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) })
    }

    fn open_dir(parent: &File, name: &OsStr) -> io::Result<File> {
        let name = c_name(name)?;
        owned(unsafe {
            libc::openat(parent.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        })
    }

    fn same(a: &File, b: &File) -> io::Result<()> {
        let a = a.metadata()?;
        let b = b.metadata()?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(io::Error::other("Save location changed."));
        }
        Ok(())
    }

    impl Directory {
        pub(super) fn pin(path: &Path) -> io::Result<Self> {
            let walked = crate::unix_fs_compat::macos_system_prefix(path);
            if !walked.is_absolute()
                || walked.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir))
            {
                return Err(io::Error::other("Unsafe save directory."));
            }
            let mut handle = open_root()?;
            for part in walked.components() {
                let Component::Normal(name) = part else { continue };
                handle = open_dir(&handle, name)?;
            }
            Ok(Self { root: path.to_owned(), handle })
        }

        pub(super) fn check(&self, path: &Path) -> io::Result<()> {
            let parent = path.parent().ok_or_else(|| io::Error::other("Missing save directory."))?;
            if crate::unix_fs_compat::macos_system_prefix(parent) != crate::unix_fs_compat::macos_system_prefix(&self.root) {
                return Err(io::Error::other("Save location changed."));
            }
            same(&self.handle, &Self::pin(parent)?.handle)
        }

        pub(super) fn stage(&self) -> io::Result<Stage> {
            self.handle.try_lock().map_err(io::Error::other)?;
            let name = one_component(PENDING)?;
            let file = owned(unsafe {
                libc::openat(
                    self.handle.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    0o600,
                )
            })?;
            let dir = match owned(unsafe { libc::dup(self.handle.as_raw_fd()) }) {
                Ok(dir) => dir,
                Err(error) => {
                    unsafe { libc::unlinkat(self.handle.as_raw_fd(), name.as_ptr(), 0) };
                    return Err(error);
                }
            };
            let flags = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_GETFD) };
            if flags >= 0 {
                unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) };
            }
            Ok(Stage { file, dir, published: false })
        }

        pub(super) fn entry_names(&self) -> io::Result<Vec<String>> {
            let path = crate::unix_fs_compat::fd_path(&self.handle)?;
            let opened = File::open(&path)?;
            same(&self.handle, &opened)?;
            super::read_entry_names(&path)
        }
    }

    impl Stage {
        pub(super) fn publish(&mut self, dir: &Directory, leaf: &str) -> io::Result<()> {
            let old = one_component(PENDING)?;
            let new = one_component(leaf)?;
            // SAFETY: both descriptors and terminated names stay live. RENAME_EXCL
            // refuses an existing destination, including one created after the scan.
            if unsafe {
                libc::renameatx_np(self.dir.as_raw_fd(), old.as_ptr(), dir.handle.as_raw_fd(), new.as_ptr(), libc::RENAME_EXCL)
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            self.published = true;
            Ok(())
        }

        pub(super) fn reopen(&self, dir: &Directory, leaf: &str) -> io::Result<File> {
            let name = one_component(leaf)?;
            let file = owned(unsafe {
                libc::openat(dir.handle.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            })?;
            let staged = self.file.metadata()?;
            let published = file.metadata()?;
            if (staged.dev(), staged.ino()) != (published.dev(), published.ino()) {
                return Err(io::Error::other("Save location changed."));
            }
            dir.handle.sync_all()?;
            Ok(file)
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            if self.published {
                return;
            }
            if let Ok(name) = one_component(PENDING) {
                unsafe { libc::unlinkat(self.dir.as_raw_fd(), name.as_ptr(), 0) };
            }
        }
    }

}

#[cfg(all(test, windows))]
pub(crate) use tests::publish_synthetic;

#[cfg(all(test, any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos")))]
mod tests {
    use super::*;
    use d2_gs::d2r::ALL_CAPABILITIES;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let tick = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!(
                "starter-{}-{tick}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let case = Self(root);
            fs::create_dir(case.dir()).unwrap();
            case
        }

        fn dir(&self) -> PathBuf {
            self.0.join("d2r-saves")
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn put(path: &Path, bytes: &[u8]) {
        File::create_new(path).unwrap().write_all(bytes).unwrap();
    }

    fn profile() -> Profile {
        Profile::new(93847, ALL_CAPABILITIES)
    }

    fn request(name: &[u8]) -> Request<'_> {
        Request {
            name,
            created: 123456,
            item_seed: 123,
        }
    }

    fn listed(dir: &Path, name: &str) -> Result<Rows> {
        let path = dir.join(leaf(request(name.as_bytes())));
        Ok(if path.is_file() {
            vec![(name.to_owned(), path)]
        } else {
            vec![]
        })
    }

    fn attempt(dir: &Path, name: &str, refresh: impl FnMut() -> Result<Rows>) -> Result<PathBuf> {
        create(
            dir,
            profile(),
            request(name.as_bytes()),
            refresh,
            |_| Ok(name.as_bytes().to_vec()),
            |image, _| {
                assert_eq!(image, name.as_bytes());
                Ok(())
            },
        )
    }

    // A structural v105 fixture with no stat or item records. The production
    // entry additionally requires the writer's exact equipped starter checks.
    fn synthetic() -> Vec<u8> {
        let mut b = vec![0; 900];
        b[..4].copy_from_slice(&d2_save::save_header::MAGIC);
        b[4..8].copy_from_slice(&105u32.to_le_bytes());
        b[8..12].copy_from_slice(&900u32.to_le_bytes());
        b[0x18..0x1c].copy_from_slice(&[7, 16, 30, 1]);
        b[0x1c..0x20].copy_from_slice(&123456u32.to_le_bytes());
        b[0xf8] = game_version::WARLOCK;
        b[0x12b..0x12f].copy_from_slice(b"Hero");
        b[403..413].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
        b[701..709].copy_from_slice(b"WS\x01\0\0\0\x50\0");
        b[781..785].copy_from_slice(b"\x01\x77\x34\0");
        b[833..839].copy_from_slice(b"gf\xff\x01if");
        b[869..888].copy_from_slice(b"JM\0\0JM\0\0jfkf\0\x01\0lf\0\0");
        let sum = d2_save::save_header::checksum(&b);
        b[12..16].copy_from_slice(&sum.to_le_bytes());
        b
    }

    // Exercise the real staging handle and absolute no-replace rename while
    // the roster worker retains all its independent directory guards.
    #[cfg(windows)]
    pub(crate) fn publish_synthetic(dir: &Path, refresh: impl FnMut() -> Result<Rows>) -> Result<PathBuf> {
        let tables = d2_tables::TxtSaveTables::default();
        create(
            dir,
            profile(),
            request(b"Hero"),
            refresh,
            |_| Ok(synthetic()),
            |b, name| super::super::validate_with_tables(b, name, 7, game_version::WARLOCK, &tables),
        )
    }

    #[test]
    fn native_image_is_verified_before_refresh_and_again_before_return() {
        let tmp = Sandbox::new();
        let dir = tmp.dir();
        let n = Cell::new(0);
        let tables = d2_tables::TxtSaveTables::default();
        let created = create(
            &dir,
            profile(),
            request(b"Hero"),
            || {
                let rows = listed(&dir, "Hero")?;
                if !rows.is_empty() {
                    assert_eq!(n.get(), 3);
                }
                Ok(rows)
            },
            |_| Ok(synthetic()),
            |b, name| {
                n.set(n.get() + 1);
                super::super::validate_with_tables(b, name, 7, game_version::WARLOCK, &tables)
            },
        )
        .unwrap();
        assert_eq!(n.get(), 4);
        assert_eq!(created, dir.join(leaf(request(b"hero"))));
        assert_eq!(fs::read(created).unwrap(), synthetic());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn wrong_class_or_edition_never_publishes_a_save() {
        let tmp = Sandbox::new();
        let dir = tmp.dir();
        let tables = d2_tables::TxtSaveTables::default();
        for (offset, value) in [(0x18, 2), (0xf8, game_version::EXPANSION)] {
            let mut image = synthetic();
            image[offset] = value;
            let sum = d2_save::save_header::checksum(&image);
            image[12..16].copy_from_slice(&sum.to_le_bytes());
            assert!(
                create(
                    &dir,
                    profile(),
                    request(b"Hero"),
                    || listed(&dir, "Hero"),
                    |_| Ok(image),
                    |b, name| super::super::validate_with_tables(b, name, 7, game_version::WARLOCK, &tables)
                )
                .is_err()
            );
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }
    }

    #[test]
    fn unsupported_profiles_names_and_roots_fail_before_encoding() {
        let tmp = Sandbox::new();
        let dir = tmp.dir();
        let refuse = |dir: &Path, p, req| {
            assert!(
                create(
                    dir,
                    p,
                    req,
                    || panic!("unexpected refresh"),
                    |_| panic!("unexpected encode"),
                    |_, _| unreachable!()
                )
                .is_err()
            );
        };
        for p in [
            Profile::new(95033, ALL_CAPABILITIES),
            Profile::new(95032, 3),
            Profile::new(93847, 3),
            Profile { layout: 1, ..profile() },
            Profile {
                save_version: 104,
                ..profile()
            },
        ] {
            refuse(&dir, p, request(b"Hero"));
        }
        for name in [
            "",
            "A",
            "A..B",
            "A/B",
            r"A\B",
            "A:B",
            "A\0B",
            "CON",
            "aUx.txt",
            "Nul",
            "PRN",
            "Aa.",
            "A234",
            "SixteenCharacters",
        ] {
            refuse(&dir, profile(), request(name.as_bytes()));
        }
        refuse(
            &dir,
            profile(),
            Request {
                created: 0,
                ..request(b"Hero")
            },
        );
        refuse(
            &dir,
            profile(),
            Request {
                item_seed: 0,
                ..request(b"Hero")
            },
        );
        for path in [
            tmp.0.clone(),
            PathBuf::from("d2r-saves"),
            dir.join("../d2r-saves"),
            dir.join("./d2r-saves"),
            tmp.0.join("absent/d2r-saves"),
        ] {
            refuse(&path, profile(), request(b"Hero"));
        }
        assert!(!tmp.0.join("absent").exists());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    }

    #[test]
    fn occupied_names_sidecars_and_staging_entries_are_preserved() {
        for entry in [
            "hERO.D2S".into(),
            "Hero.d2s.bak".into(),
            "Hero.D2S.tmp".into(),
            leaf(request(b"Hero")).to_uppercase(),
            format!("{}.bak.prev", leaf(request(b"Hero"))),
            format!("{}.bak.tmp", leaf(request(b"Hero"))),
            PENDING.to_uppercase(),
        ] {
            let tmp = Sandbox::new();
            let dir = tmp.dir();
            let path = dir.join(entry);
            put(&path, b"preserve");
            assert!(attempt(&dir, "Hero", || Ok(vec![])).is_err());
            assert_eq!(fs::read(path).unwrap(), b"preserve");
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        }
    }

    #[test]
    fn stale_roster_or_failed_stage_check_cannot_publish() {
        let tmp = Sandbox::new();
        let dir = tmp.dir();
        for at in [1, 2] {
            let mut count = 0;
            assert!(
                attempt(&dir, "Hero", || {
                    count += 1;
                    Ok(if count == at {
                        vec![("hERo".into(), dir.join("other.d2s"))]
                    } else {
                        vec![]
                    })
                })
                .is_err()
            );
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }
        let count = Cell::new(0);
        assert!(
            create(
                &dir,
                profile(),
                request(b"Hero"),
                || Ok(vec![]),
                |_| Ok(synthetic()),
                |_, _| {
                    count.set(count.get() + 1);
                    if count.get() == 2 {
                        Err("staged validation failed".into())
                    } else {
                        Ok(())
                    }
                }
            )
            .is_err()
        );
        assert_eq!(count.get(), 2);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    }

    #[test]
    fn a_recovery_file_arriving_during_refresh_is_never_rotated() {
        let tmp = Sandbox::new();
        let dir = tmp.dir();
        let backup = dir.join(format!("{}.bak", leaf(request(b"Hero"))));
        let mut count = 0;
        assert!(
            attempt(&dir, "Hero", || {
                count += 1;
                if count == 2 {
                    put(&backup, b"existing recovery");
                }
                Ok(Vec::new())
            })
            .is_err()
        );
        assert_eq!(fs::read(&backup).unwrap(), b"existing recovery");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn final_refresh_failure_keeps_complete_file_without_returning_a_selection() {
        let tmp = Sandbox::new();
        let dir = tmp.dir();
        let path = dir.join(leaf(request(b"Hero")));
        let err = attempt(&dir, "Hero", || Ok(vec![])).unwrap_err();
        assert!(err.contains("already published"));
        assert_eq!(fs::read(&path).unwrap(), b"Hero");
        assert!(attempt(&dir, "HERO", || Ok(vec![])).is_err());
        assert_eq!(fs::read(path).unwrap(), b"Hero");
    }

    #[test]
    fn exclusive_commit_cannot_replace_a_late_destination() {
        let tmp = Sandbox::new();
        let dir = tmp.dir();
        let pinned = platform::Directory::pin(&dir).unwrap();
        let file = leaf(request(b"Hero"));
        let mut stage = pinned.stage().unwrap();
        stage.file.write_all(b"short").unwrap();
        assert!(read_back(&mut stage.file, b"longer", &|_| unreachable!()).is_err());
        assert!(read_back(&mut stage.file, b"other", &|_| unreachable!()).is_err());
        put(&dir.join(&file), b"late arrival");
        assert!(stage.publish(&pinned, &file).is_err());
        drop(stage);
        assert_eq!(fs::read(dir.join(file)).unwrap(), b"late arrival");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn case_equivalent_concurrent_submissions_have_one_winner() {
        let tmp = Sandbox::new();
        let dir = tmp.dir();
        let barrier = std::sync::Barrier::new(2);
        let run = |name: &str, seed| {
            barrier.wait();
            let req = Request {
                item_seed: seed,
                ..request(name.as_bytes())
            };
            create(
                &dir,
                profile(),
                req,
                || {
                    let mut rows = vec![];
                    for entry in fs::read_dir(&dir).unwrap() {
                        let path = entry.unwrap().path();
                        if path.extension().is_some_and(|ext| ext == "d2s") {
                            rows.push((fs::read_to_string(&path).unwrap(), path));
                        }
                    }
                    Ok(rows)
                },
                |_| Ok(name.as_bytes().to_vec()),
                |_, _| Ok(()),
            )
        };
        let (a, b) = std::thread::scope(|s| {
            let a = s.spawn(|| run("Hero", 123));
            let b = run("hERO", 456);
            (a.join().unwrap(), b)
        });
        assert_ne!(a.is_ok(), b.is_ok(), "{a:?} {b:?}");
        let winner = if a.is_ok() { "Hero" } else { "hERO" };
        assert_eq!(fs::read_to_string(a.or(b).unwrap()).unwrap(), winner);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn redirected_parent_or_destination_cannot_receive_a_starter() {
        let tmp = Sandbox::new();
        let real = tmp.0.join("real");
        fs::create_dir(&real).unwrap();
        fs::create_dir(real.join("d2r-saves")).unwrap();
        for link in [
            tmp.0.join("alias"),
            tmp.dir().join(leaf(request(b"Hero"))),
            tmp.dir().join(PENDING),
            tmp.dir().join("Hero.d2s.bak"),
        ] {
            #[cfg(windows)]
            crate::open_game::test_junction::create(&link, &real);
            #[cfg(unix)]
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let dir = if link.ends_with("alias") {
                link.join("d2r-saves")
            } else {
                tmp.dir()
            };
            assert!(attempt(&dir, "Hero", || listed(&dir, "Hero")).is_err());
            #[cfg(windows)]
            fs::remove_dir(link).unwrap();
            #[cfg(unix)]
            fs::remove_file(link).unwrap();
        }
        assert_eq!(fs::read_dir(real.join("d2r-saves")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(real).unwrap().count(), 1);
    }

    struct RotwOverrideGuard;

    impl RotwOverrideGuard {
        fn set(available: bool) -> Self {
            crate::ruleset::override_rotw_for_thread(Some(available));
            Self
        }
    }

    impl Drop for RotwOverrideGuard {
        fn drop(&mut self) {
            crate::ruleset::override_rotw_for_thread(None);
        }
    }

    fn synthetic_extended(class: u8, edition: u8) -> Vec<u8> {
        let mut b = vec![0u8; 833];
        b[..4].copy_from_slice(&d2_save::save_header::MAGIC);
        b[4..8].copy_from_slice(&d2_save::d2r::EXTENDED_VERSION.to_le_bytes());
        if edition != game_version::CLASSIC {
            b[0x14] = 0x20;
        }
        b[0x18..0x1c].copy_from_slice(&[class, 16, 30, 1]);
        b[0x1c..0x20].copy_from_slice(&123456u32.to_le_bytes());
        b[0xf8] = edition;
        b[0x12b..0x12f].copy_from_slice(b"Hero");
        b[403..413].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
        b[701..709].copy_from_slice(b"WS\x01\0\0\0\x50\0");
        b[781..785].copy_from_slice(b"\x01\x77\x34\0");
        b.extend_from_slice(b"gf\xff\x03if");
        b.extend_from_slice(&[0; 30]);
        match edition {
            game_version::CLASSIC => b.extend_from_slice(b"JM\0\0JM\0\0"),
            game_version::EXPANSION => b.extend_from_slice(b"JM\0\0JM\0\0jfkf\0"),
            game_version::WARLOCK => b.extend_from_slice(b"JM\0\0JM\0\0jfkf\0\x01\0lf\0\0"),
            _ => unreachable!(),
        }
        let len = b.len() as u32;
        b[8..12].copy_from_slice(&len.to_le_bytes());
        let sum = d2_save::save_header::checksum(&b);
        b[12..16].copy_from_slice(&sum.to_le_bytes());
        b
    }

    #[test]
    fn served_character_gates_editions_and_classes_by_rotw_availability() {
        let extended_profile = profile().with_data_profile(d2_tables::DataProfile::D2r34Extended);
        let tables = d2_tables::TxtSaveTables::default().with_profile(d2_tables::DataProfile::D2r34Extended);
        let err = served_character(
            &Sandbox::new().dir(),
            0,
            game_version::CLASSIC,
            request(b"Hero"),
            || panic!("unexpected refresh"),
            |_| panic!("unexpected serve"),
        )
        .unwrap_err();
        assert!(err.contains("3.4 rules"), "{err}");

        let _rotw_off = RotwOverrideGuard::set(false);
        assert!(
            publish_served(
                &Sandbox::new().dir(),
                profile(),
                0,
                game_version::CLASSIC,
                request(b"Hero"),
                || panic!("unexpected refresh"),
                |_| panic!("unexpected serve"),
                |_, _| unreachable!(),
            )
            .is_err()
        );
        for (edition, classes) in [
            (game_version::CLASSIC, 0u8..=4),
            (game_version::EXPANSION, 0u8..=6),
        ] {
            for class in classes {
                let tmp = Sandbox::new();
                let dir = tmp.dir();
                let expected = synthetic_extended(class, edition);
                let created = publish_served(
                    &dir,
                    extended_profile,
                    class,
                    edition,
                    request(b"Hero"),
                    || listed(&dir, "Hero"),
                    |name| {
                        assert_eq!(name, "Hero");
                        Ok(expected.clone())
                    },
                    |bytes, name| super::super::validate_with_tables(bytes, name, class, edition, &tables),
                )
                .unwrap();
                assert_eq!(fs::read(&created).unwrap(), expected);
                assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
            }
        }
        for class in 0u8..=7 {
            let tmp = Sandbox::new();
            let dir = tmp.dir();
            let err = publish_served(
                &dir,
                extended_profile,
                class,
                game_version::WARLOCK,
                request(b"Hero"),
                || panic!("unexpected refresh"),
                |_| panic!("unexpected serve"),
                |_, _| unreachable!(),
            )
            .unwrap_err();
            assert_eq!(err, crate::ruleset::ROTW_UNAVAILABLE);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }
        for (edition, class) in [
            (game_version::CLASSIC, 5),
            (game_version::CLASSIC, 6),
            (game_version::CLASSIC, 7),
            (game_version::EXPANSION, 7),
            (game_version::WARLOCK, 8),
            (0, 0),
            (4, 0),
        ] {
            let tmp = Sandbox::new();
            let dir = tmp.dir();
            let err = publish_served(
                &dir,
                extended_profile,
                class,
                edition,
                request(b"Hero"),
                || panic!("unexpected refresh"),
                |_| panic!("unexpected serve"),
                |_, _| unreachable!(),
            )
            .unwrap_err();
            assert!(err.contains("unsupported class"), "{edition}/{class}: {err}");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }
        for smuggled in [
            synthetic_extended(6, game_version::WARLOCK),
            synthetic_extended(7, game_version::WARLOCK),
        ] {
            let tmp = Sandbox::new();
            let dir = tmp.dir();
            assert!(
                publish_served(
                    &dir,
                    extended_profile,
                    6,
                    game_version::EXPANSION,
                    request(b"Hero"),
                    || listed(&dir, "Hero"),
                    |_| Ok(smuggled),
                    |bytes, name| super::super::validate_with_tables(
                        bytes,
                        name,
                        6,
                        game_version::EXPANSION,
                        &tables,
                    ),
                )
                .is_err()
            );
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }

        drop(_rotw_off);
        let _rotw_on = RotwOverrideGuard::set(true);
        for class in 0u8..=7 {
            let tmp = Sandbox::new();
            let dir = tmp.dir();
            let expected = synthetic_extended(class, game_version::WARLOCK);
            let created = publish_served(
                &dir,
                extended_profile,
                class,
                game_version::WARLOCK,
                request(b"Hero"),
                || listed(&dir, "Hero"),
                |_| Ok(expected.clone()),
                |bytes, name| {
                    super::super::validate_with_tables(bytes, name, class, game_version::WARLOCK, &tables)
                },
            )
            .unwrap();
            assert_eq!(fs::read(&created).unwrap(), expected);
        }
        assert!(
            publish_served(
                &Sandbox::new().dir(),
                extended_profile,
                8,
                game_version::WARLOCK,
                request(b"Hero"),
                || panic!("unexpected refresh"),
                |_| panic!("unexpected serve"),
                |_, _| unreachable!(),
            )
            .is_err()
        );
    }
}
