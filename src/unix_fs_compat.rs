//! The Windows file-safety vocabulary of the loot, chronicle and open-game stores on Unix.
//!
//! Those stores open files with `std::os::windows::fs::{OpenOptionsExt, MetadataExt}`: an access mask, a share mode,
//! `FILE_FLAG_*` custom flags and the file attributes of a reparse point. This module gives `std::fs::OpenOptions` and
//! `std::fs::Metadata` the same method names and maps what the stores rely on to the closest Unix semantics, so the
//! call sites keep one spelling:
//!
//! | Windows                                   | Unix                                                          |
//! |-------------------------------------------|---------------------------------------------------------------|
//! | `access_mode` (read / write bits)         | `read` / `write` (the mask replaces them, as on Windows)      |
//! | `share_mode`                              | nothing: Unix has no mandatory share modes. Exclusion is the  |
//! |                                           | advisory lock the caller takes (`File::try_lock*`)            |
//! | `FILE_FLAG_OPEN_REPARSE_POINT`            | `O_NOFOLLOW` (a final symlink is an error, never followed)    |
//! | `FILE_FLAG_BACKUP_SEMANTICS` (directory)  | `O_DIRECTORY`, opened read-only (never write on a directory)  |
//! | `file_attributes() & REPARSE_POINT`       | `0x400` when the entry is a symlink, else `0`                 |
//! | `last_write_time`                         | the modification time in nanoseconds since the Unix epoch     |
//!
//! Any other `FILE_FLAG_*` bit (delete-on-close, no-buffering, ...) is ignored here; a caller that needs it implements it
//! itself (the loot writer lock unlinks its file on drop).

use std::fs::{File, Metadata, OpenOptions, TryLockError};
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

/// What a store holds for the life of an open game's save or stash: the exclusive advisory lock on its lock file.
/// Dropping it closes the file and releases the lock. (Windows: a named mutex handle.)
pub type Reservation = File;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_READ_DATA: u32 = 0x0001;
const FILE_WRITE_DATA: u32 = 0x0002;
const FILE_APPEND_DATA: u32 = 0x0004;
const FILE_READ_EA: u32 = 0x0008;
const FILE_WRITE_EA: u32 = 0x0010;
const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;

const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

const READ_BITS: u32 = GENERIC_READ | FILE_READ_DATA | FILE_READ_EA | FILE_READ_ATTRIBUTES;
const WRITE_BITS: u32 = GENERIC_WRITE | FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES;

/// `std::os::windows::fs::OpenOptionsExt` on Unix (see the module note for each mapping).
pub trait OpenOptionsExt {
    /// An access mask: read bits turn `read` on, write bits turn `write` on, and the mask replaces what was set before
    /// (`FILE_READ_ATTRIBUTES` alone is a read-only open, `DELETE` alone too: Unix deletes through the directory).
    fn access_mode(&mut self, access: u32) -> &mut Self;
    /// No effect (no share modes on Unix). Hold the advisory lock of the file when exclusion is the point.
    fn share_mode(&mut self, share: u32) -> &mut Self;
    /// `FILE_FLAG_OPEN_REPARSE_POINT` is `O_NOFOLLOW`, `FILE_FLAG_BACKUP_SEMANTICS` is `O_DIRECTORY` on a read-only
    /// handle. Other bits are ignored. Call it after `access_mode`/`write`, as the directory open then drops write.
    fn custom_flags(&mut self, flags: u32) -> &mut Self;
}

impl OpenOptionsExt for OpenOptions {
    fn access_mode(&mut self, access: u32) -> &mut Self {
        let write = access & WRITE_BITS != 0;
        // An open needs one of read or write. A mask of attributes or DELETE alone has no data access; read it.
        let read = access & READ_BITS != 0 || !write;
        self.read(read).write(write)
    }

    fn share_mode(&mut self, _share: u32) -> &mut Self {
        self
    }

    fn custom_flags(&mut self, flags: u32) -> &mut Self {
        let mut unix = 0;
        if flags & FILE_FLAG_OPEN_REPARSE_POINT != 0 {
            unix |= libc::O_NOFOLLOW;
        }
        if flags & FILE_FLAG_BACKUP_SEMANTICS != 0 {
            // A directory opens read-only; write (or create) on one is EISDIR.
            unix |= libc::O_DIRECTORY;
            self.read(true).write(false).append(false).truncate(false).create(false).create_new(false);
        }
        std::os::unix::fs::OpenOptionsExt::custom_flags(self, unix)
    }
}

/// `std::os::windows::fs::MetadataExt` on Unix.
pub trait MetadataExt {
    /// `0x400` (`FILE_ATTRIBUTE_REPARSE_POINT`) for a symlink, else `0`. A handle opened with `O_NOFOLLOW` never
    /// reports a symlink (the open fails); use `symlink_metadata` on a path to see one.
    fn file_attributes(&self) -> u32;
    /// The modification time in nanoseconds since the Unix epoch, for "did this change between two reads".
    fn last_write_time(&self) -> u64;
}

impl MetadataExt for Metadata {
    fn file_attributes(&self) -> u32 {
        if self.file_type().is_symlink() { FILE_ATTRIBUTE_REPARSE_POINT } else { 0 }
    }

    fn last_write_time(&self) -> u64 {
        use std::os::unix::fs::MetadataExt as Unix;
        (Unix::mtime(self) as u64).wrapping_mul(1_000_000_000).wrapping_add(Unix::mtime_nsec(self) as u64)
    }
}

/// Takes the exclusive advisory lock of `file` without waiting: `Ok(true)` when held now, `Ok(false)` when another
/// open file description (this process's or another's) holds it.
pub fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// The shared form of [`try_lock`]: `Ok(false)` when an exclusive holder has the file.
pub fn try_lock_shared(file: &File) -> io::Result<bool> {
    match file.try_lock_shared() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Path of an open Unix file. Linux reads `/proc/self/fd/N`; macOS uses `fcntl(F_GETPATH)`.
pub fn fd_path(file: &File) -> io::Result<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "linux")]
    {
        let path = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        if path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)") {
            return Err(io::Error::new(io::ErrorKind::NotFound, "The file was already removed"));
        }
        Ok(path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
        if rc == -1 {
            return Err(io::Error::last_os_error());
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..end])))
    }
}

/// Exclusive rename that refuses an existing destination. Linux uses `renameat2(RENAME_NOREPLACE)`;
/// macOS uses `renameatx_np(RENAME_EXCL)`.
pub fn rename_noreplace(from_dir: libc::c_int, from: &std::ffi::CStr, to_dir: libc::c_int, to: &std::ffi::CStr) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let moved = unsafe { libc::renameat2(from_dir, from.as_ptr(), to_dir, to.as_ptr(), libc::RENAME_NOREPLACE) };
    #[cfg(target_os = "macos")]
    let moved = unsafe { libc::renameatx_np(from_dir, from.as_ptr(), to_dir, to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let moved = {
        let _ = (from_dir, from, to_dir, to);
        return Err(io::Error::other("exclusive rename is unavailable on this Unix"));
    };
    if moved != 0 {
        let error = io::Error::last_os_error();
        return Err(match error.raw_os_error() {
            Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP) => {
                io::Error::other("The folder's filesystem cannot rename without replacing")
            }
            _ => error,
        });
    }
    Ok(())
}

/// An absolute path made of plain names only: it starts at the filesystem root and holds no `.` or `..`. The stores
/// that pin every directory from the root refuse any other settings path.
pub fn is_plain_absolute(path: &std::path::Path) -> bool {
    use std::path::Component;
    let mut parts = path.components();
    parts.next() == Some(Component::RootDir) && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// The folder for the per-user lock files of the open games: an environment-independent per-UID directory under `/tmp`
/// (mode `0700`, owned by the current effective UID, never a symlink) so clients launched with different
/// `XDG_RUNTIME_DIR` or `TMPDIR` values always contend on the exact same lock file. Fails closed rather than falling
/// back to shared `/tmp` if creation, ownership, or permission checks fail.
pub fn lock_dir() -> io::Result<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt as Unix};
    use std::os::unix::io::FromRawFd;
    let uid = unsafe { libc::geteuid() };
    let path = std::path::PathBuf::from(format!("/tmp/d2r-client-locks-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let cpath = c_name(path.as_os_str())?;
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let dir = unsafe { File::from_raw_fd(fd) };
    let meta = dir.metadata()?;
    if !meta.file_type().is_dir() || Unix::uid(&meta) != uid || (Unix::mode(&meta) & 0o077) != 0 {
        return Err(io::Error::other("Unsafe lock directory permissions or ownership"));
    }
    Ok(path)
}

/// `(device, inode)` of an open file, the identity that survives renames.
pub fn identity(meta: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt as Unix;
    (Unix::dev(meta), Unix::ino(meta))
}

fn c_name(name: &std::ffi::OsStr) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in filename"))
}

/// Rewrite macOS system symlink prefixes (`/var`, `/tmp`, `/etc`) to `/private/...`.
/// Later user-controlled components stay unresolved so `O_NOFOLLOW` still refuses them.
#[cfg(target_os = "macos")]
pub fn macos_system_prefix(dir: &std::path::Path) -> std::path::PathBuf {
    let Some(text) = dir.to_str() else {
        return dir.to_path_buf();
    };
    for (from, to) in [("/var", "/private/var"), ("/tmp", "/private/tmp"), ("/etc", "/private/etc")] {
        if text == from {
            return std::path::PathBuf::from(to);
        }
        let prefix = format!("{from}/");
        if let Some(rest) = text.strip_prefix(&prefix) {
            return std::path::PathBuf::from(format!("{to}/{rest}"));
        }
    }
    dir.to_path_buf()
}

/// Rewrite macOS system symlink prefixes (`/var`, `/tmp`, `/etc`) to `/private/...`.
/// Later user-controlled components stay unresolved so `O_NOFOLLOW` still refuses them.
#[cfg(target_os = "macos")]
fn macos_real_dir(dir: &std::path::Path, _create: bool) -> io::Result<std::path::PathBuf> {
    Ok(macos_system_prefix(dir))
}

/// Walks `dir` from `/` using descriptor-relative `openat` / `mkdirat` with `O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC`
/// so an ancestor cannot be swapped for a symlink between components.
pub fn pin_dir_unix(dir: &std::path::Path, create: bool, err_msg: &str) -> io::Result<Vec<File>> {
    use std::os::unix::io::{AsRawFd, FromRawFd};
    use std::path::Component;
    if !is_plain_absolute(dir) {
        return Err(io::Error::other(err_msg));
    }
    // macOS `/var` and `/tmp` are symlinks to `/private/...`. Resolve the existing
    // prefix before the no-follow walk so the pin still refuses a swapped leaf.
    #[cfg(target_os = "macos")]
    let dir = macos_real_dir(dir, create)?;
    #[cfg(target_os = "macos")]
    let dir = dir.as_path();
    let root_c = std::ffi::CString::new("/").unwrap();
    let root_fd = unsafe {
        libc::open(root_c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
    };
    if root_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut guards = vec![unsafe { File::from_raw_fd(root_fd) }];
    for part in dir.components().skip(1) {
        let Component::Normal(name) = part else {
            return Err(io::Error::other(err_msg));
        };
        let cname = c_name(name)?;
        let parent_fd = guards.last().unwrap().as_raw_fd();
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mut fd = unsafe { libc::openat(parent_fd, cname.as_ptr(), flags) };
        if fd < 0 {
            let err = io::Error::last_os_error();
            if create && err.kind() == io::ErrorKind::NotFound {
                let mk = unsafe { libc::mkdirat(parent_fd, cname.as_ptr(), 0o700) };
                if mk < 0 {
                    let mk_err = io::Error::last_os_error();
                    if mk_err.kind() != io::ErrorKind::AlreadyExists {
                        return Err(mk_err);
                    }
                }
                fd = unsafe { libc::openat(parent_fd, cname.as_ptr(), flags) };
                if fd < 0 {
                    return Err(io::Error::last_os_error());
                }
            } else {
                return Err(err);
            }
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata()?;
        if !meta.is_dir() {
            return Err(io::Error::other(err_msg));
        }
        guards.push(file);
    }
    Ok(guards)
}

/// Opens a regular file `name` relative to the pinned directory `dir` with `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`.
pub fn openat_file(dir: &File, name: &str, flags: libc::c_int, mode: libc::mode_t) -> io::Result<File> {
    use std::os::unix::io::{AsRawFd, FromRawFd};
    let cname = c_name(std::ffi::OsStr::new(name))?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            cname.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Unlinks `name` relative to the pinned directory `dir`.
pub fn unlinkat_file(dir: &File, name: &str) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let cname = c_name(std::ffi::OsStr::new(name))?;
    if unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Atomically renames `from` to `to` within the pinned directory `dir`.
pub fn renameat_file(dir: &File, from: &str, to: &str) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let cfrom = c_name(std::ffi::OsStr::new(from))?;
    let cto = c_name(std::ffi::OsStr::new(to))?;
    if unsafe { libc::renameat(dir.as_raw_fd(), cfrom.as_ptr(), dir.as_raw_fd(), cto.as_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Descriptor-relative `fstatat(dir_fd, name, AT_SYMLINK_NOFOLLOW)` identity check for regular files.
pub fn stat_at_identity(dir: &File, name: &str) -> io::Result<(u64, u64)> {
    use std::os::unix::io::AsRawFd;
    let cname = c_name(std::ffi::OsStr::new(name))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir.as_raw_fd(), cname.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((st.st_dev as u64, st.st_ino as u64))
}

/// Opens (creating it, mode 0600) the lock file `name` inside pinned directory `dir` and takes its exclusive
/// advisory lock without waiting. Refuses non-regular files (such as FIFOs) without blocking.
pub fn lock_file_exclusive_at(dir: &File, name: &str) -> io::Result<Option<File>> {
    for _ in 0..8 {
        let file = openat_file(dir, name, libc::O_RDWR | libc::O_CREAT, 0o600)?;
        if !file.metadata()?.file_type().is_file() {
            return Err(io::Error::other("Unsafe lock file"));
        }
        if !try_lock(&file)? {
            return Ok(None);
        }
        match stat_at_identity(dir, name) {
            Ok(now) if now == identity(&file.metadata()?) => return Ok(Some(file)),
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("The lock file kept changing while it was being locked"))
}

/// Opens (creating it, mode 0600) the lock file `path` and takes its exclusive advisory lock without waiting.
/// `Ok(None)` when another holder has it. The path is checked after the lock is taken: if the name now refers to a
/// different file (the holder before us unlinked it on release between our open and our lock), retry on the new one,
/// so two openers never hold "the" lock on different inodes.
pub fn lock_file_exclusive(path: &std::path::Path) -> io::Result<Option<File>> {
    use std::os::unix::fs::OpenOptionsExt as Std;
    for _ in 0..8 {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        Std::mode(&mut options, 0o600);
        Std::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = options.open(path)?;
        if !file.metadata()?.file_type().is_file() {
            return Err(io::Error::other("Unsafe lock file"));
        }
        if !try_lock(&file)? {
            return Ok(None);
        }
        match std::fs::symlink_metadata(path) {
            Ok(now) if identity(&now) == identity(&file.metadata()?) => return Ok(Some(file)),
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("The lock file kept changing while it was being locked"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("d2r-unix-fs-compat-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn access_mask_sets_read_and_write_and_replaces_earlier_calls() {
        let dir = scratch("access");
        let path = dir.join("f");
        std::fs::write(&path, b"abc").unwrap();
        let mut read_only = OpenOptions::new().write(true).access_mode(0x80).open(&path).unwrap(); // attributes: read-only open
        assert!(read_only.write_all(b"x").is_err());
        let mut write_only = OpenOptions::new().access_mode(0x4000_0000).open(&path).unwrap();
        assert!(write_only.read(&mut [0; 1]).is_err());
        write_only.write_all(b"z").unwrap();
        let mut both = OpenOptions::new().access_mode(0xc000_0000 | 0x1_0000).open(&path).unwrap();
        let mut text = String::new();
        both.read_to_string(&mut text).unwrap();
        assert_eq!(text, "zbc");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reparse_point_flag_refuses_a_symlink_and_directory_flag_a_file() {
        let dir = scratch("flags");
        let target = dir.join("target");
        std::fs::write(&target, b"t").unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&link).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
        OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&target).unwrap();
        // A directory opens read-only even when the caller asked for write; a file is not a directory.
        let opened = OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(&dir).unwrap();
        assert!(opened.metadata().unwrap().is_dir());
        let err = OpenOptions::new().read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(&target).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOTDIR));
        assert_eq!(std::fs::symlink_metadata(&link).unwrap().file_attributes(), 0x400);
        assert_eq!(std::fs::symlink_metadata(&target).unwrap().file_attributes(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn last_write_time_changes_with_the_file() {
        let dir = scratch("mtime");
        let path = dir.join("f");
        std::fs::write(&path, b"a").unwrap();
        let first = std::fs::metadata(&path).unwrap().last_write_time();
        assert_ne!(first, 0);
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        assert_ne!(std::fs::metadata(&path).unwrap().last_write_time(), first);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exclusive_lock_file_has_one_holder_and_is_taken_again_after_release() {
        let dir = scratch("lock");
        let path = dir.join("x.lock");
        let first = lock_file_exclusive(&path).unwrap().expect("first holder");
        assert!(lock_file_exclusive(&path).unwrap().is_none(), "a second holder is refused while the first lives");
        drop(first);
        assert!(lock_file_exclusive(&path).unwrap().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
