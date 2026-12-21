//! The mod sign-in backdrop and logo (`FrontendBrand`).
//!
//! A directory mod names its brand in `mods/<id>/client.json` under `"login"`:
//! `{"backdrop": {"sprite", "frame", "fit"}, "logo": {"sprite", "frame", "anchor", "pivot", "offset", "scale"}}`,
//! with `.sprite` (SpA1) files inside the mod folder. The layers are served to `Assets` through [`BrandFiles`] under
//! the reserved layout sprite names `mod-brand/<id>/{backdrop,logo}`; every other path goes to the wrapped reader.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use d2r_ui::assets::{sprite_path, Assets, Files};
use d2r_ui::frontend::brand::{Backdrop, BackdropFit, FrontendBrand, Logo, Panel};
use serde_json::{Map, Value};

/// A sprite file larger than this is refused unread.
const MAX_SPRITE_BYTES: u64 = 16 * 1024 * 1024;
/// A `client.json` larger than this is refused unread.
const MAX_CLIENT_JSON_BYTES: u64 = 1024 * 1024;
/// A layer whose frame is wider or taller than this is dropped (the realm device allows 8192).
const MAX_DIM: u32 = 4096;
const SCHEMA_VERSION: u64 = 1;

static CANDIDATE: OnceLock<Candidate> = OnceLock::new();
static BRAND: OnceLock<FrontendBrand> = OnceLock::new();

/// An enabled directory mod: where its `client.json` and sprites are.
#[derive(Clone, Debug)]
pub struct ModDir {
    pub id: String,
    pub load_order: i32,
    pub dir: PathBuf,
}

#[derive(Clone, Debug)]
struct BrandFileEntry {
    mod_root: PathBuf,
    rel_path: PathBuf,
}

/// The winning mod's configured brand, before its sprites are checked: the layers, optional service branding
/// name and the files behind them.
#[derive(Clone, Debug, Default)]
pub struct Candidate {
    mod_id: String,
    brand: FrontendBrand,
    service_name: Option<String>,
    files: HashMap<String, BrandFileEntry>,
}

/// Serves the mapped mod sprite files under their exact `sprite_path` keys and everything else from `inner`.
struct BrandFiles {
    inner: Box<dyn Files>,
    map: HashMap<String, BrandFileEntry>,
}

impl Files for BrandFiles {
    fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
        match self.map.get(rel) {
            Some(entry) => read_confined_bytes(&entry.mod_root, &entry.rel_path, MAX_SPRITE_BYTES).map_err(|e| format!("{rel}: {e}")),
            None => self.inner.read(rel),
        }
    }

    fn reads_game_files(&self) -> bool {
        self.inner.reads_game_files()
    }

    fn namespaced_strings(&self) -> Vec<String> {
        self.inner.namespaced_strings()
    }
}

/// The components of a relative path that is only `Normal` names (no `..`, `.`, root, drive or empty path).
fn normal_components(rel_path: &Path) -> Result<Vec<&OsStr>, String> {
    let names: Vec<&OsStr> = rel_path
        .components()
        .map(|c| match c {
            Component::Normal(n) => Ok(n),
            _ => Err(format!("{} must be relative with no `..`, `.` or root", rel_path.display())),
        })
        .collect::<Result<_, _>>()?;
    if names.is_empty() {
        return Err(format!("{:?} is an empty path", rel_path.display().to_string()));
    }
    Ok(names)
}

/// Regular-file check on an opened descriptor: no FIFO, directory, device or socket, and within `max_bytes`.
fn check_regular(file: &File, shown: &Path, max_bytes: u64) -> Result<(), String> {
    let meta = file.metadata().map_err(|e| format!("{}: {e}", shown.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", shown.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!("{} is {} bytes, over the {max_bytes} byte limit", shown.display(), meta.len()));
    }
    Ok(())
}

/// Opens `rel_path` below `mod_root` one `openat` at a time, so no parent directory or final file may be a symlink.
#[cfg(unix)]
fn open_confined_regular(mod_root: &Path, rel_path: &Path, max_bytes: u64) -> Result<File, String> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let shown = mod_root.join(rel_path);
    let names = normal_components(rel_path)?;
    let own = |fd: libc::c_int| -> Result<OwnedFd, String> {
        // SAFETY: a non-negative `fd` was just returned by open/openat and nothing else owns it.
        if fd < 0 { Err(format!("{}: {}", shown.display(), std::io::Error::last_os_error())) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
    };
    let c_name = |n: &OsStr| CString::new(n.as_bytes()).map_err(|_| format!("{} contains a NUL byte", shown.display()));
    let root = c_name(mod_root.as_os_str())?;
    // SAFETY: `root` is a valid NUL-terminated path.
    let mut dir = own(unsafe { libc::open(root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) })?;
    let (last, parents) = names.split_last().ok_or_else(|| format!("{} is an empty path", shown.display()))?;
    for name in parents {
        let name = c_name(name)?;
        // SAFETY: `dir` is an open directory descriptor and `name` a valid NUL-terminated single component.
        dir = own(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) })?;
    }
    let name = c_name(last)?;
    // SAFETY: as above; O_NONBLOCK keeps a FIFO from blocking the open, the regular-file check then refuses it.
    let fd = own(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK) })?;
    let file = File::from(fd);
    check_regular(&file, &shown, max_bytes)?;
    Ok(file)
}

/// No `openat` here: the path must be plain, no link on the way, inside `mod_root` once canonicalized, then opened and re-checked.
#[cfg(not(unix))]
fn open_confined_regular(mod_root: &Path, rel_path: &Path, max_bytes: u64) -> Result<File, String> {
    let names = normal_components(rel_path)?;
    let mut path = mod_root.to_owned();
    for name in &names {
        path.push(name);
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("{} is a symlink", path.display()));
        }
    }
    let canon_root = mod_root.canonicalize().map_err(|e| format!("{}: {e}", mod_root.display()))?;
    let canon_path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
    if !canon_path.starts_with(&canon_root) {
        return Err(format!("{} leaves the mod folder {}", path.display(), mod_root.display()));
    }
    let file = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    check_regular(&file, &path, max_bytes)?;
    Ok(file)
}

/// The whole confined regular file at `rel_path` below `mod_root`, read through one descriptor and bounded by `max_bytes`.
fn read_confined_bytes(mod_root: &Path, rel_path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let file = open_confined_regular(mod_root, rel_path, max_bytes)?;
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", mod_root.join(rel_path).display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!("{} grew past the {max_bytes} byte limit", mod_root.join(rel_path).display()));
    }
    Ok(bytes)
}

/// A mod file named by `client.json`: relative, `.sprite`, no `..`, no root or drive. Whether it exists is checked on read.
fn resolve_mod_file(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
        return Err(format!("sprite path {rel:?} is not a relative path with forward slashes"));
    }
    let relative = Path::new(rel);
    normal_components(relative).map_err(|_| format!("sprite path {rel:?} must be relative with no `..`, `.` or root"))?;
    let extension = relative.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("sprite") => {}
        Some("png") => return Err(format!("sprite path {rel:?}: PNG is not supported, ship a SpA1 .sprite")),
        _ => return Err(format!("sprite path {rel:?} must end in .sprite")),
    }
    Ok(relative.to_owned())
}

fn only_keys(obj: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), String> {
    match obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(format!("{what}: unknown key {k:?} (allowed: {})", allowed.join(", "))),
        None => Ok(()),
    }
}

fn object<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    v.as_object().ok_or_else(|| format!("{what} must be an object"))
}

fn frame_of(obj: &Map<String, Value>, what: &str) -> Result<Option<u32>, String> {
    let Some(v) = obj.get("frame") else { return Ok(None) };
    v.as_u64().and_then(|n| u32::try_from(n).ok()).map(Some).ok_or_else(|| format!("{what}.frame must be a non-negative integer"))
}

fn vec2_of(obj: &Map<String, Value>, key: &str, what: &str) -> Result<Option<[f32; 2]>, String> {
    let Some(v) = obj.get(key) else { return Ok(None) };
    let bad = || format!("{what}.{key} must be an array of two finite numbers");
    let [x, y] = v.as_array().map(Vec::as_slice).and_then(|a| <&[Value; 2]>::try_from(a).ok()).ok_or_else(bad)?;
    let n = |v: &Value| v.as_f64().map(|f| f as f32).filter(|f| f.is_finite());
    Ok(Some([n(x).ok_or_else(bad)?, n(y).ok_or_else(bad)?]))
}

fn fit_of(obj: &Map<String, Value>, what: &str) -> Result<Option<BackdropFit>, String> {
    let Some(v) = obj.get("fit") else { return Ok(None) };
    match v.as_str() {
        Some("cover") => Ok(Some(BackdropFit::Cover)),
        Some("contain") => Ok(Some(BackdropFit::Contain)),
        Some("stretch") => Ok(Some(BackdropFit::Stretch)),
        _ => Err(format!("{what}.fit must be \"cover\", \"contain\" or \"stretch\", not {v}")),
    }
}

fn non_empty_string_of(obj: &Map<String, Value>, key: &str, what: &str) -> Result<Option<String>, String> {
    let Some(v) = obj.get(key) else { return Ok(None) };
    let s = v.as_str().ok_or_else(|| format!("{what}.{key} must be a string"))?.trim();
    if s.is_empty() {
        return Err(format!("{what}.{key} must not be empty"));
    }
    Ok(Some(s.to_owned()))
}

fn sprite_of(obj: &Map<String, Value>, what: &str) -> Result<PathBuf, String> {
    let rel = obj.get("sprite").and_then(Value::as_str).ok_or_else(|| format!("{what}.sprite must be a string"))?;
    resolve_mod_file(rel).map_err(|e| format!("{what}: {e}"))
}

/// The mod id as a layout sprite name part: no separators, no `..`, so the key cannot leave `mod-brand/<id>/`.
fn check_mod_id(id: &str) -> Result<(), String> {
    let plain = !id.is_empty() && !id.starts_with('.') && !id.contains("..") && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if plain { Ok(()) } else { Err(format!("mod id {id:?} cannot name a login brand sprite (use letters, digits, `-`, `_`, `.`)")) }
}

/// The `"login"` section of a mod's `client.json`; `None` when it has none.
fn parse_login(mod_id: &str, root: &Path, json: &Value) -> Result<Option<Candidate>, String> {
    let top = object(json, "client.json")?;
    if let Some(v) = top.get("schemaVersion") {
        if v.as_u64() != Some(SCHEMA_VERSION) {
            return Err(format!("client.json: unsupported schemaVersion {v} (this client reads {SCHEMA_VERSION})"));
        }
    }
    let Some(login) = top.get("login") else { return Ok(None) };
    let login = object(login, "login")?;
    only_keys(login, &["backdrop", "logo", "panel", "serviceName", "title", "instructions"], "login")?;
    check_mod_id(mod_id)?;
    let mut c = Candidate { mod_id: mod_id.to_owned(), ..Candidate::default() };
    if let Some(v) = login.get("backdrop") {
        let o = object(v, "login.backdrop")?;
        only_keys(o, &["sprite", "frame", "fit"], "login.backdrop")?;
        let rel_path = sprite_of(o, "login.backdrop")?;
        let sheet = format!("mod-brand/{mod_id}/backdrop");
        let mut b = Backdrop::new(&sheet);
        if let Some(f) = frame_of(o, "login.backdrop")? {
            b = b.with_frame(f);
        }
        if let Some(fit) = fit_of(o, "login.backdrop")? {
            b = b.with_fit(fit);
        }
        c.files.insert(sprite_path(&sheet), BrandFileEntry { mod_root: root.to_owned(), rel_path });
        c.brand = c.brand.with_backdrop(b);
    }
    if let Some(v) = login.get("logo") {
        let o = object(v, "login.logo")?;
        only_keys(o, &["sprite", "frame", "anchor", "pivot", "offset", "scale"], "login.logo")?;
        let rel_path = sprite_of(o, "login.logo")?;
        let sheet = format!("mod-brand/{mod_id}/logo");
        let d = Logo::new(&sheet);
        let mut l = d.clone().with_placement(
            vec2_of(o, "anchor", "login.logo")?.unwrap_or(d.anchor),
            vec2_of(o, "pivot", "login.logo")?.unwrap_or(d.pivot),
            vec2_of(o, "offset", "login.logo")?.unwrap_or(d.offset),
        );
        if let Some(f) = frame_of(o, "login.logo")? {
            l = l.with_frame(f);
        }
        if let Some(v) = o.get("scale") {
            let scale = v.as_f64().map(|s| s as f32).filter(|s| s.is_finite() && *s > 0.).ok_or("login.logo.scale must be a positive finite number")?;
            l = l.with_scale(scale);
        }
        c.files.insert(sprite_path(&sheet), BrandFileEntry { mod_root: root.to_owned(), rel_path });
        c.brand = c.brand.with_logo(l);
    }
    let want_panel = match login.get("panel") {
        Some(v) => v.as_bool().ok_or("login.panel must be a boolean")?,
        None => c.brand.backdrop.is_some(),
    };
    if want_panel {
        c.brand = c.brand.with_panel(Panel::login());
    }
    let service_name = non_empty_string_of(login, "serviceName", "login")?;
    let title = non_empty_string_of(login, "title", "login")?.or_else(|| service_name.clone());
    let instructions = non_empty_string_of(login, "instructions", "login")?.or_else(|| {
        service_name.as_deref().map(|svc| {
            format!("To use an existing {svc} account, enter the information below and click 'Log In'. Otherwise, click 'Create Account'.")
        })
    });
    if let Some(t) = title {
        c.brand = c.brand.with_title(t);
    }
    if let Some(i) = instructions {
        c.brand = c.brand.with_instructions(i);
    }
    c.service_name = service_name;
    Ok(Some(c))
}

fn selection_log(id: &str, load_order: i32, shadowed: &[&str]) -> String {
    let shadow = if shadowed.is_empty() { String::new() } else { format!("; shadowed: {}", shadowed.join(", ")) };
    format!("login brand: selected mod '{id}' (load order {load_order}){shadow}")
}

/// The brand of the mod with the highest `load_order` (ties: id ascending) among those with a `"login"` section.
/// A config error of the winner is reported and gives no brand; it never falls back to a lower mod's.
pub fn candidate_from_dirs(mods: &[ModDir]) -> Candidate {
    let mut with_login: Vec<(&ModDir, Result<Candidate, String>)> = Vec::new();
    for m in mods {
        let config = Path::new("client.json");
        let path = m.dir.join(config);
        if matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            continue;
        }
        let bytes = match read_confined_bytes(&m.dir, config, MAX_CLIENT_JSON_BYTES) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("login brand: {}: {e}", m.id);
                continue;
            }
        };
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(json) => match parse_login(&m.id, &m.dir, &json) {
                Ok(Some(c)) => with_login.push((m, Ok(c))),
                Ok(None) => {}
                Err(e) if json.get("login").is_some() => with_login.push((m, Err(e))),
                Err(e) => eprintln!("login brand: {}: {e}", m.id),
            },
            Err(e) => eprintln!("login brand: {}: {}: {e}", m.id, path.display()),
        }
    }
    with_login.sort_by(|a, b| b.0.load_order.cmp(&a.0.load_order).then_with(|| a.0.id.cmp(&b.0.id)));
    let mut sorted = with_login.into_iter();
    let Some((winner, result)) = sorted.next() else { return Candidate::default() };
    let shadowed: Vec<&str> = sorted.map(|(m, _)| m.id.as_str()).collect();
    eprintln!("{}", selection_log(&winner.id, winner.load_order, &shadowed));
    match result {
        Ok(c) => c,
        Err(e) => {
            eprintln!("login brand: {}: {e}", winner.id);
            Candidate::default()
        }
    }
}

fn brand_files(inner: Box<dyn Files>, candidate: &Candidate) -> Box<dyn Files> {
    if candidate.files.is_empty() {
        return inner;
    }
    Box::new(BrandFiles { inner, map: candidate.files.clone() })
}

/// [`wrap_files`] for an explicit set of mods (shots and tests); the candidate goes to [`finalize_brand`].
pub fn wrap_files_from_dirs(inner: Box<dyn Files>, mods: &[ModDir]) -> (Box<dyn Files>, Candidate) {
    let candidate = candidate_from_dirs(mods);
    (brand_files(inner, &candidate), candidate)
}

fn enabled_mod_dirs() -> Vec<ModDir> {
    let dirs = crate::mods::with_manager(|m| {
        m.statuses()
            .into_iter()
            .filter(|s| s.enabled)
            .filter_map(|s| match s.source {
                d2_mod::ModSource::Directory(dir) => Some(ModDir { id: s.id.to_string(), load_order: s.load_order, dir }),
                _ => None,
            })
            .collect()
    });
    dirs.unwrap_or_default()
}

/// Serves the enabled mods' brand sprites in front of `inner` (the realm window's file source).
pub fn wrap_files(inner: Box<dyn Files>) -> Box<dyn Files> {
    let candidate = CANDIDATE.get_or_init(|| candidate_from_dirs(&enabled_mod_dirs()));
    brand_files(inner, candidate)
}

/// Checks each configured layer alone against `assets`: an unreadable or malformed sprite, or one larger than
/// [`MAX_DIM`], is reported and dropped (and forgotten by `assets`) without dropping the other layer.
pub fn finalize_brand(candidate: Candidate, assets: &Assets) -> FrontendBrand {
    let mod_id = &candidate.mod_id;
    let keep = |layer: FrontendBrand, sheet: &str| {
        let too_big = |assets: &Assets| assets.sheet(sheet).filter(|s| s.frame_w > MAX_DIM || s.h > MAX_DIM).map(|s| format!("sprite {sheet}: frame {} x {} is over the {MAX_DIM} x {MAX_DIM} limit", s.frame_w, s.h));
        match layer.check(assets).err().or_else(|| too_big(assets)) {
            None => true,
            Some(err) => {
                eprintln!("login brand: {mod_id}: {err}");
                assets.forget_sheet(sheet);
                false
            }
        }
    };
    let mut brand = FrontendBrand::default();
    let had_backdrop = candidate.brand.backdrop.is_some();
    if let Some(b) = candidate.brand.backdrop.clone() {
        if keep(FrontendBrand::default().with_backdrop(b.clone()), &b.sheet) {
            brand = brand.with_backdrop(b);
        }
    }
    if let Some(l) = candidate.brand.logo.clone() {
        if keep(FrontendBrand::default().with_logo(l.clone()), &l.sheet) {
            brand = brand.with_logo(l);
        }
    }
    if let Some(p) = candidate.brand.panel {
        if (!had_backdrop || brand.backdrop.is_some()) && FrontendBrand::default().with_panel(p).check(assets).is_ok() {
            brand = brand.with_panel(p);
        }
    }
    if let Some(title) = candidate.brand.title {
        brand = brand.with_title(title);
    }
    if let Some(instructions) = candidate.brand.instructions {
        brand = brand.with_instructions(instructions);
    }
    brand
}

/// Replaces case-insensitive `Battle.net` (with optional `®`/`(R)` suffix) with `service_name`.
fn replace_battle_net(text: &str, service_name: &str) -> Option<String> {
    const NEEDLE: &[u8] = b"battle.net";
    let bytes = text.as_bytes();
    if bytes.len() < NEEDLE.len() {
        return None;
    }
    let mut out = String::new();
    let mut i = 0;
    let mut changed = false;
    while i < bytes.len() {
        if i + NEEDLE.len() <= bytes.len() && bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            out.push_str(service_name);
            i += NEEDLE.len();
            if text[i..].starts_with('®') {
                i += '®'.len_utf8();
            } else if text[i..].len() >= 3 && text[i..i + 3].eq_ignore_ascii_case("(r)") {
                i += 3;
            }
            changed = true;
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    changed.then_some(out)
}

/// Rewrites installed realm/login/account UI strings mentioning `Battle.net` to the mod's configured
/// `serviceName`, and applies explicit `title` / `instructions` overrides when present. Vanilla (no brand)
/// leaves every string untouched.
pub fn apply_brand_strings(candidate: &Candidate, assets: &mut Assets) {
    if let Some(svc) = candidate.service_name.as_deref() {
        for value in assets.strings.values_mut() {
            if let Some(updated) = replace_battle_net(value, svc) {
                *value = updated;
            }
        }
    }
    if let Some(title) = candidate.brand.title.as_deref() {
        assets.strings.insert("strBattleNetLogin".to_owned(), title.to_owned());
    }
    if let Some(instructions) = candidate.brand.instructions.as_deref() {
        assets.strings.insert("strEnterAccount".to_owned(), instructions.to_owned());
    }
}

/// Runs the early check for the realm window's `assets`, applies any data-driven brand string overrides, and
/// stores the pruned brand for [`current`].
pub fn finalize(assets: &mut Assets) {
    let candidate = CANDIDATE.get().cloned().unwrap_or_default();
    apply_brand_strings(&candidate, assets);
    BRAND.get_or_init(|| finalize_brand(candidate, assets));
}

pub fn current() -> FrontendBrand {
    BRAND.get().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::assets::Sheet;
    use d2r_ui::jsonc::Profile;
    use serde_json::json;

    use crate::realm_ui::lobby_shots::fixture_sprite;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("d2r-client-login-brand-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct MemFiles(HashMap<String, Vec<u8>>);

    impl Files for MemFiles {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).cloned().ok_or_else(|| format!("{rel}: not in the game"))
        }

        fn reads_game_files(&self) -> bool {
            true
        }
    }

    fn game() -> Box<dyn Files> {
        Box::new(MemFiles(HashMap::from([("data/hd/global/ui/panel.sprite".to_owned(), b"game".to_vec())])))
    }

    fn sprite(w: u32, h: u32) -> Vec<u8> {
        fixture_sprite(w, h, 1, |_, _, _| [10, 20, 30, 255])
    }

    fn entry(root: &Path, rel: &str) -> BrandFileEntry {
        BrandFileEntry { mod_root: root.to_owned(), rel_path: PathBuf::from(rel) }
    }

    fn files_with(dir: &TempDir, rel: &str) -> BrandFiles {
        BrandFiles { inner: game(), map: HashMap::from([(sprite_path("mod-brand/example-mod/backdrop"), entry(&dir.0, rel))]) }
    }

    /// An `example-mod` folder with a backdrop and a logo sprite.
    fn example_mod(dir: &TempDir, client_json: &Value) -> ModDir {
        dir.write("art/login-backdrop.sprite", &sprite(64, 36));
        dir.write("art/login-logo.sprite", &sprite(32, 16));
        dir.write("client.json", client_json.to_string().as_bytes());
        ModDir { id: "example-mod".into(), load_order: 0, dir: dir.0.clone() }
    }

    fn login_json(login: Value) -> Value {
        json!({"schemaVersion": 1, "login": login})
    }

    fn parse(dir: &TempDir, json: &Value) -> Result<Option<Candidate>, String> {
        parse_login("example-mod", &dir.0, json)
    }

    #[test]
    fn brand_files_serve_exact_keys_only_and_delegate_everything_else() {
        let dir = TempDir::new();
        dir.write("art/backdrop.sprite", &sprite(8, 4));
        let files = files_with(&dir, "art/backdrop.sprite");
        let bytes = files.read("data/hd/global/ui/mod-brand/example-mod/backdrop.sprite").unwrap();
        assert_eq!(bytes, sprite(8, 4));
        assert_eq!(Sheet::decode("backdrop", &bytes).unwrap().frame_w, 8);
        assert_eq!(files.read("data/hd/global/ui/panel.sprite").unwrap(), b"game");
        for other in ["data/hd/global/ui/mod-brand/example-mod/logo.sprite", "data/hd/global/ui/mod-brand/example-mod/backdrop.sprite/", "data/hd/global/ui/mod-brand/EXAMPLE-MOD/backdrop.sprite", "mod-brand/example-mod/backdrop"] {
            assert!(files.read(other).unwrap_err().contains("not in the game"), "{other}");
        }
        assert!(files.reads_game_files());
    }

    #[test]
    fn the_map_key_is_the_path_assets_asks_for() {
        let dir = TempDir::new();
        let c = parse(&dir_with_art(&dir), &login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite"}, "logo": {"sprite": "art/login-logo.sprite"}}))).unwrap().unwrap();
        let sheets: Vec<String> = [c.brand.backdrop.unwrap().sheet, c.brand.logo.unwrap().sheet].into();
        assert_eq!(sheets, ["mod-brand/example-mod/backdrop", "mod-brand/example-mod/logo"]);
        let mut keys: Vec<&String> = c.files.keys().collect();
        keys.sort();
        assert_eq!(keys, ["data/hd/global/ui/mod-brand/example-mod/backdrop.sprite", "data/hd/global/ui/mod-brand/example-mod/logo.sprite"]);
    }

    fn dir_with_art(dir: &TempDir) -> &TempDir {
        dir.write("art/login-backdrop.sprite", &sprite(64, 36));
        dir.write("art/login-logo.sprite", &sprite(32, 16));
        dir
    }

    #[test]
    fn paths_that_leave_the_mod_folder_are_refused_by_syntax_alone() {
        assert_eq!(resolve_mod_file("art/ok.sprite").unwrap(), Path::new("art/ok.sprite"));
        assert!(resolve_mod_file("art/not-on-disk-yet.sprite").is_ok(), "existence is checked on read, not in the schema");
        for bad in ["../outside.sprite", "art/../../outside.sprite", "/etc/passwd.sprite", "C:\\x.sprite", "art\\ok.sprite", "./art/ok.sprite", "", "art/\0.sprite"] {
            assert!(resolve_mod_file(bad).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_mod_folder_is_refused() {
        let outside = TempDir::new();
        outside.write("secret.sprite", &sprite(4, 4));
        let dir = TempDir::new();
        dir.write("art/ok.sprite", &sprite(4, 4));
        std::os::unix::fs::symlink(outside.0.join("secret.sprite"), dir.0.join("art/link.sprite")).unwrap();
        std::os::unix::fs::symlink(&outside.0, dir.0.join("linked")).unwrap();
        let files = files_with(&dir, "art/link.sprite");
        assert!(files.read("data/hd/global/ui/mod-brand/example-mod/backdrop.sprite").is_err());
        let escaped = files_with(&dir, "linked/secret.sprite");
        assert!(escaped.read("data/hd/global/ui/mod-brand/example-mod/backdrop.sprite").is_err());
    }

    #[test]
    fn a_file_over_16_mib_is_refused() {
        let dir = TempDir::new();
        let path = dir.write("art/big.sprite", &[]);
        let key = "data/hd/global/ui/mod-brand/example-mod/backdrop.sprite";
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(MAX_SPRITE_BYTES).unwrap();
        assert_eq!(files_with(&dir, "art/big.sprite").read(key).unwrap().len() as u64, MAX_SPRITE_BYTES);
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(MAX_SPRITE_BYTES + 1).unwrap();
        assert!(files_with(&dir, "art/big.sprite").read(key).unwrap_err().contains("limit"));
    }

    #[test]
    fn a_png_or_other_non_sprite_path_is_a_config_error() {
        let dir = TempDir::new();
        dir.write("art/login.png", b"png");
        dir.write("art/login.txt", b"txt");
        for rel in ["art/login.png", "art/login.PNG", "art/login.txt", "art/login"] {
            let json = login_json(json!({"backdrop": {"sprite": rel}}));
            let err = parse(&dir, &json).unwrap_err();
            assert!(err.contains(".sprite"), "{rel}: {err}");
        }
        assert!(resolve_mod_file("art/login.png").unwrap_err().contains("PNG"));
    }

    #[test]
    fn client_json_maps_to_a_brand_and_omitted_fields_equal_the_engine_defaults() {
        let dir = TempDir::new();
        let m = example_mod(&dir, &Value::Null);
        let c = parse(&dir, &login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite"}, "logo": {"sprite": "art/login-logo.sprite"}}))).unwrap().unwrap();
        assert_eq!(c.mod_id, m.id);
        assert_eq!(
            c.brand,
            FrontendBrand::default()
                .with_backdrop(Backdrop::new("mod-brand/example-mod/backdrop"))
                .with_panel(Panel::login())
                .with_logo(Logo::new("mod-brand/example-mod/logo")),
        );
        let no_panel = parse(&dir, &login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite"}, "panel": false}))).unwrap().unwrap();
        assert!(no_panel.brand.panel.is_none());
        let logo_only = parse(&dir, &login_json(json!({"logo": {"sprite": "art/login-logo.sprite"}}))).unwrap().unwrap();
        assert!(logo_only.brand.panel.is_none());
        let logo_with_panel = parse(&dir, &login_json(json!({"logo": {"sprite": "art/login-logo.sprite"}, "panel": true}))).unwrap().unwrap();
        assert_eq!(logo_with_panel.brand.panel, Some(Panel::login()));
        assert!(parse(&dir, &login_json(json!({"panel": "yes"}))).is_err());

        // Data-driven serviceName, title and instructions branding
        let svc = parse(&dir, &login_json(json!({"serviceName": "Median XL Online"}))).unwrap().unwrap();
        assert_eq!(svc.service_name.as_deref(), Some("Median XL Online"));
        assert_eq!(svc.brand.title.as_deref(), Some("Median XL Online"));
        assert_eq!(
            svc.brand.instructions.as_deref(),
            Some("To use an existing Median XL Online account, enter the information below and click 'Log In'. Otherwise, click 'Create Account'."),
        );
        let explicit = parse(&dir, &login_json(json!({"serviceName": "Median XL Online", "title": "Custom Title", "instructions": "Custom copy."}))).unwrap().unwrap();
        assert_eq!(explicit.brand.title.as_deref(), Some("Custom Title"));
        assert_eq!(explicit.brand.instructions.as_deref(), Some("Custom copy."));
        for bad in [
            login_json(json!({"serviceName": ""})),
            login_json(json!({"serviceName": "   "})),
            login_json(json!({"title": 123})),
            login_json(json!({"instructions": ""})),
        ] {
            assert!(parse(&dir, &bad).is_err(), "{bad}");
        }
        let mut a = assets();
        a.strings.insert("strBattleNetLogin".into(), "Battle.net Log In".into());
        a.strings.insert("strEnterAccount".into(), "To use an existing Battle.net account, click 'Create New Account'.".into());
        a.strings.insert("strAccountRecoverMessage".into(), "Enter your Battle.net® account name and e-mail.".into());
        a.strings.insert("strConnecting".into(), "Connecting to Battle.net...".into());
        a.strings.insert("strAccountName".into(), "Account Name".into());
        apply_brand_strings(&svc, &mut a);
        assert_eq!(a.text("@strBattleNetLogin"), "Median XL Online");
        assert_eq!(
            a.text("@strEnterAccount"),
            "To use an existing Median XL Online account, enter the information below and click 'Log In'. Otherwise, click 'Create Account'.",
        );
        assert_eq!(a.text("@strAccountRecoverMessage"), "Enter your Median XL Online account name and e-mail.");
        assert_eq!(a.text("@strConnecting"), "Connecting to Median XL Online...");
        assert_eq!(a.text("@strAccountName"), "Account Name");
        let full = login_json(json!({
            "backdrop": {"sprite": "art/login-backdrop.sprite", "frame": 2, "fit": "stretch"},
            "logo": {"sprite": "art/login-logo.sprite", "frame": 1, "anchor": [1.0, 1.0], "pivot": [1.0, 1.0], "offset": [-10.5, -20.0], "scale": 0.5}
        }));
        let c = parse(&dir, &full).unwrap().unwrap();
        assert_eq!(c.brand.backdrop, Some(Backdrop::new("mod-brand/example-mod/backdrop").with_frame(2).with_fit(BackdropFit::Stretch)));
        assert_eq!(c.brand.logo, Some(Logo::new("mod-brand/example-mod/logo").with_frame(1).with_placement([1., 1.], [1., 1.], [-10.5, -20.]).with_scale(0.5)));
        // no login section: no brand; an empty one: a mod with no layers
        assert!(parse(&dir, &json!({"schemaVersion": 1, "realm": {}})).unwrap().is_none());
        assert!(parse(&dir, &login_json(json!({}))).unwrap().unwrap().brand.is_empty());
    }

    #[test]
    fn strict_fields_and_schema_version_are_enforced() {
        let dir = TempDir::new();
        example_mod(&dir, &Value::Null);
        let bd = |extra: Value| {
            let mut o = json!({"sprite": "art/login-backdrop.sprite"});
            o.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            login_json(json!({"backdrop": o}))
        };
        let lg = |extra: Value| {
            let mut o = json!({"sprite": "art/login-logo.sprite"});
            o.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            login_json(json!({"logo": o}))
        };
        for bad in [
            bd(json!({"colour": 1})),
            bd(json!({"frame": -1})),
            bd(json!({"frame": 1.5})),
            lg(json!({"anchor": [0.5]})),
            lg(json!({"anchor": [0.5, "x"]})),
            lg(json!({"offset": [1e60, 0.0]})),
            lg(json!({"scale": 0.0})),
            lg(json!({"scale": -2.0})),
            lg(json!({"scale": "big"})),
            login_json(json!({"banner": {}})),
            login_json(json!({"logo": "art/login-logo.sprite"})),
            login_json(json!(null)),
            json!({"schemaVersion": 2, "login": {}}),
            json!({"schemaVersion": "1", "login": {}}),
            json!([]),
        ] {
            assert!(parse(&dir, &bad).is_err(), "{bad}");
        }
        assert!(parse(&dir, &json!({"login": {}})).is_ok(), "schemaVersion is optional");
        assert!(parse_login("../evil", &dir.0, &login_json(json!({}))).is_err());
        assert!(parse_login("a/b", &dir.0, &login_json(json!({}))).is_err());
    }

    #[test]
    fn fit_strings_parse_and_an_unknown_one_is_an_error() {
        let dir = TempDir::new();
        example_mod(&dir, &Value::Null);
        for (text, fit) in [("cover", BackdropFit::Cover), ("contain", BackdropFit::Contain), ("stretch", BackdropFit::Stretch)] {
            let c = parse(&dir, &login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite", "fit": text}}))).unwrap().unwrap();
            assert_eq!(c.brand.backdrop.unwrap().fit, fit, "{text}");
        }
        for bad in [json!("Cover"), json!("fill"), json!(""), json!(1), json!(null)] {
            let err = parse(&dir, &login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite", "fit": bad}}))).unwrap_err();
            assert!(err.contains("fit"), "{bad}: {err}");
        }
    }

    #[test]
    fn the_mod_with_the_highest_load_order_wins_ties_by_id() {
        let dirs: Vec<TempDir> = (0..4).map(|_| TempDir::new()).collect();
        let mods: Vec<ModDir> = [("zeta", 5), ("alpha", 5), ("high", 9), ("none", 20)]
            .iter()
            .zip(&dirs)
            .map(|(&(id, load_order), dir)| {
                dir.write("art/login-backdrop.sprite", &sprite(8, 8));
                if id != "none" {
                    dir.write("client.json", login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite"}})).to_string().as_bytes());
                }
                ModDir { id: id.into(), load_order, dir: dir.0.clone() }
            })
            .collect();
        // "none" has no client.json, so it never competes
        assert_eq!(candidate_from_dirs(&mods).mod_id, "high");
        assert_eq!(candidate_from_dirs(&[mods[0].clone(), mods[1].clone()]).mod_id, "alpha");
        assert_eq!(candidate_from_dirs(&[mods[1].clone(), mods[0].clone()]).mod_id, "alpha");
        assert!(candidate_from_dirs(&[mods[3].clone()]).brand.is_empty());
        assert!(candidate_from_dirs(&[]).files.is_empty());
        // a winner with a config error gives no brand and does not fall back to a lower mod
        dirs[2].write("client.json", br#"{"login": {"backdrop": {"sprite": "art/login.png"}}}"#);
        let c = candidate_from_dirs(&mods);
        assert!(c.brand.is_empty() && c.files.is_empty());
    }

    #[test]
    fn a_wrapped_mod_serves_its_sprites_to_assets_end_to_end() {
        let dir = TempDir::new();
        let m = example_mod(&dir, &login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite"}, "logo": {"sprite": "art/login-logo.sprite"}})));
        let (files, candidate) = wrap_files_from_dirs(game(), &[m]);
        let key = sprite_path("mod-brand/example-mod/backdrop");
        assert_eq!(Sheet::decode("backdrop", &files.read(&key).unwrap()).unwrap().frame_w, 64);
        assert_eq!(files.read("data/hd/global/ui/panel.sprite").unwrap(), b"game");
        assert_eq!(candidate.brand.backdrop.as_ref().unwrap().sheet, "mod-brand/example-mod/backdrop");
    }

    fn assets() -> Assets {
        Assets::synthetic(Profile::default(), Vec::new(), Default::default())
    }

    fn candidate(brand: FrontendBrand) -> Candidate {
        Candidate { mod_id: "example-mod".into(), brand, service_name: None, files: HashMap::new() }
    }

    fn both() -> FrontendBrand {
        FrontendBrand::default().with_backdrop(Backdrop::new("mod-brand/example-mod/backdrop")).with_logo(Logo::new("mod-brand/example-mod/logo"))
    }

    #[test]
    fn a_failing_layer_is_pruned_and_the_other_layer_is_kept() {
        let a = assets();
        a.insert_sheet("mod-brand/example-mod/backdrop", Sheet::solid("backdrop", 64, 36, 1, [1, 2, 3, 255]));
        // the logo sprite is absent
        let kept = finalize_brand(candidate(both()), &a);
        assert!(kept.logo.is_none());
        assert_eq!(kept.backdrop, both().backdrop);
        assert!(kept.check(&a).is_ok());
        // a logo with a bad placement, the backdrop absent
        let with_logo = || {
            let b = assets();
            b.insert_sheet("mod-brand/example-mod/logo", Sheet::solid("logo", 32, 16, 1, [1, 2, 3, 255]));
            b
        };
        let mut broken = both();
        broken.logo = broken.logo.map(|l| l.with_scale(0.));
        assert!(finalize_brand(candidate(broken.clone()), &with_logo()).is_empty());
        broken.logo = broken.logo.map(|l| l.with_scale(1.));
        let b = with_logo();
        let kept = finalize_brand(candidate(broken), &b);
        assert!(kept.backdrop.is_none() && kept.logo.is_some());
        assert!(finalize_brand(Candidate::default(), &b).is_empty());
    }

    #[test]
    fn a_sheet_over_4096_pixels_is_dropped_and_forgotten() {
        let a = assets();
        a.insert_sheet("mod-brand/example-mod/backdrop", Sheet::solid("backdrop", 4097, 2, 1, [1, 2, 3, 255]));
        a.insert_sheet("mod-brand/example-mod/logo", Sheet::solid("logo", 2, 4097, 1, [1, 2, 3, 255]));
        assert!(finalize_brand(candidate(both()), &a).is_empty());
        for name in ["mod-brand/example-mod/backdrop", "mod-brand/example-mod/logo"] {
            assert!(a.sheet(name).is_none(), "{name} was not forgotten");
        }
        let a = assets();
        a.insert_sheet("mod-brand/example-mod/backdrop", Sheet::solid("backdrop", 4096, 4096, 1, [1, 2, 3, 255]));
        a.insert_sheet("mod-brand/example-mod/logo", Sheet::solid("logo", 4097, 2, 1, [1, 2, 3, 255]));
        let kept = finalize_brand(candidate(both()), &a);
        assert!(kept.backdrop.is_some() && kept.logo.is_none());
        assert!(a.sheet("mod-brand/example-mod/backdrop").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_parent_directory_is_refused_by_the_descriptor_walk() {
        let outside = TempDir::new();
        outside.write("secret.sprite", &sprite(4, 4));
        let dir = TempDir::new();
        dir.write("real/ok.sprite", &sprite(4, 4));
        dir.write("real/deep/ok.sprite", &sprite(4, 4));
        std::os::unix::fs::symlink(&outside.0, dir.0.join("art")).unwrap();
        std::os::unix::fs::symlink(dir.0.join("real"), dir.0.join("alias")).unwrap();
        for rel in ["art/secret.sprite", "alias/ok.sprite", "alias/deep/ok.sprite", "real/deep/../ok.sprite", "../x.sprite", "/x.sprite", ""] {
            assert!(open_confined_regular(&dir.0, Path::new(rel), MAX_SPRITE_BYTES).is_err(), "{rel:?}");
        }
        for rel in ["real/ok.sprite", "real/deep/ok.sprite"] {
            assert_eq!(read_confined_bytes(&dir.0, Path::new(rel), MAX_SPRITE_BYTES).unwrap(), sprite(4, 4), "{rel}");
        }
        let err = files_with(&dir, "art/secret.sprite").read("data/hd/global/ui/mod-brand/example-mod/backdrop.sprite").unwrap_err();
        assert!(err.contains("art/secret.sprite"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_directory_is_refused_without_blocking() {
        let dir = TempDir::new();
        dir.write("art/real.sprite", &sprite(4, 4));
        let fifo = std::ffi::CString::new(dir.0.join("art/fifo.sprite").to_str().unwrap()).unwrap();
        // SAFETY: `fifo` is a valid NUL-terminated path in a fresh temp folder.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        std::fs::create_dir(dir.0.join("art/folder.sprite")).unwrap();
        for rel in ["art/fifo.sprite", "art/folder.sprite"] {
            assert!(open_confined_regular(&dir.0, Path::new(rel), MAX_SPRITE_BYTES).unwrap_err().contains("not a regular file"), "{rel}");
        }
    }

    #[test]
    fn a_missing_or_oversized_logo_keeps_the_valid_backdrop_and_drops_only_the_logo() {
        let config = login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite"}, "logo": {"sprite": "art/login-logo.sprite"}}));
        for oversized in [false, true] {
            let dir = TempDir::new();
            let m = example_mod(&dir, &config);
            let logo = dir.0.join("art/login-logo.sprite");
            if oversized {
                std::fs::OpenOptions::new().write(true).open(&logo).unwrap().set_len(MAX_SPRITE_BYTES + 1).unwrap();
            } else {
                std::fs::remove_file(&logo).unwrap();
            }
            let (files, candidate) = wrap_files_from_dirs(game(), &[m]);
            assert!(candidate.brand.backdrop.is_some() && candidate.brand.logo.is_some(), "the schema alone does not touch the files");
            let a = assets();
            load_sheets(&a, &*files, &candidate);
            let kept = finalize_brand(candidate, &a);
            assert!(kept.backdrop.is_some(), "oversized={oversized}");
            assert!(kept.logo.is_none(), "oversized={oversized}");
            assert!(a.sheet("mod-brand/example-mod/logo").is_none());
            assert!(kept.check(&a).is_ok());
        }
    }

    /// Mirrors `Assets::sheet`: decode what the wrapped reader serves and cache it, or leave the sheet absent.
    fn load_sheets(assets: &Assets, files: &dyn Files, candidate: &Candidate) {
        for key in candidate.files.keys() {
            let name = key.strip_prefix("data/hd/global/ui/").and_then(|k| k.strip_suffix(".sprite")).unwrap();
            if let Ok(sheet) = files.read(key).and_then(|b| Sheet::decode(name, &b)) {
                assets.insert_sheet(name, sheet);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_client_json_is_refused_and_gives_no_brand() {
        let outside = TempDir::new();
        let login = login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite"}}));
        outside.write("client.json", login.to_string().as_bytes());
        let dir = TempDir::new();
        dir.write("art/login-backdrop.sprite", &sprite(8, 8));
        std::os::unix::fs::symlink(outside.0.join("client.json"), dir.0.join("client.json")).unwrap();
        let m = ModDir { id: "example-mod".into(), load_order: 0, dir: dir.0.clone() };
        let c = candidate_from_dirs(&[m]);
        assert!(c.brand.is_empty() && c.files.is_empty());
        assert!(read_confined_bytes(&dir.0, Path::new("client.json"), MAX_CLIENT_JSON_BYTES).is_err());
    }

    #[test]
    fn an_oversized_client_json_is_refused_and_one_at_the_limit_is_read() {
        let dir = TempDir::new();
        let mut text = login_json(json!({"backdrop": {"sprite": "art/login-backdrop.sprite"}})).to_string();
        dir.write("art/login-backdrop.sprite", &sprite(8, 8));
        text.push_str(&" ".repeat(MAX_CLIENT_JSON_BYTES as usize - text.len()));
        dir.write("client.json", text.as_bytes());
        let m = ModDir { id: "example-mod".into(), load_order: 0, dir: dir.0.clone() };
        assert!(candidate_from_dirs(&[m.clone()]).brand.backdrop.is_some());
        text.push(' ');
        dir.write("client.json", text.as_bytes());
        assert!(read_confined_bytes(&dir.0, Path::new("client.json"), MAX_CLIENT_JSON_BYTES).unwrap_err().contains("limit"));
        let c = candidate_from_dirs(&[m]);
        assert!(c.brand.is_empty() && c.files.is_empty());
    }

    #[test]
    fn the_selection_log_names_a_sole_winner_and_the_shadowed_mods() {
        assert_eq!(selection_log("solo", 3, &[]), "login brand: selected mod 'solo' (load order 3)");
        assert_eq!(selection_log("top", 9, &["a", "b"]), "login brand: selected mod 'top' (load order 9); shadowed: a, b");
    }
}
