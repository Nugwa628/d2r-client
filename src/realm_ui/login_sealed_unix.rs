//! The unix sealed store of the saved sign-in password: ChaCha20-Poly1305 keyed to the Linux user and machine (`login.rs` module note).
//! One transaction (read, seal, commit, key cleanup) runs under an exclusive `flock` of `realm-login1300.lock`; a load holds it shared.
//! The settings folder is opened and checked once; every later file operation is relative to that descriptor.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{from_hex, path, to_hex, Saved};

/// The salt file next to [`super::SAVE_FILE`].
const KEY_FILE: &str = "realm-login1300.key";
/// The interprocess lock next to [`super::SAVE_FILE`]; never removed, so every process locks the same file.
const LOCK_FILE: &str = "realm-login1300.lock";
const ALG: &str = "chacha20poly1305";
const FORMAT: u64 = 1;
const DOMAIN: &[u8] = b"d2r realm login1300 v1";
const SALT_LEN: usize = 32;
const NONCE_LEN: usize = 12;
/// No saved-sign-in file is larger than this.
const MAX_FILE: u64 = 1 << 20;
/// Temporary names tried before a write gives up.
const TEMP_TRIES: usize = 64;
const MACHINE_ID_FILES: [&str; 2] = ["/etc/machine-id", "/var/lib/dbus/machine-id"];

/// What the key is bound to; injected by the tests.
struct Binding {
    machine_id: Option<Vec<u8>>,
    uid: u32,
}

impl Binding {
    fn current() -> Self {
        let machine_id = MACHINE_ID_FILES.iter().find_map(|f| {
            let text = std::fs::read_to_string(f).ok()?;
            let id = text.trim();
            (!id.is_empty()).then(|| id.as_bytes().to_vec())
        });
        Binding { machine_id, uid: euid() }
    }

    fn machine_id(&self) -> Result<&[u8], String> {
        self.machine_id.as_deref().ok_or_else(|| format!("this machine has no machine-id ({})", MACHINE_ID_FILES.join(", ")))
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Runs a libc call that returns `-1` on error, again after `EINTR`.
fn cvt(mut call: impl FnMut() -> libc::c_int) -> io::Result<libc::c_int> {
    loop {
        let r = call();
        if r >= 0 {
            return Ok(r);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn c_str(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn fail(what: &Path, e: io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ELOOP) => format!("{} is a symbolic link", what.display()),
        _ => format!("{}: {e}", what.display()),
    }
}

/// Opens `name` relative to `dirfd`; the descriptor closes with the returned file.
fn open_at(dirfd: RawFd, name: &str, flags: libc::c_int, mode: libc::mode_t) -> io::Result<File> {
    let name = c_str(name.as_bytes())?;
    // SAFETY: `name` is a NUL-terminated string that outlives the call.
    let fd = cvt(|| unsafe { libc::openat(dirfd, name.as_ptr(), flags, libc::c_uint::from(mode)) })?;
    // SAFETY: openat returned a new descriptor that nothing else owns.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// Temporary names for `name`: this process and a counter, with no random numbers.
fn temp_names(name: &str) -> impl Iterator<Item = String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = name.to_string();
    std::iter::repeat_with(move || format!("{name}.tmp.{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// The settings folder, held by descriptor (opened without following a link, checked once).
struct Dir {
    file: File,
    path: PathBuf,
}

impl Dir {
    fn open(path: &Path) -> io::Result<Dir> {
        let c = c_str(path.as_os_str().as_bytes())?;
        // SAFETY: `c` is a NUL-terminated string that outlives the call.
        let fd = cvt(|| unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) })?;
        // SAFETY: open returned a new descriptor that nothing else owns.
        Ok(Dir { file: File::from(unsafe { OwnedFd::from_raw_fd(fd) }), path: path.to_path_buf() })
    }

    /// The folder for a store: created, a real directory of ours, made `0700`.
    fn create(path: &Path) -> Result<Dir, String> {
        std::fs::create_dir_all(path).map_err(|e| fail(path, e))?;
        let dir = Dir::open(path).map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => format!("{} is not a directory", path.display()),
            _ => fail(path, e),
        })?;
        let meta = dir.file.metadata().map_err(|e| fail(path, e))?;
        if !meta.file_type().is_dir() {
            return Err(format!("{} is not a directory", path.display()));
        }
        if meta.uid() != euid() {
            return Err(format!("{} is owned by another user", path.display()));
        }
        if meta.mode() & 0o077 != 0 {
            dir.file.set_permissions(std::fs::Permissions::from_mode(0o700)).map_err(|e| fail(path, e))?;
        }
        Ok(dir)
    }

    /// The folder for a load; `Ok(None)`: there is none.
    fn existing(path: &Path) -> Result<Option<Dir>, String> {
        match Dir::open(path) {
            Ok(dir) => Ok(Some(dir)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(fail(path, e)),
        }
    }

    fn raw(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    fn shown(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Takes the lock of this folder until the returned file is dropped. A shared lock (a load) needs the lock file to exist: `Ok(None)` without it.
    fn lock(&self, exclusive: bool) -> Result<Option<File>, String> {
        let shown = self.shown(LOCK_FILE);
        let common = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        let opened = if exclusive {
            open_at(self.raw(), LOCK_FILE, libc::O_RDWR | libc::O_CREAT | common, 0o600)
        } else {
            match open_at(self.raw(), LOCK_FILE, libc::O_RDONLY | common, 0) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                other => other,
            }
        };
        let file = opened.map_err(|e| fail(&shown, e))?;
        let meta = file.metadata().map_err(|e| fail(&shown, e))?;
        if !meta.file_type().is_file() {
            return Err(format!("{} is not a regular file", shown.display()));
        }
        if meta.uid() != euid() {
            return Err(format!("{} is owned by another user", shown.display()));
        }
        if exclusive && meta.mode() & 0o077 != 0 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(|e| fail(&shown, e))?;
        }
        let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
        // SAFETY: the descriptor is open for the whole call.
        cvt(|| unsafe { libc::flock(file.as_raw_fd(), op) }).map_err(|e| fail(&shown, e))?;
        Ok(Some(file))
    }

    /// Reads a regular file of ours opened with `O_NOFOLLOW | O_NONBLOCK` (the caller judges the mode); `Ok(None)`: no such file.
    fn read_private(&self, name: &str) -> Result<Option<(Zeroizing<Vec<u8>>, u32)>, String> {
        let shown = self.shown(name);
        let mut f = match open_at(self.raw(), name, libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK, 0) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(fail(&shown, e)),
        };
        let meta = f.metadata().map_err(|e| fail(&shown, e))?;
        if !meta.file_type().is_file() {
            return Err(format!("{} is not a regular file", shown.display()));
        }
        if meta.uid() != euid() {
            return Err(format!("{} is owned by another user", shown.display()));
        }
        if meta.len() > MAX_FILE {
            return Err(format!("{} is too large", shown.display()));
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(meta.len() as usize + 1));
        Read::by_ref(&mut f).take(MAX_FILE).read_to_end(&mut bytes).map_err(|e| fail(&shown, e))?;
        Ok(Some((bytes, meta.mode())))
    }

    fn unlink(&self, name: &str) -> io::Result<()> {
        let c = c_str(name.as_bytes())?;
        // SAFETY: `c` is a NUL-terminated string that outlives the call.
        cvt(|| unsafe { libc::unlinkat(self.raw(), c.as_ptr(), 0) }).map(drop)
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let (from, to) = (c_str(from.as_bytes())?, c_str(to.as_bytes())?);
        // SAFETY: both are NUL-terminated strings that outlive the call.
        cvt(|| unsafe { libc::renameat(self.raw(), from.as_ptr(), self.raw(), to.as_ptr()) }).map(drop)
    }

    /// Writes `name` as `0600` through a temporary file and `renameat`.
    fn write_atomic(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        self.write_atomic_via(name, |f| f.write_all(bytes))
    }

    fn write_atomic_via(&self, name: &str, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<PathBuf, String> {
        self.write_atomic_with(name, temp_names(name), write)
    }

    /// `candidates` are the temporary names to try: one that exists is skipped (`O_EXCL`).
    fn write_atomic_with(&self, name: &str, candidates: impl Iterator<Item = String>, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<PathBuf, String> {
        let target = self.shown(name);
        let mut created = None;
        for tmp in candidates.take(TEMP_TRIES) {
            match open_at(self.raw(), &tmp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600) {
                Ok(f) => {
                    created = Some((tmp, f));
                    break;
                }
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {}
                Err(e) => return Err(fail(&self.shown(&tmp), e)),
            }
        }
        let Some((tmp, mut f)) = created else { return Err(format!("{}: no free temporary file name", target.display())) };
        let done = write(&mut f).and_then(|()| f.sync_all()).and_then(|()| self.rename(&tmp, name));
        if let Err(e) = done {
            drop(f);
            let _ = self.unlink(&tmp);
            return Err(fail(&target, e));
        }
        self.file.sync_all().map_err(|e| fail(&self.path, e))?;
        Ok(target)
    }
}

/// The saved sign-in for `server`; the password is dropped, with a message, when it cannot be trusted or opened.
pub(super) fn load(dir: &Path, server: &str) -> Option<Saved> {
    load_with(&Binding::current(), dir, server)
}

/// Stores `server`'s sign-in. The second value says why a requested password was not kept (the account is saved anyway).
pub(super) fn store(dir: &Path, server: &str, account: &str, password: Option<&str>) -> Result<(PathBuf, Option<String>), String> {
    store_with(&Binding::current(), dir, server, account, password)
}

fn load_with(binding: &Binding, dir: &Path, server: &str) -> Option<Saved> {
    let refused = |e: String| {
        eprintln!("realm: the saved sign-in {e}; type it again");
        None
    };
    let dir = match Dir::existing(dir) {
        Ok(Some(dir)) => dir,
        Ok(None) => return None,
        Err(e) => return refused(e),
    };
    let _lock = match dir.lock(false) {
        Ok(lock) => lock,
        Err(e) => return refused(e),
    };
    let (bytes, mode) = match dir.read_private(super::SAVE_FILE) {
        Ok(Some(read)) => read,
        Ok(None) => return None,
        Err(e) => return refused(e),
    };
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    let entry = v.get("servers")?.get(server)?;
    let account = entry.get("account")?.as_str()?.to_string();
    let password = if let Some(sealed) = entry.get("password_sealed") {
        if mode & 0o077 != 0 {
            eprintln!("realm: saved sign-in has unsafe permissions (mode {:04o}); type it again", mode & 0o7777);
            None
        } else {
            match open_password(binding, &dir, server, &account, sealed) {
                Ok(p) => Some(p),
                Err(e) => {
                    eprintln!("realm: the saved password was dropped ({e}); type it again");
                    None
                }
            }
        }
    } else {
        if entry.get("password_dpapi").is_some() {
            eprintln!("realm: the saved password was encrypted with Windows DPAPI and cannot be used here; type it again");
        }
        None
    };
    Some(Saved { account, password })
}

fn store_with(binding: &Binding, dir: &Path, server: &str, account: &str, password: Option<&str>) -> Result<(PathBuf, Option<String>), String> {
    let dir = Dir::create(dir)?;
    let _lock = dir.lock(true)?;
    let mut v: Value = match dir.read_private(super::SAVE_FILE) {
        Ok(Some((bytes, _))) => serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
        Ok(None) => json!({}),
        Err(e) => {
            eprintln!("realm: the saved sign-in {e}; it is replaced");
            json!({})
        }
    };
    if !v.is_object() {
        v = json!({});
    }
    if !v.get("servers").is_some_and(Value::is_object) {
        v["servers"] = json!({});
    }
    let mut entry = json!({ "account": account });
    let mut note = None;
    if let Some(p) = password {
        match seal_password(binding, &dir, server, account, p) {
            Ok(sealed) => entry["password_sealed"] = sealed,
            Err(e) => note = Some(e),
        }
    }
    v["servers"][server] = entry;
    let text = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    dir.write_atomic(super::SAVE_FILE, text.as_bytes())?;
    let any_sealed = v["servers"].as_object().is_some_and(|s| s.values().any(|e| e.get("password_sealed").is_some()));
    if !any_sealed {
        match dir.unlink(KEY_FILE) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("realm: {}: {e}", dir.shown(KEY_FILE).display()),
        }
    }
    Ok((path(&dir.path), note))
}

fn seal_password(binding: &Binding, dir: &Dir, server: &str, account: &str, password: &str) -> Result<Value, String> {
    let machine_id = binding.machine_id()?;
    let salt = salt_for_seal(dir)?;
    let key = derive_key(machine_id, binding.uid, &salt);
    seal(&key, server, account, password.as_bytes())
}

fn open_password(binding: &Binding, dir: &Dir, server: &str, account: &str, sealed: &Value) -> Result<String, String> {
    if sealed.get("v").and_then(Value::as_u64) != Some(FORMAT) {
        return Err(format!("unknown sealed format {}", sealed.get("v").map_or("(none)".into(), Value::to_string)));
    }
    if sealed.get("alg").and_then(Value::as_str) != Some(ALG) {
        return Err(format!("unknown sealing algorithm {}", sealed.get("alg").map_or("(none)".into(), Value::to_string)));
    }
    let machine_id = binding.machine_id()?;
    let salt = salt_for_open(dir)?;
    let key = derive_key(machine_id, binding.uid, &salt);
    let plain = unseal(&key, server, account, sealed)?;
    String::from_utf8(plain.to_vec()).map_err(|_| "the sealed password is not text".into())
}

fn derive_key(machine_id: &[u8], uid: u32, salt: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut h = Sha256::new();
    h.update(DOMAIN);
    h.update([0]);
    h.update(machine_id);
    h.update([0]);
    h.update(uid.to_le_bytes());
    h.update(salt);
    Zeroizing::new(h.finalize().into())
}

fn aad(server: &str, account: &str) -> Vec<u8> {
    format!("realm-login1300|{server}|{account}").into_bytes()
}

fn cipher_for(key: &[u8; 32]) -> Result<ChaCha20Poly1305, String> {
    <&Key>::try_from(&key[..]).map(ChaCha20Poly1305::new).map_err(|_| "the key has the wrong length".into())
}

fn nonce_of(nonce: &[u8]) -> Result<&Nonce, String> {
    <&Nonce>::try_from(nonce).map_err(|_| "the sealed nonce is malformed".into())
}

fn seal(key: &[u8; 32], server: &str, account: &str, plain: &[u8]) -> Result<Value, String> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| format!("no random numbers ({e})"))?;
    let cipher = cipher_for(key)?;
    let ct = cipher.encrypt(nonce_of(&nonce)?, Payload { msg: plain, aad: &aad(server, account) }).map_err(|_| "sealing failed".to_string())?;
    Ok(json!({ "v": FORMAT, "alg": ALG, "nonce": to_hex(&nonce), "ct": to_hex(&ct) }))
}

fn unseal(key: &[u8; 32], server: &str, account: &str, sealed: &Value) -> Result<Zeroizing<Vec<u8>>, String> {
    let field = |name: &str| sealed.get(name).and_then(Value::as_str).and_then(from_hex).ok_or_else(|| format!("the sealed {name} is malformed"));
    let nonce = field("nonce")?;
    let ct = field("ct")?;
    if nonce.len() != NONCE_LEN {
        return Err("the sealed nonce is malformed".into());
    }
    let cipher = cipher_for(key)?;
    let plain = cipher.decrypt(nonce_of(&nonce)?, Payload { msg: &ct, aad: &aad(server, account) }).map_err(|_| "it does not open for this user, machine, server or account".to_string())?;
    Ok(Zeroizing::new(plain))
}


/// The salt of an existing key file; refuses an untrusted one.
fn salt_for_open(dir: &Dir) -> Result<Zeroizing<Vec<u8>>, String> {
    let file = dir.shown(KEY_FILE);
    match dir.read_private(KEY_FILE) {
        Ok(Some((salt, mode))) => check_salt(&file, salt, mode),
        Ok(None) => Err(format!("{} is missing", file.display())),
        Err(e) => Err(format!("the key file {e}")),
    }
}

/// The salt for sealing: the existing key file, else a new one. An untrusted key file is refused, not replaced.
fn salt_for_seal(dir: &Dir) -> Result<Zeroizing<Vec<u8>>, String> {
    let file = dir.shown(KEY_FILE);
    match dir.read_private(KEY_FILE) {
        Ok(Some((salt, mode))) => check_salt(&file, salt, mode),
        Ok(None) => {
            let mut salt = Zeroizing::new(vec![0u8; SALT_LEN]);
            getrandom::fill(&mut salt).map_err(|e| format!("no random numbers ({e})"))?;
            dir.write_atomic(KEY_FILE, &salt)?;
            Ok(salt)
        }
        Err(e) => Err(format!("the key file {e}; delete it to seal a new password")),
    }
}

fn check_salt(file: &Path, salt: Zeroizing<Vec<u8>>, mode: u32) -> Result<Zeroizing<Vec<u8>>, String> {
    if mode & 0o077 != 0 {
        return Err(format!("the key file {} has unsafe permissions (mode {:04o}); delete it to seal a new password", file.display(), mode & 0o7777));
    }
    if salt.len() != SALT_LEN {
        return Err(format!("the key file {} is malformed; delete it to seal a new password", file.display()));
    }
    Ok(salt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const PHRASE: &str = "Pässw0rd-lobby";

    fn binding(machine: &str, uid: u32) -> Binding {
        Binding { machine_id: Some(machine.as_bytes().to_vec()), uid }
    }

    fn here() -> Binding {
        binding("machine-a", euid())
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sealed-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().mode() & 0o7777
    }

    fn json_of(dir: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(dir.join(super::super::SAVE_FILE)).unwrap()).unwrap()
    }

    fn sealed_entries(dir: &Path) -> Vec<String> {
        let v = json_of(dir);
        v["servers"].as_object().unwrap().iter().filter(|(_, e)| e.get("password_sealed").is_some()).map(|(k, _)| k.clone()).collect()
    }

    fn tmp_files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".tmp.")).collect()
    }

    #[test]
    fn round_trip_and_no_plain_password_at_rest() {
        let dir = temp("round");
        let b = here();
        let (file, note) = store_with(&b, &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        assert_eq!(note, None);
        let all = [std::fs::read(&file).unwrap(), std::fs::read(dir.join(KEY_FILE)).unwrap()].concat();
        let hex = to_hex(PHRASE.as_bytes());
        assert!(!all.windows(PHRASE.len()).any(|w| w == PHRASE.as_bytes()) && !String::from_utf8_lossy(&all).contains(&hex), "plain password at rest");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"acc\"") && text.contains("password_sealed") && text.contains(ALG) && !text.contains("password_dpapi"));
        assert_eq!(load_with(&b, &dir, "realm.test"), Some(Saved { account: "acc".into(), password: Some(PHRASE.into()) }));
        store_with(&b, &dir, "other", "acc2", None).unwrap();
        assert_eq!(load_with(&b, &dir, "other"), Some(Saved { account: "acc2".into(), password: None }));
        assert_eq!(load_with(&b, &dir, "realm.test").unwrap().password.as_deref(), Some(PHRASE), "a second server leaves the first");
        assert_eq!(load_with(&b, &dir, "missing"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn modes_are_private() {
        let dir = temp("modes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        store_with(&here(), &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        assert_eq!(mode(&dir.join(super::super::SAVE_FILE)), 0o600);
        assert_eq!(mode(&dir.join(KEY_FILE)), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert!(tmp_files(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unchecked_removes_the_sealed_password_and_the_key_with_the_last_one() {
        let dir = temp("unchecked");
        let b = here();
        store_with(&b, &dir, "one", "acc1", Some("pw1")).unwrap();
        store_with(&b, &dir, "two", "acc2", Some("pw2")).unwrap();
        store_with(&b, &dir, "one", "acc1", None).unwrap();
        assert_eq!(sealed_entries(&dir), vec!["two".to_string()]);
        assert!(dir.join(KEY_FILE).exists(), "the key stays while another server holds a sealed password");
        assert_eq!(load_with(&b, &dir, "one"), Some(Saved { account: "acc1".into(), password: None }));
        assert_eq!(load_with(&b, &dir, "two").unwrap().password.as_deref(), Some("pw2"));
        store_with(&b, &dir, "two", "acc2", None).unwrap();
        assert!(sealed_entries(&dir).is_empty());
        assert!(!dir.join(KEY_FILE).exists(), "the key goes with the last sealed password");
        assert_eq!(load_with(&b, &dir, "two"), Some(Saved { account: "acc2".into(), password: None }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tamper_and_aad_swap_drop_the_password() {
        let dir = temp("tamper");
        let b = here();
        store_with(&b, &dir, "one", "acc1", Some(PHRASE)).unwrap();
        store_with(&b, &dir, "two", "acc2", None).unwrap();
        let file = dir.join(super::super::SAVE_FILE);
        let original = json_of(&dir);
        let rewrite = |v: &Value| {
            std::fs::write(&file, serde_json::to_vec(v).unwrap()).unwrap();
        };
        // a flipped ciphertext byte
        let mut v = original.clone();
        let ct = v["servers"]["one"]["password_sealed"]["ct"].as_str().unwrap().to_string();
        let flipped = format!("{:02x}{}", u8::from_str_radix(&ct[..2], 16).unwrap() ^ 1, &ct[2..]);
        v["servers"]["one"]["password_sealed"]["ct"] = json!(flipped);
        rewrite(&v);
        assert_eq!(load_with(&b, &dir, "one"), Some(Saved { account: "acc1".into(), password: None }));
        // the sealed blob moved to another server, and to another account of the same server
        let mut v = original.clone();
        v["servers"]["two"]["password_sealed"] = original["servers"]["one"]["password_sealed"].clone();
        rewrite(&v);
        assert_eq!(load_with(&b, &dir, "two"), Some(Saved { account: "acc2".into(), password: None }));
        let mut v = original.clone();
        v["servers"]["one"]["account"] = json!("acc9");
        rewrite(&v);
        assert_eq!(load_with(&b, &dir, "one"), Some(Saved { account: "acc9".into(), password: None }));
        // unknown version and algorithm, a DPAPI blob
        for (field, value) in [("v", json!(2)), ("alg", json!("aes"))] {
            let mut v = original.clone();
            v["servers"]["one"]["password_sealed"][field] = value;
            rewrite(&v);
            assert_eq!(load_with(&b, &dir, "one"), Some(Saved { account: "acc1".into(), password: None }));
        }
        let mut v = original.clone();
        v["servers"]["one"].as_object_mut().unwrap().remove("password_sealed");
        v["servers"]["one"]["password_dpapi"] = json!("00ff");
        rewrite(&v);
        assert_eq!(load_with(&b, &dir, "one"), Some(Saved { account: "acc1".into(), password: None }));
        // the untouched file still opens
        rewrite(&original);
        assert_eq!(load_with(&b, &dir, "one").unwrap().password.as_deref(), Some(PHRASE));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_machine_or_user_does_not_open() {
        let dir = temp("binding");
        store_with(&here(), &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        let account_only = Some(Saved { account: "acc".into(), password: None });
        assert_eq!(load_with(&binding("machine-b", euid()), &dir, "realm.test"), account_only);
        assert_eq!(load_with(&binding("machine-a", euid().wrapping_add(1)), &dir, "realm.test"), account_only);
        assert_eq!(load_with(&Binding { machine_id: None, uid: euid() }, &dir, "realm.test"), account_only);
        assert_eq!(load_with(&here(), &dir, "realm.test").unwrap().password.as_deref(), Some(PHRASE));
        assert_ne!(*derive_key(b"a", 1, &[0; 32]), *derive_key(b"b", 1, &[0; 32]));
        assert_ne!(*derive_key(b"a", 1, &[0; 32]), *derive_key(b"a", 2, &[0; 32]));
        assert_ne!(*derive_key(b"a", 1, &[0; 32]), *derive_key(b"a", 1, &[1; 32]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_world_readable_file_drops_the_password_and_the_next_store_restores_0600() {
        let dir = temp("mode644");
        let b = here();
        store_with(&b, &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        let file = dir.join(super::super::SAVE_FILE);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(load_with(&b, &dir, "realm.test"), Some(Saved { account: "acc".into(), password: None }));
        store_with(&b, &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(load_with(&b, &dir, "realm.test").unwrap().password.as_deref(), Some(PHRASE));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_symlinked_json_is_replaced_and_a_symlinked_or_loose_key_is_refused() {
        let dir = temp("symlink");
        let b = here();
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "untouched").unwrap();
        let file = dir.join(super::super::SAVE_FILE);
        symlink(&victim, &file).unwrap();
        assert_eq!(load_with(&b, &dir, "realm.test"), None, "a symlinked file is not read");
        store_with(&b, &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
        let meta = std::fs::symlink_metadata(&file).unwrap();
        assert!(meta.file_type().is_file() && meta.mode() & 0o7777 == 0o600);
        assert_eq!(load_with(&b, &dir, "realm.test").unwrap().password.as_deref(), Some(PHRASE));
        // the key file as a symlink: nothing opens, nothing is sealed, nothing is written through it
        let key = dir.join(KEY_FILE);
        let real_key = dir.join("real.key");
        std::fs::rename(&key, &real_key).unwrap();
        symlink(&real_key, &key).unwrap();
        assert_eq!(load_with(&b, &dir, "realm.test"), Some(Saved { account: "acc".into(), password: None }));
        let (_, note) = store_with(&b, &dir, "other", "acc2", Some("pw")).unwrap();
        assert!(note.is_some_and(|n| n.contains("symbolic link")));
        assert_eq!(load_with(&b, &dir, "other"), Some(Saved { account: "acc2".into(), password: None }));
        // a loose key file
        std::fs::remove_file(&key).unwrap();
        std::fs::rename(&real_key, &key).unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(load_with(&b, &dir, "realm.test"), Some(Saved { account: "acc".into(), password: None }));
        assert!(store_with(&b, &dir, "other", "acc2", Some("pw")).unwrap().1.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_error_leaves_no_temp_file_and_the_old_file() {
        let dir = temp("fault");
        let b = here();
        store_with(&b, &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        let file = dir.join(super::super::SAVE_FILE);
        let before = std::fs::read(&file).unwrap();
        let held = Dir::create(&dir).unwrap();
        let err = held.write_atomic_via(super::super::SAVE_FILE, |f| {
            f.write_all(b"partial")?;
            Err(io::Error::other("injected"))
        });
        assert!(err.is_err_and(|e| e.contains("injected")));
        assert!(tmp_files(&dir).is_empty(), "temp file left behind: {:?}", tmp_files(&dir));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        // a failure at the rename (the target is a non-empty directory) cleans up too
        let blocked = dir.join("blocked");
        std::fs::create_dir_all(blocked.join("inner")).unwrap();
        assert!(held.write_atomic("blocked", b"x").is_err());
        assert!(tmp_files(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_is_a_symlink_is_refused() {
        let base = temp("dirlink");
        std::fs::create_dir_all(&base).unwrap();
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = base.join("link");
        symlink(&real, &link).unwrap();
        assert!(store_with(&here(), &link, "realm.test", "acc", None).is_err());
        assert!(!real.join(super::super::SAVE_FILE).exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sealing_impossible_still_saves_the_account() {
        let dir = temp("noseal");
        let no_id = Binding { machine_id: None, uid: euid() };
        let (file, note) = store_with(&no_id, &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        assert!(note.is_some_and(|n| n.contains("machine-id")));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"acc\"") && !text.contains("password_sealed") && !text.contains(PHRASE));
        assert!(!dir.join(KEY_FILE).exists());
        assert_eq!(load_with(&no_id, &dir, "realm.test"), Some(Saved { account: "acc".into(), password: None }));
        assert_eq!(load_with(&here(), &dir, "realm.test"), Some(Saved { account: "acc".into(), password: None }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_stores_for_different_servers_lose_nothing_and_share_one_salt() {
        let dir = temp("concurrent");
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    for round in 0..4 {
                        let (server, pw) = (format!("server{t}"), format!("pw{t}-{round}"));
                        store_with(&here(), &dir, &server, &format!("acc{t}"), Some(&pw)).unwrap();
                        let seen = load_with(&here(), &dir, &server).unwrap();
                        assert_eq!(seen.password.as_deref(), Some(pw.as_str()), "{server} round {round}");
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let mut sealed = sealed_entries(&dir);
        sealed.sort();
        assert_eq!(sealed, (0..8).map(|t| format!("server{t}")).collect::<Vec<_>>());
        for t in 0..8 {
            assert_eq!(load_with(&here(), &dir, &format!("server{t}")).unwrap().password, Some(format!("pw{t}-3")), "server{t} keeps its password under the one salt");
        }
        assert_eq!(mode(&dir.join(LOCK_FILE)), 0o600);
        assert!(tmp_files(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_held_exclusive_lock_blocks_a_store_and_a_load_until_released() {
        let dir = temp("lock-blocks");
        store_with(&here(), &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
        let held = Dir::create(&dir).unwrap();
        let lock = held.lock(true).unwrap();
        let (done, rx) = std::sync::mpsc::channel();
        let worker = {
            let (dir, done) = (dir.clone(), done.clone());
            std::thread::spawn(move || {
                let loaded = load_with(&here(), &dir, "realm.test");
                done.send("load").unwrap();
                loaded
            })
        };
        assert!(rx.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "a load ran under the exclusive lock");
        drop(lock);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), "load");
        assert_eq!(worker.join().unwrap().unwrap().password.as_deref(), Some(PHRASE));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_symlinked_lock_file_is_refused() {
        let dir = temp("lock-link");
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "untouched").unwrap();
        symlink(&victim, dir.join(LOCK_FILE)).unwrap();
        assert!(store_with(&here(), &dir, "realm.test", "acc", None).is_err_and(|e| e.contains("symbolic link")));
        assert_eq!(load_with(&here(), &dir, "realm.test"), None);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_object_json_root_is_replaced_not_a_panic() {
        for (i, root) in ["[]", "123", "\"hi\"", "null", "true", "[{\"servers\":1}]"].into_iter().enumerate() {
            let dir = temp(&format!("root{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join(super::super::SAVE_FILE);
            std::fs::write(&file, root).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(load_with(&here(), &dir, "realm.test"), None, "{root}");
            store_with(&here(), &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
            assert_eq!(json_of(&dir)["servers"]["realm.test"]["account"], "acc", "{root}");
            assert_eq!(load_with(&here(), &dir, "realm.test").unwrap().password.as_deref(), Some(PHRASE), "{root}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_fifo_in_place_of_the_files_is_refused_without_blocking() {
        let (done, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let dir = temp("fifo");
            std::fs::create_dir_all(&dir).unwrap();
            let fifo = |name: &str| {
                let c = CString::new(dir.join(name).as_os_str().as_bytes()).unwrap();
                // SAFETY: `c` is a NUL-terminated path that outlives the call.
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            };
            fifo(super::super::SAVE_FILE);
            fifo(KEY_FILE);
            let held = Dir::existing(&dir).unwrap().unwrap();
            assert!(held.read_private(super::super::SAVE_FILE).is_err_and(|e| e.contains("not a regular file")));
            assert!(held.read_private(KEY_FILE).is_err_and(|e| e.contains("not a regular file")));
            assert_eq!(load_with(&here(), &dir, "realm.test"), None);
            let (_, note) = store_with(&here(), &dir, "realm.test", "acc", Some(PHRASE)).unwrap();
            assert!(note.is_some_and(|n| n.contains("not a regular file")), "the key FIFO is refused");
            assert!(std::fs::metadata(dir.join(super::super::SAVE_FILE)).unwrap().file_type().is_file(), "the JSON FIFO is replaced");
            let _ = std::fs::remove_dir_all(&dir);
            done.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(20)).expect("opening a FIFO blocked");
    }

    #[test]
    fn a_taken_temporary_name_is_skipped_and_no_random_numbers_are_needed() {
        let dir = temp("tmpnames");
        let held = Dir::create(&dir).unwrap();
        let (a, b) = (dir.join("x.tmp.taken.0"), dir.join("x.tmp.taken.1"));
        std::fs::write(&a, "mine").unwrap();
        symlink("/nonexistent-target", &b).unwrap();
        let names = ["x.tmp.taken.0", "x.tmp.taken.1", "x.tmp.taken.2"].map(String::from);
        let target = held.write_atomic_with("x", names.into_iter(), |f| f.write_all(b"payload")).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"payload");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "mine", "a name that exists is never written");
        assert!(std::fs::symlink_metadata(&b).unwrap().file_type().is_symlink());
        assert!(!dir.join("x.tmp.taken.2").exists());
        // every candidate taken: refused, nothing written
        let all_taken = std::iter::repeat("x.tmp.taken.0".to_string());
        assert!(held.write_atomic_with("y", all_taken, |f| f.write_all(b"z")).is_err_and(|e| e.contains("no free temporary")));
        assert!(!dir.join("y").exists());
        // the production names are distinct per call
        let mut seen: Vec<String> = temp_names("n").take(5).collect();
        seen.dedup();
        assert_eq!(seen.len(), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
