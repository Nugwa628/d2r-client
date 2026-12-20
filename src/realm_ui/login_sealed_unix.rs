//! The unix sealed store of the saved sign-in password: ChaCha20-Poly1305 keyed to the Linux user and machine (`login.rs` module note).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{from_hex, path, to_hex, Saved};

/// The salt file next to [`super::SAVE_FILE`].
const KEY_FILE: &str = "realm-login1300.key";
const ALG: &str = "chacha20poly1305";
const FORMAT: u64 = 1;
const DOMAIN: &[u8] = b"d2r realm login1300 v1";
const SALT_LEN: usize = 32;
const NONCE_LEN: usize = 12;
/// No saved-sign-in file is larger than this.
const MAX_FILE: u64 = 1 << 20;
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

/// The saved sign-in for `server`; the password is dropped, with a message, when it cannot be trusted or opened.
pub(super) fn load(dir: &Path, server: &str) -> Option<Saved> {
    load_with(&Binding::current(), dir, server)
}

/// Stores `server`'s sign-in. The second value says why a requested password was not kept (the account is saved anyway).
pub(super) fn store(dir: &Path, server: &str, account: &str, password: Option<&str>) -> Result<(PathBuf, Option<String>), String> {
    store_with(&Binding::current(), dir, server, account, password)
}

fn load_with(binding: &Binding, dir: &Path, server: &str) -> Option<Saved> {
    let file = path(dir);
    let (bytes, mode) = match read_private(&file) {
        Ok(Some(read)) => read,
        Ok(None) => return None,
        Err(e) => {
            eprintln!("realm: the saved sign-in {e}; type it again");
            return None;
        }
    };
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    let entry = v.get("servers")?.get(server)?;
    let account = entry.get("account")?.as_str()?.to_string();
    let password = if let Some(sealed) = entry.get("password_sealed") {
        if mode & 0o077 != 0 {
            eprintln!("realm: saved sign-in has unsafe permissions (mode {:04o}); type it again", mode & 0o7777);
            None
        } else {
            match open_password(binding, dir, server, &account, sealed) {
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
    let file = path(dir);
    let mut v: Value = match read_private(&file) {
        Ok(Some((bytes, _))) => serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
        Ok(None) => json!({}),
        Err(e) => {
            eprintln!("realm: the saved sign-in {e}; it is replaced");
            json!({})
        }
    };
    if !v.get("servers").is_some_and(Value::is_object) {
        v["servers"] = json!({});
    }
    let mut entry = json!({ "account": account });
    let mut note = None;
    if let Some(p) = password {
        match seal_password(binding, dir, server, account, p) {
            Ok(sealed) => entry["password_sealed"] = sealed,
            Err(e) => note = Some(e),
        }
    }
    v["servers"][server] = entry;
    let text = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    write_private_atomic(dir, super::SAVE_FILE, text.as_bytes())?;
    let any_sealed = v["servers"].as_object().is_some_and(|s| s.values().any(|e| e.get("password_sealed").is_some()));
    if !any_sealed {
        match std::fs::remove_file(dir.join(KEY_FILE)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("realm: {}: {e}", dir.join(KEY_FILE).display()),
        }
    }
    Ok((file, note))
}

fn seal_password(binding: &Binding, dir: &Path, server: &str, account: &str, password: &str) -> Result<Value, String> {
    let machine_id = binding.machine_id()?;
    let salt = salt_for_seal(dir)?;
    let key = derive_key(machine_id, binding.uid, &salt);
    seal(&key, server, account, password.as_bytes())
}

fn open_password(binding: &Binding, dir: &Path, server: &str, account: &str, sealed: &Value) -> Result<String, String> {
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
fn salt_for_open(dir: &Path) -> Result<Zeroizing<Vec<u8>>, String> {
    let file = dir.join(KEY_FILE);
    match read_private(&file) {
        Ok(Some((salt, mode))) => check_salt(&file, salt, mode),
        Ok(None) => Err(format!("{} is missing", file.display())),
        Err(e) => Err(format!("the key file {e}")),
    }
}

/// The salt for sealing: the existing key file, else a new one. An untrusted key file is refused, not replaced.
fn salt_for_seal(dir: &Path) -> Result<Zeroizing<Vec<u8>>, String> {
    let file = dir.join(KEY_FILE);
    match read_private(&file) {
        Ok(Some((salt, mode))) => check_salt(&file, salt, mode),
        Ok(None) => {
            let mut salt = Zeroizing::new(vec![0u8; SALT_LEN]);
            getrandom::fill(&mut salt).map_err(|e| format!("no random numbers ({e})"))?;
            write_private_atomic(dir, KEY_FILE, &salt)?;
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

/// Reads a regular file of ours opened with `O_NOFOLLOW` (the caller judges the mode); `Ok(None)`: no such file.
fn read_private(file: &Path) -> Result<Option<(Zeroizing<Vec<u8>>, u32)>, String> {
    let mut f = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(format!("{} is a symbolic link", file.display())),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let meta = f.metadata().map_err(|e| format!("{}: {e}", file.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{} is not a regular file", file.display()));
    }
    if meta.uid() != euid() {
        return Err(format!("{} is owned by another user", file.display()));
    }
    if meta.len() > MAX_FILE {
        return Err(format!("{} is too large", file.display()));
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(meta.len() as usize + 1));
    Read::by_ref(&mut f).take(MAX_FILE).read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Some((bytes, meta.mode())))
}

/// Writes `dir/name` as `0600` through a temp file and `rename`; the folder is a real directory of ours, `0700`.
fn write_private_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    write_private_atomic_via(dir, name, |f| f.write_all(bytes))
}

fn write_private_atomic_via(dir: &Path, name: &str, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<PathBuf, String> {
    let fail = |what: &Path, e: io::Error| format!("{}: {e}", what.display());
    std::fs::create_dir_all(dir).map_err(|e| fail(dir, e))?;
    let meta = std::fs::symlink_metadata(dir).map_err(|e| fail(dir, e))?;
    if !meta.file_type().is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    if meta.uid() != euid() {
        return Err(format!("{} is owned by another user", dir.display()));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| fail(dir, e))?;
    }
    let mut rand = [0u8; 8];
    getrandom::fill(&mut rand).map_err(|e| format!("no random numbers ({e})"))?;
    let tmp = dir.join(format!("{name}.tmp.{}.{}", std::process::id(), to_hex(&rand)));
    let target = dir.join(name);
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&tmp).map_err(|e| fail(&tmp, e))?;
    let done = write(&mut f).and_then(|()| f.sync_all()).and_then(|()| std::fs::rename(&tmp, &target));
    if let Err(e) = done {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(fail(&target, e));
    }
    File::open(dir).and_then(|d| d.sync_all()).map_err(|e| fail(dir, e))?;
    Ok(target)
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
        let err = write_private_atomic_via(&dir, super::super::SAVE_FILE, |f| {
            f.write_all(b"partial")?;
            Err(io::Error::other("injected"))
        });
        assert!(err.is_err_and(|e| e.contains("injected")));
        assert!(tmp_files(&dir).is_empty(), "temp file left behind: {:?}", tmp_files(&dir));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        // a failure at the rename (the target is a non-empty directory) cleans up too
        let blocked = dir.join("blocked");
        std::fs::create_dir_all(blocked.join("inner")).unwrap();
        assert!(write_private_atomic(&dir, "blocked", b"x").is_err());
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
}
