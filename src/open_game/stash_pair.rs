//! Caller owns BOTH slots through recovery and every commit. The journal is
//! stash-wide: logging in as a different hero must not bypass a pending pair.
//! Before publication the old files are authoritative. After publication the
//! only decision is redo, including after an I/O error. Never undo a death.
use super::{D2R_UPLOAD_LIMIT, Staged, TxtSaveTables, guard_save_path, invalid, linked, native_image, sibling};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const MAGIC: &[u8] = b"D2PAIR01";
// Local allocation ceiling, independent of the character upload limit.
const STASH_MAX: usize = 64 * 1024 * 1024;
const CHAR_MAX: usize = D2R_UPLOAD_LIMIT as usize - 1;
const LOG_MAX: usize = 2 * STASH_MAX + 3 * CHAR_MAX + 4096;

struct Paths<'a> {
    hero: &'a Path,
    stash: &'a Path,
    backup: PathBuf,
    log: PathBuf,
    _guards: Vec<fs::File>,
}

impl<'a> Paths<'a> {
    fn new(hero: &'a Path, stash: &'a Path) -> io::Result<Self> {
        if hero.parent() != stash.parent()
            || !stash.extension().is_some_and(|e| e.eq_ignore_ascii_case("d2i"))
            || [hero, stash]
                .iter()
                .any(|p| p.file_name().is_none_or(|n| n.as_encoded_bytes().contains(&b':')))
        {
            return Err(invalid("invalid offline save pair paths"));
        }
        Ok(Self {
            hero,
            stash,
            backup: sibling(hero, "bak"),
            log: sibling(stash, "pair"),
            _guards: guard_save_path(hero)?,
        })
    }
}

fn read(path: &Path, max: usize) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(m) if !m.is_file() || linked(&m) || m.len() > max as u64 => return Err(invalid("unsafe offline save file")),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut opts = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(1).custom_flags(0x0020_0000); // OPEN_REPARSE_POINT
    }
    let file = opts.read(true).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || linked(&meta) {
        return Err(invalid("offline save is no longer a plain file"));
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(invalid("oversized offline save file"));
    }
    Ok(Some(bytes))
}

// CRC-64/ECMA for accidental corruption. Never interpret stored names as paths.
fn crc(data: &[u8]) -> u64 {
    const TABLE: [u64; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut v = (i as u64) << 56;
            let mut n = 0;
            while n < 8 {
                v = (v << 1) ^ if v >> 63 == 0 { 0 } else { 0x42f0_e1eb_a9ea_3693 };
                n += 1;
            }
            table[i] = v;
            i += 1;
        }
        table
    };
    data.iter()
        .fold(0, |v, b| (v << 8) ^ TABLE[((v >> 56) as u8 ^ b) as usize])
}

struct Intent<'a> {
    old: &'a [u8],
    new: &'a [u8],
    backup: Option<&'a [u8]>,
    before: Option<&'a [u8]>,
    after: &'a [u8],
}

impl<'a> Intent<'a> {
    fn validate(&self, tables: &TxtSaveTables) -> io::Result<()> {
        let old = native_image(self.old, tables).map_err(invalid)?;
        let new = native_image(self.new, tables).map_err(invalid)?;
        if old.identity != new.identity || (old.dead_hardcore && !new.dead_hardcore) {
            return Err(invalid("invalid paired character replacement"));
        }
        if let Some(bak) = self.backup {
            if native_image(bak, tables).map_err(invalid)?.identity != old.identity {
                return Err(invalid("unrelated paired character backup"));
            }
        }
        for image in [self.before, Some(self.after)].into_iter().flatten() {
            if image.is_empty() || image.len() > STASH_MAX {
                return Err(invalid("invalid shared stash length"));
            }
            let stash = d2_save::stash::Stash::parse_native(image, tables)?;
            if stash.encode_native(tables)?.as_slice() != image {
                return Err(invalid("shared stash did not round-trip exactly"));
            }
        }
        Ok(())
    }

    fn encode(&self, paths: &Paths<'_>) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        for field in [
            paths.hero.file_name().unwrap().as_encoded_bytes(),
            paths.stash.file_name().unwrap().as_encoded_bytes(),
            self.old,
            self.new,
            self.backup.unwrap_or_default(),
            self.before.unwrap_or_default(),
            self.after,
        ] {
            out.extend_from_slice(&(field.len() as u64).to_le_bytes());
            out.extend_from_slice(field);
        }
        out.extend_from_slice(&crc(&out).to_le_bytes());
        out
    }

    fn decode(paths: &Paths<'_>, bytes: &'a [u8]) -> io::Result<Self> {
        let bad = || invalid("corrupt or mismatched paired save journal");
        let (body, check) = bytes
            .split_at_checked(bytes.len().checked_sub(8).ok_or_else(bad)?)
            .ok_or_else(bad)?;
        if check != crc(body).to_le_bytes() {
            return Err(bad());
        }
        let mut rest = body.strip_prefix(MAGIC).ok_or_else(bad)?;
        let mut field = || -> io::Result<&'a [u8]> {
            let (len, data) = rest.split_at_checked(8).ok_or_else(bad)?;
            let n = usize::try_from(u64::from_le_bytes(len.try_into().unwrap())).map_err(|_| bad())?;
            let (value, tail) = data.split_at_checked(n).ok_or_else(bad)?;
            rest = tail;
            Ok(value)
        };
        if field()? != paths.hero.file_name().unwrap().as_encoded_bytes()
            || field()? != paths.stash.file_name().unwrap().as_encoded_bytes()
        {
            return Err(bad());
        }
        let old = field()?;
        let new = field()?;
        let backup = field()?;
        let before = field()?;
        let after = field()?;
        if !rest.is_empty() {
            return Err(bad());
        }
        Ok(Self {
            old,
            new,
            backup: (!backup.is_empty()).then_some(backup),
            before: (!before.is_empty()).then_some(before),
            after,
        })
    }

    fn files<'b>(&'b self, paths: &'b Paths<'_>) -> [Change<'b>; 3] {
        let backup = if self.old == self.new {
            self.backup.unwrap_or(self.old)
        } else {
            self.old
        };
        [
            Change {
                path: &paths.backup,
                old: self.backup,
                new: backup,
                max: CHAR_MAX,
            },
            Change {
                path: paths.hero,
                old: Some(self.old),
                new: self.new,
                max: CHAR_MAX,
            },
            Change {
                path: paths.stash,
                old: self.before,
                new: self.after,
                max: STASH_MAX,
            },
        ]
    }
}

struct Change<'a> {
    path: &'a Path,
    old: Option<&'a [u8]>,
    new: &'a [u8],
    max: usize,
}

fn expect(path: &Path, max: usize, wanted: Option<&[u8]>) -> io::Result<()> {
    if read(path, max)?.as_deref() != wanted {
        return Err(invalid(format!("{} changed during paired save", path.display())));
    }
    Ok(())
}

fn scratch(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    sibling(path, &format!("pair-{}-{id}.tmp", std::process::id()))
}

fn stage(path: &Path, bytes: &[u8]) -> io::Result<Staged> {
    // An orphan after a crash is inert. Never adopt or delete it on restart.
    loop {
        match Staged::new(scratch(path), bytes) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            result => return result,
        }
    }
}

#[cfg(windows)]
fn install(stage: &mut Staged, path: &Path, replace: bool) -> io::Result<()> {
    move_through(stage.0.as_ref().unwrap(), path, replace)?;
    stage.0 = None;
    Ok(())
}

#[cfg(windows)]
fn move_through(source: &Path, path: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain([0]).collect()
    }
    let from = wide(source);
    let to = wide(path);
    // WRITE_THROUGH plus REPLACE_EXISTING only for a checked, present file.
    // SAFETY: both terminated buffers live for the duration of this call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 8 | u32::from(replace)) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn sync_parent(path: &Path) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::File::open(dir)?.sync_all()
}

#[cfg(not(windows))]
fn install(stage: &mut Staged, path: &Path, replace: bool) -> io::Result<()> {
    if replace {
        stage.install(path)?;
    } else {
        fs::hard_link(stage.0.as_ref().unwrap(), path)?;
    }
    sync_parent(path)
}

// Only a prefix of backup -> character -> stash may be installed. Ignore
// unchanged entries when locating that prefix. Check all three before writing.
fn apply(paths: &Paths<'_>, intent: Intent<'_>, journal: &[u8], recovering: bool) -> io::Result<()> {
    let files = intent.files(paths);
    let mut pending = Vec::new();
    for file in &files {
        let current = read(file.path, file.max)?;
        if current.as_deref() == file.old {
            if file.old != Some(file.new) {
                pending.push((file, stage(file.path, file.new)?));
            }
        } else if !recovering || !pending.is_empty() || current.as_deref() != Some(file.new) {
            return Err(invalid(format!(
                "unexpected paired save state at {}",
                file.path.display()
            )));
        }
    }
    if !recovering {
        let mut log = stage(&paths.log, journal)?;
        for file in &files {
            expect(file.path, file.max, file.old)?;
        }
        expect(log.0.as_ref().unwrap(), LOG_MAX, Some(journal))?;
        install(&mut log, &paths.log, false)?;
    }
    for (file, mut staged) in pending {
        expect(&paths.log, LOG_MAX, Some(journal))?;
        expect(staged.0.as_ref().unwrap(), file.max, Some(file.new))?;
        expect(file.path, file.max, file.old)?;
        install(&mut staged, file.path, file.old.is_some())?;
    }
    for file in &files {
        expect(file.path, file.max, Some(file.new))?;
    }
    expect(&paths.log, LOG_MAX, Some(journal))?;
    #[cfg(windows)]
    {
        // Durably retire the decision before another hero can use this stash.
        // A crash during cleanup leaves only an inert, uniquely named file.
        loop {
            let retired = scratch(&paths.log);
            match move_through(&paths.log, &retired, false) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => result?,
            }
            if expect(&retired, LOG_MAX, Some(journal)).is_ok() {
                let _ = fs::remove_file(retired);
            }
            break;
        }
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(&paths.log)?;
        sync_parent(&paths.log)?;
    }
    Ok(())
}

/// Both stash slices are complete disk images, including opaque Chronicle data.
/// The caller validates the replacement and maintains sticky hardcore death
/// across failed checkpoints. A pending journal must be recovered before play.
pub(super) fn commit(
    character: &Path,
    stash: &Path,
    old_character: &[u8],
    old_stash: Option<&[u8]>,
    new_character: &[u8],
    new_stash: &[u8],
    tables: &TxtSaveTables,
) -> io::Result<()> {
    let paths = Paths::new(character, stash)?;
    expect(&paths.log, LOG_MAX, None)?;
    let backup = read(&paths.backup, CHAR_MAX)?;
    let intent = Intent {
        old: old_character,
        new: new_character,
        backup: backup.as_deref(),
        before: old_stash,
        after: new_stash,
    };
    intent.validate(tables)?;
    let journal = intent.encode(&paths);
    if journal.len() > LOG_MAX {
        return Err(invalid("oversized paired save journal"));
    }
    apply(&paths, intent, &journal, false)
}

/// Run before reading either upload. Failure retains the evidence and blocks login.
pub(super) fn recover(character: &Path, stash: &Path, tables: &TxtSaveTables) -> io::Result<()> {
    let paths = Paths::new(character, stash)?;
    let Some(journal) = read(&paths.log, LOG_MAX)? else {
        return Ok(());
    };
    let intent = Intent::decode(&paths, &journal)?;
    intent.validate(tables)?;
    apply(&paths, intent, &journal, true)
}

#[cfg(test)]
pub(super) fn encode_journal(
    character: &Path,
    stash: &Path,
    old_character: &[u8],
    new_character: &[u8],
    backup: Option<&[u8]>,
    before_stash: Option<&[u8]>,
    after_stash: &[u8],
    tables: &TxtSaveTables,
) -> io::Result<Vec<u8>> {
    let paths = Paths::new(character, stash)?;
    let intent = Intent {
        old: old_character,
        new: new_character,
        backup,
        before: before_stash,
        after: after_stash,
    };
    intent.validate(tables)?;
    Ok(intent.encode(&paths))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn stash(gold: u32) -> Vec<u8> {
        let mut stash = d2_save::stash::Stash::empty();
        stash.pages[0].gold = gold;
        stash.encode_native(&TxtSaveTables::default()).unwrap()
    }

    fn before_image() -> &'static [u8] {
        static IMAGE: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| stash(10));
        &IMAGE
    }

    fn after_image() -> &'static [u8] {
        static IMAGE: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| stash(20));
        &IMAGE
    }

    fn hero(len: usize) -> Vec<u8> {
        // Same empty v105 lists as open_game::tests::native. No installed data.
        let mut b = vec![0; len];
        b[..4].copy_from_slice(&d2_save::save_header::MAGIC);
        b[4..8].copy_from_slice(&105u32.to_le_bytes());
        b[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        b[0x14] = 4;
        b[0x18..0x1c].copy_from_slice(&[7, 16, 30, 42]);
        b[0x1c..0x20].copy_from_slice(&123456u32.to_le_bytes());
        b[0xf8] = 3;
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

    fn fixture(before: Option<&[u8]>, test: impl FnOnce(&Paths<'_>, &TxtSaveTables)) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "stash-pair-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        {
            let h = dir.join("hero.d2s");
            let s = dir.join("shared.d2i");
            let p = Paths::new(&h, &s).unwrap();
            fs::write(&h, hero(960)).unwrap();
            if let Some(bytes) = before {
                fs::write(&s, bytes).unwrap();
            }
            test(&p, &TxtSaveTables::default());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    fn journal(p: &Paths<'_>, before: Option<&[u8]>) {
        let bytes = Intent {
            old: &hero(960),
            new: &hero(980),
            backup: None,
            before,
            after: after_image(),
        }
        .encode(p);
        fs::write(&p.log, bytes).unwrap();
    }

    fn complete(p: &Paths<'_>) {
        assert_eq!(fs::read(p.hero).unwrap(), hero(980));
        assert_eq!(fs::read(&p.backup).unwrap(), hero(960));
        assert_eq!(fs::read(p.stash).unwrap(), after_image());
        assert!(!p.log.try_exists().unwrap());
    }

    #[test]
    fn create_replace_and_replay_keep_last_distinct_backup() {
        for before in [None, Some(before_image())] {
            fixture(before, |p, t| {
                fs::write(&p.backup, hero(930)).unwrap();
                commit(p.hero, p.stash, &hero(960), before, &hero(980), after_image(), t).unwrap();
                complete(p);
                commit(p.hero, p.stash, &hero(980), Some(after_image()), &hero(980), after_image(), t).unwrap();
                complete(p);
            });
        }
    }

    #[test]
    fn redo_every_durable_boundary_including_first_creation() {
        for before in [None, Some(before_image())] {
            for n in 0..=3 {
                fixture(before, |p, t| {
                    journal(p, before);
                    if n >= 1 {
                        fs::write(&p.backup, hero(960)).unwrap();
                    }
                    if n >= 2 {
                        fs::write(p.hero, hero(980)).unwrap();
                    }
                    if n >= 3 {
                        fs::write(p.stash, after_image()).unwrap();
                    }
                    recover(p.hero, p.stash, t).unwrap();
                    recover(p.hero, p.stash, t).unwrap();
                    complete(p);
                });
            }
        }
    }

    #[test]
    fn cold_admission_replays_only_published_stash_discoveries_and_keeps_distinct_backup() {
        use crate::open_game::{NativeAdmission, OpenGame};
        use d2_save::stash::{ChronicleEntry, ChronicleKind, Stash};

        // Same character bytes and an older distinct backup leave just one
        // effective write. Crash before publication, before or after that
        // write, or after retiring the decision but before deleting it.
        for point in ["staged", "published", "installed", "retired"] {
            fixture(None, |fixture_paths, tables| {
                let hero_path = fixture_paths.hero;
                let stash_path = hero_path.with_file_name("ModernSharedStashHardCoreV2.d2i");
                let p = Paths::new(hero_path, &stash_path).unwrap();
                let game = OpenGame::synthetic_ticket(hero_path.to_owned());
                let unchanged = game.save.as_slice();
                let backup = hero(930);
                fs::write(hero_path, unchanged).unwrap();
                fs::write(&p.backup, &backup).unwrap();

                let mut stash = Stash::empty();
                let first = ChronicleEntry {
                    kind: ChronicleKind::Set,
                    id: 17,
                    source: 0x9234,
                    minutes: 0x0134_5678,
                };
                assert!(stash.record_discovery(first).unwrap());
                let before = stash.encode_native(tables).unwrap();
                assert!(stash.record_discovery(ChronicleEntry {
                    kind: ChronicleKind::Unique,
                    id: 17,
                    source: 0xab21,
                    minutes: 0x0123_4567,
                }).unwrap());
                let after = stash.encode_native(tables).unwrap();
                assert_ne!(before, after);
                let journal = Intent {
                    old: unchanged,
                    new: unchanged,
                    backup: Some(&backup),
                    before: Some(&before),
                    after: &after,
                }.encode(&p);
                let installed = matches!(point, "installed" | "retired");
                fs::write(p.stash, if installed { &after } else { &before }).unwrap();
                let orphan = scratch(&p.log);
                let inert = matches!(point, "staged" | "retired");
                fs::write(if inert { &orphan } else { &p.log }, &journal).unwrap();

                let expected = if point == "staged" { &before } else { &after };
                for _ in 0..2 {
                    let cold = OpenGame::synthetic_ticket(hero_path.to_owned());
                    let _admission = NativeAdmission::acquire_shared_fixture(&cold).unwrap();
                    assert_eq!(cold.sink.shared_upload().unwrap().as_slice(), expected.as_slice(), "{point}");
                    assert_eq!(fs::read(p.stash).unwrap().as_slice(), expected.as_slice());
                    assert_eq!(fs::read(hero_path).unwrap(), unchanged);
                    assert_eq!(fs::read(&p.backup).unwrap(), backup);
                    assert!(!p.log.try_exists().unwrap());
                    if inert {
                        assert_eq!(fs::read(&orphan).unwrap(), journal);
                    }
                    assert_eq!(fs::read_dir(hero_path.parent().unwrap()).unwrap().count(), if inert { 4 } else { 3 });
                }
            });
        }
    }

    #[test]
    fn stale_commit_rolls_back_staging_and_keeps_old_pair() {
        fixture(Some(before_image()), |p, t| {
            fs::write(&p.backup, hero(930)).unwrap();
            for (old, stash) in [
                (hero(960), None),
                (hero(950), Some(before_image())),
                (hero(960), Some(after_image())),
            ] {
                assert!(commit(p.hero, p.stash, &old, stash, &hero(980), after_image(), t).is_err());
                assert_eq!(fs::read_dir(p.hero.parent().unwrap()).unwrap().count(), 3);
            }
            assert_eq!(fs::read(p.hero).unwrap(), hero(960));
            assert_eq!(fs::read(p.stash).unwrap(), before_image());
            assert_eq!(fs::read(&p.backup).unwrap(), hero(930));
        });
    }

    #[test]
    fn conflicts_corruption_and_wrong_hero_block_all_publication() {
        fixture(Some(before_image()), |p, t| {
            journal(p, Some(before_image()));
            let original = fs::read(&p.log).unwrap();
            let other = p.hero.with_file_name("other.d2s");
            fs::write(&other, hero(960)).unwrap();
            assert!(recover(&other, p.stash, t).is_err());
            for path in [p.hero, p.stash, p.backup.as_path()] {
                let prior = read(path, STASH_MAX).unwrap();
                fs::write(path, b"external").unwrap();
                assert!(recover(p.hero, p.stash, t).is_err());
                assert_eq!(fs::read(path).unwrap(), b"external");
                assert_eq!(fs::read(&p.log).unwrap(), original);
                if let Some(data) = prior {
                    fs::write(path, data).unwrap();
                } else {
                    fs::remove_file(path).unwrap();
                }
            }
            fs::write(p.stash, after_image()).unwrap(); // impossible prefix
            assert!(recover(p.hero, p.stash, t).is_err());
            fs::write(p.stash, before_image()).unwrap();
            let mut damaged = original.clone();
            damaged[90] ^= 1;
            for bad in [&damaged[..], &original[..7], &original[..original.len() - 1]] {
                fs::write(&p.log, bad).unwrap();
                assert!(recover(p.hero, p.stash, t).is_err());
                assert_eq!(fs::read(&p.log).unwrap(), bad);
            }
            assert!(!p.backup.try_exists().unwrap());
            assert_eq!(fs::read(p.hero).unwrap(), hero(960));
            assert_eq!(fs::read(p.stash).unwrap(), before_image());
        });
    }

    #[test]
    fn invalid_stash_blocks_commit_and_crc_valid_recovery_without_writes() {
        let mut bad = stash(30);
        bad[0] ^= 1; // Corrupt the native magic before computing the journal CRC.
        for (before, after) in [(bad.as_slice(), after_image()), (before_image(), bad.as_slice())] {
            fixture(Some(before), |p, t| {
                let old = hero(960);
                let new = hero(980);
                let unchanged = || {
                    assert_eq!(fs::read(p.hero).unwrap(), old);
                    assert_eq!(fs::read(p.stash).unwrap(), before);
                    assert!(!p.backup.try_exists().unwrap());
                };
                assert!(commit(p.hero, p.stash, &old, Some(before), &new, after, t).is_err());
                unchanged();
                assert!(!p.log.try_exists().unwrap());

                let journal = Intent {
                    old: &old,
                    new: &new,
                    backup: None,
                    before: Some(before),
                    after,
                }
                .encode(p);
                Intent::decode(p, &journal).unwrap();
                fs::write(&p.log, &journal).unwrap();
                assert!(recover(p.hero, p.stash, t).is_err());
                unchanged();
                assert_eq!(fs::read(&p.log).unwrap(), journal);
                assert_eq!(fs::read_dir(p.hero.parent().unwrap()).unwrap().count(), 3);
            });
        }
    }

    fn discovery_images(padded: bool) -> (Vec<u8>, Vec<u8>) {
        // Build every section independently of the stash encoder. Keep the next
        // page intact so a short record cannot borrow its first magic byte.
        fn image(padded: bool, malformed: bool) -> Vec<u8> {
            let mut out = Vec::new();
            for kind in [0u8, 0, 2, 0, 0, 0, 1] {
                let mut header = [0u8; 64];
                header[..12].copy_from_slice(&[0x55, 0xaa, 0x55, 0xaa, 2, 0, 0, 0, 105, 0, 0, 0]);
                header[20] = kind;
                if kind != 2 {
                    header[16] = 68;
                    out.extend(header);
                    out.extend(*b"JM\0\0");
                    continue;
                }
                // Compact: nine of ten bytes. Padded: even treating the entire
                // opaque tail as rows gives only 74 bytes for eight discoveries.
                let short = malformed && !padded;
                header[16] = if padded { 158 } else if short { 93 } else { 94 };
                out.extend(header);
                out.extend([0xc0, 0xed, 0xea, 0xc0, 1, 0]);
                out.extend([0, 0, if malformed && padded { 8 } else { 1 }, 0, 0, 0]);
                out.extend([0; 8]);
                out.extend([120, 0, 0, 0, 0x34, 0x12, 0x78, 0x56, 0x34]);
                if !short {
                    out.push(1);
                }
                if padded {
                    out.extend(0x80u8..=0xbf);
                }
            }
            out
        }

        (image(padded, false), image(padded, true))
    }

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/open_game/_hook_stash_pair_tests.rs"));

    #[test]
    fn cold_replay_changes_same_length_hero_and_requires_fresh_roster_ticket() {
        use crate::open_game::{NativeAdmission, OpenGame, SaveSink, Target};
        static TABLES: std::sync::LazyLock<TxtSaveTables> = std::sync::LazyLock::new(TxtSaveTables::default);

        fixture(None, |paths, tables| {
            let stash = paths.hero.with_file_name("ModernSharedStashHardCoreV2.d2i");
            let p = Paths::new(paths.hero, &stash).unwrap();
            let stale = OpenGame::synthetic_ticket(p.hero.to_owned());
            let old = stale.save.as_slice();
            let mut new = old.to_vec();
            // Change only the opaque suffix and checksum. Metadata length and
            // character identity still match the selected pre-recovery save.
            *new.last_mut().unwrap() ^= 1;
            let sum = d2_save::save_header::checksum(&new);
            new[12..16].copy_from_slice(&sum.to_le_bytes());
            assert_eq!(new.len(), old.len());
            assert_ne!(new.as_slice(), old);
            let (after, _) = discovery_images(false);
            let before = before_image();
            assert_ne!(before, after.as_slice());
            fs::write(p.hero, old).unwrap();
            fs::write(p.stash, before).unwrap();
            let journal = Intent {
                old, new: &new, backup: None, before: Some(before), after: &after,
            }.encode(&p);
            Intent::decode(&p, &journal).unwrap().validate(tables).unwrap();
            fs::write(&p.log, journal).unwrap();

            // Only admission can replay the published decision. It must not
            // attach a refreshed stash to the still-selected old character.
            let error = NativeAdmission::acquire_shared_fixture(&stale).err().unwrap();
            assert_eq!(error.to_string(), "The selected 3.4 save changed. Refresh the character list.");
            assert!(!stale.sink.is_shared());
            assert!(stale.sink.shared_upload().is_err());
            assert_eq!(stale.sink.report().written, 0);
            let recovered = || {
                assert_eq!(fs::read(p.hero).unwrap(), new);
                assert_eq!(fs::read(&p.backup).unwrap(), old);
                assert_eq!(fs::read(p.stash).unwrap(), after);
                assert!(!p.log.try_exists().unwrap());
            };
            recovered();

            // Keep the stale ticket alive. Re-read the roster bytes and bind
            // a new native sink, without rewriting either file or calling recover.
            let save = fs::read(p.hero).unwrap();
            let fresh = OpenGame {
                address: stale.address, port: stale.port, character: stale.character.clone(),
                sink: SaveSink::with_target(p.hero.to_owned(), Target::native(&save, &TABLES)),
                save: std::sync::Arc::new(save),
            };
            let _admission = NativeAdmission::acquire_shared_fixture(&fresh).unwrap();
            assert_eq!(fresh.save.as_slice(), new.as_slice());
            assert_eq!(fresh.sink.shared_upload().unwrap(), after);
            assert!(stale.sink.shared_upload().is_err());
            recovered();
        });
    }

    #[test]
    fn cold_replay_after_backup_or_hero_preserves_unchanged_discovery_stash() {
        use crate::open_game::{NativeAdmission, OpenGame, SaveSink, Target};
        use d2_save::stash::{ChronicleEntry, ChronicleKind, Stash};
        use std::os::windows::fs::OpenOptionsExt;
        static TABLES: std::sync::LazyLock<TxtSaveTables> = std::sync::LazyLock::new(TxtSaveTables::default);

        for hero_installed in [false, true] {
            fixture(None, |paths, tables| {
                let stash = paths.hero.with_file_name("ModernSharedStashHardCoreV2.d2i");
                let p = Paths::new(paths.hero, &stash).unwrap();
                let stale = OpenGame::synthetic_ticket(p.hero.to_owned());
                let old = stale.save.as_slice();
                let prior = hero(930);
                let mut new = old.to_vec();
                *new.last_mut().unwrap() ^= 1;
                let sum = d2_save::save_header::checksum(&new);
                new[12..16].copy_from_slice(&sum.to_le_bytes());
                assert_ne!(old, new.as_slice());
                assert_ne!(old, prior.as_slice());

                let entry = ChronicleEntry {
                    kind: ChronicleKind::Unique, id: 120, source: 3060, minutes: 29_953_760,
                };
                let mut bank = Stash::empty();
                assert!(bank.record_discovery(entry).unwrap());
                let image = bank.encode_native(tables).unwrap();
                let journal = Intent {
                    old, new: &new, backup: Some(&prior), before: Some(&image), after: &image,
                }.encode(&p);
                Intent::decode(&p, &journal).unwrap().validate(tables).unwrap();

                // Publish the decision, install the backup, then stop on either side
                // of the hero rename. The stash has no pending replacement.
                fs::write(p.hero, old).unwrap();
                fs::write(&p.backup, &prior).unwrap();
                fs::write(p.stash, &image).unwrap();
                fs::write(&p.log, &journal).unwrap();
                fs::write(&p.backup, old).unwrap();
                if hero_installed {
                    fs::write(p.hero, &new).unwrap();
                }
                // Byte equality alone cannot detect an unnecessary rewrite.
                let hold = |path: &Path| fs::OpenOptions::new().read(true).share_mode(1).open(path).unwrap();
                let _bank = hold(p.stash);
                let _backup = hold(&p.backup);
                let _hero = hero_installed.then(|| hold(p.hero));
                let check_disk = || {
                    assert_eq!(fs::read(p.hero).unwrap(), new);
                    assert_eq!(fs::read(&p.backup).unwrap(), old);
                    assert_eq!(fs::read(p.stash).unwrap(), image);
                    assert!(!p.log.try_exists().unwrap());
                    assert_eq!(fs::read_dir(p.hero.parent().unwrap()).unwrap().count(), 3);
                };

                // Admission alone must finish replay before rejecting the old ticket.
                let error = NativeAdmission::acquire_shared_fixture(&stale).err().unwrap();
                assert_eq!(error.to_string(), "The selected 3.4 save changed. Refresh the character list.");
                assert!(!stale.sink.is_shared());
                assert!(stale.sink.shared_upload().is_err());
                assert_eq!(stale.sink.report().written, 0);
                check_disk();

                for _ in 0..2 {
                    let save = fs::read(p.hero).unwrap();
                    let fresh = OpenGame {
                        address: stale.address, port: stale.port, character: stale.character.clone(),
                        sink: SaveSink::with_target(p.hero.to_owned(), Target::native(&save, &TABLES)),
                        save: std::sync::Arc::new(save),
                    };
                    let _admission = NativeAdmission::acquire_shared_fixture(&fresh).unwrap();
                    assert_eq!(fresh.save.as_slice(), new.as_slice());
                    let upload = fresh.sink.shared_upload().unwrap();
                    assert_eq!(upload, image);
                    let decoded = Stash::parse_native(&upload, tables).unwrap();
                    assert_eq!(decoded.chronicle_entries().unwrap().as_slice(), &[entry]);
                    assert!(stale.sink.shared_upload().is_err());
                    check_disk();
                }
            });
        }
    }

    #[test]
    fn cold_admission_twice_refuses_corrupt_latest_and_preserves_previous_pair() {
        use crate::open_game::{NativeAdmission, OpenGame};
        use std::os::windows::fs::OpenOptionsExt;

        // fixture owns a new process-unique TEMP directory and synthetic v105
        // character. No roster, installed save directory or network is consulted.
        fixture(None, |paths, tables| {
            let stash = paths.hero.with_file_name("ModernSharedStashHardCoreV2.d2i");
            let p = Paths::new(paths.hero, &stash).unwrap();
            let previous = fs::read(p.hero).unwrap();
            let latest = OpenGame::synthetic_ticket(p.hero.to_owned()).save;
            let before = before_image();
            let after = after_image();
            assert_ne!(previous.as_slice(), latest.as_slice());
            assert_ne!(before, after);
            fs::write(p.stash, before).unwrap();

            // Fail only the last replacement after publication and rotation.
            {
                let _deny_delete = fs::OpenOptions::new().read(true).share_mode(1).open(p.stash).unwrap();
                let error = commit(
                    p.hero, p.stash, &previous, Some(before), latest.as_slice(), after, tables,
                ).unwrap_err();
                assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error}");
            }
            let journal = fs::read(&p.log).unwrap();
            Intent::decode(&p, &journal).unwrap().validate(tables).unwrap();
            assert_eq!(fs::read(p.hero).unwrap(), latest.as_slice());
            assert_eq!(fs::read(&p.backup).unwrap(), previous);
            assert_eq!(fs::read(p.stash).unwrap(), before);

            // Damage the installed checksum only. Keep the published decision
            // and both valid recovery images untouched across fresh admissions.
            let mut damaged = latest.as_ref().clone();
            damaged[12] ^= 1;
            fs::write(p.hero, &damaged).unwrap();
            for _ in 0..2 {
                let cold = OpenGame::synthetic_ticket(p.hero.to_owned());
                assert_eq!(cold.save.as_slice(), latest.as_slice());
                let error = NativeAdmission::acquire_shared_fixture(&cold).err().unwrap();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert_eq!(
                    error.to_string(),
                    format!("unexpected paired save state at {}", p.hero.display()),
                );
                assert!(!cold.sink.is_shared());
                assert!(cold.sink.shared_upload().is_err());
                assert_eq!(cold.sink.report().written, 0);
                assert_eq!(fs::read(p.hero).unwrap(), damaged);
                assert_eq!(fs::read(&p.backup).unwrap(), previous);
                assert_eq!(fs::read(p.stash).unwrap(), before);
                assert_eq!(fs::read(&p.log).unwrap(), journal);
                assert_eq!(fs::read_dir(p.hero.parent().unwrap()).unwrap().count(), 4);
            }
        });
    }

    #[test]
    fn cold_admission_blocks_corrupt_journals_before_stash_upload() {
        use crate::open_game::{NativeAdmission, OpenGame};

        for padded in [false, true] {
            let (good, short) = discovery_images(padded);
            fixture(None, |paths, tables| {
                let stash = paths.hero.with_file_name("ModernSharedStashHardCoreV2.d2i");
                let p = Paths::new(paths.hero, &stash).unwrap();
                let old = hero(960);
                let current = OpenGame::synthetic_ticket(p.hero.to_owned()).save;
                let before = before_image();
                // Interrupted after the backup and hero were installed. A
                // readable old stash must not be offered while redo is blocked.
                fs::write(&p.backup, &old).unwrap();
                fs::write(p.hero, current.as_slice()).unwrap();
                fs::write(p.stash, before).unwrap();
                let encode = |after: &[u8]| Intent {
                    old: &old,
                    new: current.as_slice(),
                    backup: None,
                    before: Some(before),
                    after,
                }.encode(&p);
                let valid = encode(&good);
                Intent::decode(&p, &valid).unwrap().validate(tables).unwrap();
                let mut damaged = valid.clone();
                *damaged.last_mut().unwrap() ^= 1;
                let crc_error = Intent::decode(&p, &damaged).err().unwrap();
                let malformed = encode(&short);
                let row_error = Intent::decode(&p, &malformed).unwrap().validate(tables).unwrap_err();

                for (bytes, cause) in [(damaged, crc_error), (malformed, row_error)] {
                    fs::write(&p.log, &bytes).unwrap();
                    for _ in 0..2 {
                        let cold = OpenGame::synthetic_ticket(p.hero.to_owned());
                        let error = NativeAdmission::acquire_shared_fixture(&cold).err().unwrap();
                        assert_eq!(error.to_string(), cause.to_string());
                        assert!(cold.sink.shared_upload().is_err());
                        assert_eq!(cold.sink.report().written, 0);
                        assert_eq!(fs::read(p.hero).unwrap(), current.as_slice());
                        assert_eq!(fs::read(&p.backup).unwrap(), old);
                        assert_eq!(fs::read(p.stash).unwrap(), before);
                        assert_eq!(fs::read(&p.log).unwrap(), bytes);
                        assert_eq!(fs::read_dir(p.hero.parent().unwrap()).unwrap().count(), 4);
                    }
                }

                // Replacing only the synthetic journal proves failed attempts
                // released both reservations and the same disk prefix can redo.
                fs::write(&p.log, valid).unwrap();
                let cold = OpenGame::synthetic_ticket(p.hero.to_owned());
                let _admission = NativeAdmission::acquire_shared_fixture(&cold).unwrap();
                assert_eq!(cold.sink.shared_upload().unwrap(), good);
                assert_eq!(fs::read(p.stash).unwrap(), good);
                assert_eq!(fs::read(p.hero).unwrap(), current.as_slice());
                assert_eq!(fs::read(&p.backup).unwrap(), old);
                assert!(!p.log.try_exists().unwrap());
            });
        }
    }

    #[test]
    fn recovery_rejects_short_discovery_rows_in_crc_valid_pairs() {
        for padded in [false, true] {
            let (good, bad) = discovery_images(padded);
            for (before, after, valid) in [
                (before_image(), good.as_slice(), true),
                (before_image(), bad.as_slice(), false),
                (bad.as_slice(), good.as_slice(), false),
            ] {
                fixture(Some(before), |p, t| {
                    let old = hero(960);
                    let new = hero(980);
                    let journal = Intent {
                        old: &old,
                        new: &new,
                        backup: None,
                        before: Some(before),
                        after,
                    }.encode(p);
                    Intent::decode(p, &journal).unwrap();
                    fs::write(&p.log, &journal).unwrap();
                    // Simulate a crash after the backup and hero were installed.
                    fs::write(&p.backup, &old).unwrap();
                    fs::write(p.hero, &new).unwrap();
                    for _ in 0..2 {
                        let result = recover(p.hero, p.stash, t);
                        if valid {
                            result.unwrap();
                            assert_eq!(fs::read(p.stash).unwrap(), after);
                            assert!(!p.log.try_exists().unwrap());
                        } else {
                            assert!(result.is_err(), "accepted malformed Chronicle, padded={padded}");
                            assert_eq!(fs::read(p.stash).unwrap(), before);
                            assert_eq!(fs::read(&p.log).unwrap(), journal);
                        }
                        assert_eq!(fs::read(p.hero).unwrap(), new);
                        assert_eq!(fs::read(&p.backup).unwrap(), old);
                        let count = fs::read_dir(p.hero.parent().unwrap()).unwrap().count();
                        assert_eq!(count, if valid { 3 } else { 4 });
                    }
                });
            }
        }
    }

    #[test]
    fn unrelated_backup_or_return_and_hardcore_resurrection_are_rejected() {
        fn edit(mut bytes: Vec<u8>, index: usize) -> Vec<u8> {
            bytes[index] ^= 8;
            let sum = d2_save::save_header::checksum(&bytes);
            bytes[12..16].copy_from_slice(&sum.to_le_bytes());
            bytes
        }
        fixture(Some(before_image()), |p, t| {
            let other = edit(hero(970), 0x1c);
            let dead = edit(hero(960), 0x14);
            let old = hero(960);
            let new = hero(980);
            assert!(commit(p.hero, p.stash, &old, Some(before_image()), &other, after_image(), t).is_err());
            fs::write(p.hero, &dead).unwrap();
            assert!(commit(p.hero, p.stash, &dead, Some(before_image()), &new, after_image(), t).is_err());
            assert_eq!(fs::read(p.hero).unwrap(), dead);
            fs::write(p.hero, &old).unwrap();
            fs::write(&p.backup, &other).unwrap();
            assert!(commit(p.hero, p.stash, &old, Some(before_image()), &new, after_image(), t).is_err());
            assert_eq!(fs::read(&p.backup).unwrap(), other);
            assert_eq!(fs::read(p.hero).unwrap(), old);
            assert_eq!(fs::read(p.stash).unwrap(), before_image());
            assert!(!p.log.try_exists().unwrap());
        });
    }

    #[cfg(unix)]
    #[test]
    fn stash_and_journal_links_are_never_followed() {
        fixture(None, |p, t| {
            let outside = p.stash.with_file_name("other");
            fs::write(&outside, before_image()).unwrap();
            std::os::unix::fs::symlink(&outside, p.stash).unwrap();
            assert!(commit(p.hero, p.stash, &hero(960), Some(before_image()), &hero(980), after_image(), t).is_err());
            fs::remove_file(p.stash).unwrap();
            std::os::unix::fs::symlink(&outside, &p.log).unwrap();
            assert!(recover(p.hero, p.stash, t).is_err());
            assert_eq!(fs::read(outside).unwrap(), before_image());
            assert_eq!(fs::read(p.hero).unwrap(), hero(960));
        });
    }
}
