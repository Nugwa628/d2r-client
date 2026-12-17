//! One local modern stash per physical save directory and death mode.
//! Only the paired transaction may replace the snapshot during a session.
use super::{Identity, Reservation, guard_save_path, invalid, linked};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle};
#[cfg(windows)]
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError};
#[cfg(unix)]
use crate::unix_fs_compat::{MetadataExt, OpenOptionsExt};

const CLASSIC_SOFT: &str = "ClassicSharedStashSoftCoreV2.d2i";
const CLASSIC_HARD: &str = "ClassicSharedStashHardCoreV2.d2i";
const EXPANSION_SOFT: &str = "SharedStashSoftCoreV2.d2i";
const EXPANSION_HARD: &str = "SharedStashHardCoreV2.d2i";
const SOFT: &str = "ModernSharedStashSoftCoreV2.d2i";
const HARD: &str = "ModernSharedStashHardCoreV2.d2i";

fn stash_filename(edition: u8, hardcore: bool) -> Option<&'static str> {
    use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
    match (edition, hardcore) {
        (CLASSIC, false) => Some(CLASSIC_SOFT),
        (CLASSIC, true) => Some(CLASSIC_HARD),
        (EXPANSION, false) => Some(EXPANSION_SOFT),
        (EXPANSION, true) => Some(EXPANSION_HARD),
        (WARLOCK, false) => Some(SOFT),
        (WARLOCK, true) => Some(HARD),
        _ => None,
    }
}

pub(super) fn pending_journal_path(character: &Path, identity: &Identity) -> Option<PathBuf> {
    if identity.mode & !0x44 != 0 || !character.is_absolute() {
        return None;
    }
    let hardcore = identity.mode & 4 != 0;
    let leaf = stash_filename(identity.edition, hardcore)?;
    let stash = character.with_file_name(leaf);
    Some(super::sibling(&stash, "pair"))
}

#[repr(C)]
#[derive(Default, PartialEq, Eq)]
struct FileId {
    volume: u64,
    index: [u8; 16],
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct StandardInfo {
    allocation: i64,
    eof: i64,
    links: u32,
    deleting: u8,
    directory: u8,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(handle: *mut c_void, class: i32, info: *mut c_void, size: u32) -> i32;
    fn CreateMutexW(attributes: *const c_void, owner: i32, name: *const u16) -> *mut c_void;
}

// Unix: (device, inode) is the physical identity; the 128-bit index carries the inode.
#[cfg(unix)]
fn file_id(file: &File) -> io::Result<FileId> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = file.metadata()?;
    let mut index = [0u8; 16];
    index[..8].copy_from_slice(&meta.ino().to_le_bytes());
    Ok(FileId { volume: meta.dev(), index })
}

#[cfg(windows)]
fn file_id(file: &File) -> io::Result<FileId> {
    let mut id = FileId::default();
    // SAFETY: FileIdInfo (18) writes FILE_ID_INFO to this sized, aligned buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(), 18, std::ptr::from_mut(&mut id).cast(), size_of::<FileId>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if id.index == [0; 16] {
        return Err(invalid("Missing local file identity."));
    }
    Ok(id)
}

// Unix: a regular file with one name (a second hard link is an alias of the stash).
#[cfg(unix)]
fn single_file(file: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = file.metadata()?;
    if meta.is_dir() || meta.nlink() != 1 {
        return Err(invalid("The shared stash must be one unaliased file."));
    }
    Ok(())
}

#[cfg(windows)]
fn single_file(file: &File) -> io::Result<()> {
    let mut info = StandardInfo::default();
    // SAFETY: FileStandardInfo (1) writes FILE_STANDARD_INFO for the live handle.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(), 1, std::ptr::from_mut(&mut info).cast(), size_of::<StandardInfo>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.directory != 0 || info.deleting != 0 || info.links != 1 {
        return Err(invalid("The shared stash must be one unaliased file."));
    }
    Ok(())
}

// Same existence-only reservation as reserve_native_slot. A physical directory
// key also covers drive aliases, short names and non-ASCII case variants.
// The primary file ID cannot be the key: first use and atomic replacement
// must stay covered by the same reservation.
//
// Unix: an advisory exclusive lock on a lock file keyed by the same physical directory, held for the life of the
// reservation (the kernel drops it with the process). The lock file stays; only its lock means "in use".
#[cfg(unix)]
fn lock_path(dir: &FileId, edition: u8, hardcore: bool) -> io::Result<PathBuf> {
    let key = u128::from_le_bytes(dir.index);
    Ok(crate::unix_fs_compat::lock_dir()?.join(format!("D2R-OpenStash-{:016x}-{key:032x}-e{edition}-{hardcore}.lock", dir.volume)))
}

#[cfg(unix)]
fn reserve(dir: &FileId, edition: u8, hardcore: bool) -> io::Result<Reservation> {
    crate::unix_fs_compat::lock_file_exclusive(&lock_path(dir, edition, hardcore)?)?
        .ok_or_else(|| invalid("This shared stash is already in use. Close the other game and retry."))
}

#[cfg(windows)]
fn reserve(dir: &FileId, edition: u8, hardcore: bool) -> io::Result<Reservation> {
    use std::os::windows::io::OwnedHandle;
    let key = u128::from_le_bytes(dir.index);
    let name: Vec<u16> = format!("Global\\D2R-OpenStash-{:016x}-{key:032x}-e{edition}-{hardcore}\0", dir.volume)
        .encode_utf16()
        .collect();
    // SAFETY: valid terminated name, default security, no thread ownership.
    let (raw, status) = unsafe {
        SetLastError(0);
        let raw = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        (raw, GetLastError())
    };
    if raw.is_null() {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: every successful call returns a fresh owned handle, even on contention.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    if status == ERROR_ALREADY_EXISTS {
        return Err(invalid("This shared stash is already in use. Close the other game and retry."));
    }
    Ok(handle)
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    id: FileId,
    modified: u64,
    bytes: Vec<u8>,
}

fn read_slot(path: &Path, max: usize) -> io::Result<Option<Snapshot>> {
    // Refuse ambiguous case variants even on case-sensitive directories.
    let parent = path.parent().ok_or_else(|| invalid("Missing stash directory."))?;
    let leaf = path.file_name().ok_or_else(|| invalid("Missing stash name."))?;
    let mut present = false;
    for entry in fs::read_dir(parent)? {
        let name = entry?.file_name();
        if name.eq_ignore_ascii_case(leaf) {
            if present || name != leaf {
                return Err(invalid("Ambiguous shared stash name."));
            }
            present = true;
        }
    }

    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let opened = OpenOptions::new().read(true).share_mode(1).custom_flags(OPEN_REPARSE_POINT).open(path);
    let file = match opened {
        Err(e) if !present && e.raw_os_error() == Some(2) => return Ok(None), // ERROR_FILE_NOT_FOUND
        Ok(_) if !present => return Err(invalid("Unexpected shared stash alias or concurrent creation.")),
        other => other?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || linked(&meta) || meta.len() > max as u64 {
        return Err(invalid("Unsafe or oversized shared stash."));
    }
    single_file(&file)?;
    let id = file_id(&file)?;
    let mut bytes = Vec::new();
    (&file).take(meta.len()).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    single_file(&file)?;
    if bytes.len() as u64 != meta.len() || meta.len() != after.len() || meta.last_write_time() != after.last_write_time() {
        return Err(invalid("The shared stash changed while reading."));
    }
    Ok(Some(Snapshot { id, modified: meta.last_write_time(), bytes }))
}

pub(super) struct StashSlot {
    character: PathBuf,
    path: PathBuf,
    max: usize,
    snapshot: Option<Snapshot>,
    _reservation: Reservation,
    directories: Vec<File>,
}

impl StashSlot {
    /// Caller supplies the identity from the admitted native_image, never a roster hint.
    pub(super) fn acquire(character: &Path, identity: &Identity, max_bytes: usize) -> io::Result<Self> {
        let hardcore = identity.mode & 4 != 0;
        let leaf = if identity.mode & !0x44 == 0 && character.is_absolute() {
            stash_filename(identity.edition, hardcore)
        } else {
            None
        }
        .ok_or_else(|| invalid("A local 3.4 character (edition 1, 2, or 3) is required for shared stash access."))?;
        let directories = guard_save_path(character)?;
        let dir = directories.last().ok_or_else(|| invalid("Missing shared stash directory."))?;
        let path = character.with_file_name(leaf);
        let reservation = reserve(&file_id(dir)?, identity.edition, hardcore)?;
        let snapshot = read_slot(&path, max_bytes)?;
        Ok(Self { character: character.to_owned(), path, max: max_bytes, snapshot, _reservation: reservation, directories })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn bytes(&self) -> Option<&[u8]> {
        self.snapshot.as_ref().map(|s| s.bytes.as_slice())
    }

    fn reread(&self) -> io::Result<Option<Snapshot>> {
        // Recheck the route as well as retaining the original handles. A
        // drive mapping can change without renaming the original directory.
        let current = guard_save_path(&self.character)?;
        if current.len() != self.directories.len() {
            return Err(invalid("The shared stash directory changed."));
        }
        for (now, held) in current.iter().zip(&self.directories) {
            if file_id(now)? != file_id(held)? {
                return Err(invalid("The shared stash directory changed."));
            }
        }
        read_slot(&self.path, self.max)
    }

    pub(super) fn check_unchanged(&self) -> io::Result<()> {
        if self.reread()? != self.snapshot {
            return Err(invalid("The shared stash changed outside this game."));
        }
        Ok(())
    }

    pub(super) fn refresh_after_write(&mut self, expected: Option<&[u8]>) -> io::Result<()> {
        let next = self.reread()?;
        if next.as_ref().map(|s| s.bytes.as_slice()) != expected {
            return Err(invalid("The shared stash does not match the paired save."));
        }
        self.snapshot = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "d2r-stash-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn acquire(&self, mode: u8) -> io::Result<StashSlot> {
            StashSlot::acquire(&self.0.join("Hero.d2s"), &identity(mode), 4)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // The Unix reservations leave their lock files (named by this directory's identity) behind.
            #[cfg(unix)]
            if let Some(id) = File::open(&self.0).ok().and_then(|dir| file_id(&dir).ok()) {
                for (edition, hardcore) in (0..=4).flat_map(|edition| [(edition, false), (edition, true)]) {
                    if let Ok(path) = lock_path(&id, edition, hardcore) {
                        let _ = fs::remove_file(path);
                    }
                }
            }
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn identity(mode: u8) -> Identity {
        Identity { name: "Hero".into(), class: 3, created: 1, edition: 3, mode }
    }

    #[test]
    fn editions_use_separate_shared_stash_files_without_fallback() {
        let d = Scratch::new();
        fs::write(d.0.join(EXPANSION_SOFT), b"lod").unwrap();
        for edition in [0, 4] {
            let other = Identity { edition, ..identity(0) };
            assert!(StashSlot::acquire(&d.0.join("Hero.d2s"), &other, 4).is_err());
        }
        assert!(d.acquire(1).is_err());
        // Edition 3 does not fall back to Edition 2's SharedStashSoftCoreV2.d2i.
        let rotw_sc = d.acquire(0).unwrap();
        assert_eq!(rotw_sc.path(), d.0.join(SOFT));
        assert_eq!(rotw_sc.bytes(), None);
        assert!(!d.0.join(SOFT).exists());
        // Edition 2 reads SharedStashSoftCoreV2.d2i independently of Edition 3's reservation.
        let lod_sc = StashSlot::acquire(&d.0.join("LodHero.d2s"), &Identity { edition: 2, ..identity(0) }, 4).unwrap();
        assert_eq!(lod_sc.path(), d.0.join(EXPANSION_SOFT));
        assert_eq!(lod_sc.bytes(), Some(&b"lod"[..]));
        // Edition 1 uses its own Classic shared stash file independently of Editions 2 & 3.
        let classic_sc = StashSlot::acquire(&d.0.join("ClassicHero.d2s"), &Identity { edition: 1, ..identity(0) }, 4).unwrap();
        assert_eq!(classic_sc.path(), d.0.join(CLASSIC_SOFT));
        assert_eq!(classic_sc.bytes(), None);
        let classic_hc = StashSlot::acquire(&d.0.join("ClassicHc.d2s"), &Identity { edition: 1, ..identity(4) }, 4).unwrap();
        assert_eq!(classic_hc.path(), d.0.join(CLASSIC_HARD));
        let lod_hc = StashSlot::acquire(&d.0.join("LodHc.d2s"), &Identity { edition: 2, ..identity(4) }, 4).unwrap();
        assert_eq!(lod_hc.path(), d.0.join(EXPANSION_HARD));
    }

    #[test]
    fn mode_reservation_survives_initialization_and_releases_on_drop() {
        let d = Scratch::new();
        let other = || StashSlot::acquire(&d.0.join("Other.d2s"), &identity(0x40), 4);
        let mut sc = d.acquire(0).unwrap();
        let hc = d.acquire(4).unwrap();
        assert_eq!(sc.path(), d.0.join(SOFT));
        assert_eq!(hc.path(), d.0.join(HARD));
        assert!(other().is_err());
        assert!(d.acquire(0x44).is_err());
        let alias = fs::canonicalize(&d.0).unwrap().join("Other.d2s");
        assert!(StashSlot::acquire(&alias, &identity(0), 4).is_err());
        sc.check_unchanged().unwrap();
        fs::write(sc.path(), b"").unwrap();
        assert!(sc.check_unchanged().is_err());
        assert!(sc.refresh_after_write(None).is_err());
        sc.refresh_after_write(Some(b"")).unwrap();
        assert_eq!(sc.bytes(), Some(&b""[..]));
        assert!(other().is_err());
        hc.check_unchanged().unwrap();
        drop(sc);
        other().unwrap().check_unchanged().unwrap();
        StashSlot::acquire(&alias, &identity(0), 4).unwrap();
    }

    // Unix: the reservation is an advisory lock on a per-directory lock file.
    #[cfg(unix)]
    #[test]
    fn a_second_acquire_is_refused_while_the_first_lives_and_the_drop_releases_it() {
        let d = Scratch::new();
        let first = d.acquire(0).unwrap();
        let refused = d.acquire(0).err().expect("a second softcore hero took the held stash");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
        assert!(refused.to_string().contains("shared stash is already in use"), "{refused}");
        // The other death mode of the same folder is a separate reservation.
        let hard = d.acquire(4).unwrap();
        assert_eq!(hard.path(), d.0.join(HARD));
        drop(first);
        d.acquire(0).unwrap();
        drop(hard);
    }

    #[cfg(unix)]
    #[test]
    fn file_identity_is_device_and_inode_and_a_hard_linked_stash_is_refused() {
        let d = Scratch::new();
        let stash = d.0.join(SOFT);
        fs::write(&stash, b"s").unwrap();
        let (a, b) = (File::open(&stash).unwrap(), File::open(&stash).unwrap());
        assert!(file_id(&a).unwrap() == file_id(&b).unwrap());
        assert!(file_id(&a).unwrap() != file_id(&File::open(&d.0).unwrap()).unwrap());
        single_file(&a).unwrap();
        assert!(single_file(&File::open(&d.0).unwrap()).is_err(), "a directory is not a stash file");
        fs::hard_link(&stash, d.0.join("alias.d2i")).unwrap();
        let err = single_file(&a).unwrap_err();
        assert!(err.to_string().contains("one unaliased file"), "{err}");
        assert!(d.acquire(0).is_err(), "acquire reads the stash and refuses the alias");
    }

    use std::time::{Duration, Instant};

    const CHILD_DIR: &str = "D2R_STASH_SLOT_TEST_CHILD";
    const POLL: Duration = Duration::from_millis(10);

    #[test]
    #[ignore = "helper for shared_stash_across_processes"]
    fn hold_softcore_until_exit() {
        let Some(leaf) = std::env::var_os(CHILD_DIR) else { return };
        let suffix = leaf.to_str().unwrap().strip_prefix("d2r-stash-").unwrap();
        let (owner, tag) = suffix.split_once('-').unwrap();
        let owner = owner.parse::<u32>().unwrap();
        let tag = tag.parse::<usize>().unwrap();
        assert_ne!(owner, std::process::id());
        let dir = std::env::temp_dir().join(format!("d2r-stash-{owner}-{tag}"));
        let sc = StashSlot::acquire(&dir.join("Hero.d2s"), &identity(0), 4).unwrap();
        assert_eq!(sc.path(), dir.join(SOFT));
        fs::create_dir(dir.join("ready")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !dir.join("finish").is_dir() {
            assert!(Instant::now() < deadline, "parent did not signal finish");
            std::thread::sleep(POLL);
        }
        // Only process teardown should close the reservation in this helper.
        std::mem::forget(sc);
    }

    struct Holder(std::process::Child);

    impl Drop for Holder {
        fn drop(&mut self) {
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline && matches!(self.0.try_wait(), Ok(None)) {
                    std::thread::sleep(POLL);
                }
            }
        }
    }

    #[test]
    #[ignore = "spawns a second test process"]
    fn shared_stash_across_processes() {
        use std::process::Command;

        let d = Scratch::new();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact", "open_game::stash_slot::tests::hold_softcore_until_exit", "--test-threads=1"])
            .env(CHILD_DIR, d.0.file_name().unwrap());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = Holder(command.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);
        while !d.0.join("ready").is_dir() {
            if let Some(status) = child.0.try_wait().unwrap() {
                panic!("stash holder exited before ready: {status}");
            }
            assert!(Instant::now() < deadline, "stash holder never became ready");
            std::thread::sleep(POLL);
        }

        let other = || {
            let id = Identity { name: "Other".into(), ..identity(0) };
            StashSlot::acquire(&d.0.join("Other.d2s"), &id, 4)
        };
        let err = other().err().expect("second softcore hero acquired the shared stash");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("shared stash is already in use"), "{err}");
        let hard = Identity { name: "Hardy".into(), ..identity(4) };
        let hc = StashSlot::acquire(&d.0.join("Hardy.d2s"), &hard, 4).unwrap();
        assert_eq!(hc.path(), d.0.join(HARD));
        assert!(child.0.try_wait().unwrap().is_none());
        fs::create_dir(d.0.join("finish")).unwrap();
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success(), "stash holder failed: {status}");
                break;
            }
            assert!(Instant::now() < deadline, "stash holder did not exit");
            std::thread::sleep(POLL);
        }
        let sc = other().unwrap();
        assert_eq!(sc.path(), d.0.join(SOFT));
        hc.check_unchanged().unwrap();
    }

    #[test]
    fn detect_replacement_content_deletion_and_failed_refresh() {
        let d = Scratch::new();
        let path = d.0.join(SOFT);
        fs::write(&path, b"gold").unwrap();
        let mut slot = d.acquire(0).unwrap();
        fs::rename(&path, d.0.join("previous")).unwrap();
        fs::write(&path, b"gold").unwrap();
        assert!(slot.check_unchanged().is_err());
        slot.refresh_after_write(Some(b"gold")).unwrap();
        slot.check_unchanged().unwrap();
        fs::write(&path, b"new!").unwrap();
        assert!(slot.check_unchanged().is_err());
        assert!(slot.refresh_after_write(Some(b"oops")).is_err());
        assert_eq!(slot.bytes(), Some(&b"gold"[..]));
        slot.refresh_after_write(Some(b"new!")).unwrap();
        fs::write(&path, b"large").unwrap();
        assert!(slot.refresh_after_write(Some(b"large")).is_err());
        fs::remove_file(&path).unwrap();
        assert!(slot.check_unchanged().is_err());
        slot.refresh_after_write(None).unwrap();
        slot.check_unchanged().unwrap();
    }

    #[test]
    fn unsafe_siblings_and_aliases_fail_closed_without_leaking_a_reservation() {
        let d = Scratch::new();
        let path = d.0.join(SOFT);
        fs::create_dir(&path).unwrap();
        assert!(d.acquire(0).is_err());
        fs::remove_dir(&path).unwrap();
        fs::write(&path, b"large").unwrap();
        assert!(d.acquire(0).is_err());
        fs::write(&path, b"ok").unwrap();
        let slot = d.acquire(0).unwrap();
        fs::hard_link(&path, d.0.join(HARD)).unwrap();
        assert!(slot.check_unchanged().is_err());
        assert!(d.acquire(4).is_err());
        drop(slot);
        assert!(d.acquire(0).is_err());
        fs::remove_file(d.0.join(HARD)).unwrap();
        d.acquire(0).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(d.0.join(SOFT.to_ascii_lowercase()), b"ok").unwrap();
        assert!(d.acquire(0).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn reject_junction_at_parent_or_leaf() {
        let d = Scratch::new();
        let target = Scratch::new();
        for leaf in ["redirect", SOFT] {
            let link = d.0.join(leaf);
            super::super::test_junction::create(&link, &target.0);
            let hero = if leaf == SOFT { d.0.join("Hero.d2s") } else { link.join("Hero.d2s") };
            assert!(StashSlot::acquire(&hero, &identity(0), 4).is_err());
            fs::remove_dir(&link).unwrap();
        }
        assert_eq!(fs::read_dir(&target.0).unwrap().count(), 0);
    }
}
