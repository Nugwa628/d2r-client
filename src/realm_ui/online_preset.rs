//! The realm preset a window was opened from (`--realm-preset` / `D2R_REALM_PRESET` / a mod's `client.json`).

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Map, Value};

use crate::mods::EnabledModDir;

#[allow(dead_code)]
pub const PRESET_FLAG: &str = "--realm-preset";
#[allow(dead_code)]
pub const PRESET_ENV: &str = "D2R_REALM_PRESET";

const MAX_SPKI_PINS: usize = 4;
const DEFAULT_REALM_PORT: u16 = 6112;
const SIDECAR_FILE: &str = "client.json";
const REALM_KEYS: &[&str] =
    &["name", "host", "port", "rustGateway", "d2r", "quicOnly", "caCert", "spkiPins", "defaultMode"];
const SIDECAR_KEYS: &[&str] = &["schemaVersion", "login", "realm"];

static PRESET: OnceLock<Option<PresetState>> = OnceLock::new();
static SOURCE_FILE: OnceLock<Option<PathBuf>> = OnceLock::new();

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RealmPreset {
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub rust_gateway: bool,
    pub d2r: bool,
    pub quic_only: bool,
    pub ca_cert: Option<PathBuf>,
    pub spki_pins: Vec<String>,
}

#[allow(dead_code)]
impl RealmPreset {
    /// The name, or the host when the name is empty.
    pub fn display_name(&self) -> &str {
        if self.name.trim().is_empty() { &self.host } else { &self.name }
    }

    pub fn server(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn realm_label(&self) -> String {
        format!("Realm: {} ({})", self.display_name(), self.host)
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetState {
    Valid(RealmPreset),
    Refused(String),
}

/// Removes `--realm-preset <path>` / `--realm-preset=<path>` from `args` (up to `--`) and returns the path.
#[allow(dead_code)]
pub fn take_startup_flag(args: &mut Vec<String>) -> Result<Option<PathBuf>, String> {
    let eq_prefix = format!("{PRESET_FLAG}=");
    let mut found: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--" {
            break;
        }
        let value = if args[i] == PRESET_FLAG {
            let Some(next) = args.get(i + 1) else {
                return Err(format!("{PRESET_FLAG} requires a file path"));
            };
            if next.starts_with("--") || crate::realm_proof::is_recognized_cli_flag(next) {
                return Err(format!("{PRESET_FLAG} requires a file path, got '{next}'"));
            }
            let value = args.remove(i + 1);
            args.remove(i);
            value
        } else if let Some(rest) = args[i].strip_prefix(&eq_prefix) {
            let value = rest.to_owned();
            args.remove(i);
            value
        } else {
            i += 1;
            continue;
        };
        if value.trim().is_empty() {
            return Err(format!("{PRESET_FLAG} requires a non-empty file path"));
        }
        if found.replace(PathBuf::from(value)).is_some() {
            return Err(format!("{PRESET_FLAG} may be given only once"));
        }
    }
    Ok(found)
}

/// Resolves the start-up preset once, from the flag path, `D2R_REALM_PRESET` or an enabled mod's `client.json`.
#[allow(dead_code)]
pub fn initialize(cli_path: Option<PathBuf>) -> Result<(), String> {
    let env_val = env_preset_value(cli_path.as_deref(), || std::env::var_os(PRESET_ENV))?;
    let enabled = crate::mods::enabled_mod_dirs();
    let state = resolve(cli_path.as_deref(), env_val.as_deref(), &enabled, cfg!(feature = "quic"))?;
    if let Some(PresetState::Refused(err)) = &state {
        eprintln!("d2r-client: realm preset refused: {err}");
    }
    let source = winning_source_file(cli_path.as_deref(), env_val.as_deref());
    let _ = SOURCE_FILE.set(source);
    let _ = PRESET.set(state);
    Ok(())
}

/// `D2R_REALM_PRESET`, read only when no `--realm-preset` path exists; a non-Unicode value then fails closed.
fn env_preset_value(cli_path: Option<&Path>, read_env: impl FnOnce() -> Option<OsString>) -> Result<Option<String>, String> {
    if cli_path.is_some() {
        return Ok(None);
    }
    read_env().map(|v| v.into_string().map_err(|_| format!("{PRESET_ENV} is not valid unicode"))).transpose()
}

/// The absolute preset file of a winning `--realm-preset` or `D2R_REALM_PRESET`; mod sidecars have none.
fn winning_source_file(cli_path: Option<&Path>, env_val: Option<&str>) -> Option<PathBuf> {
    let path = cli_path.or(env_val.map(Path::new))?;
    std::fs::canonicalize(path).or_else(|_| std::path::absolute(path)).ok()
}

pub fn current() -> Option<&'static PresetState> {
    PRESET.get()?.as_ref()
}

#[allow(dead_code)]
pub fn active_preset() -> Option<&'static RealmPreset> {
    match current()? {
        PresetState::Valid(p) => Some(p),
        PresetState::Refused(_) => None,
    }
}

/// The file the active preset was loaded from (`--realm-preset` or `D2R_REALM_PRESET`), `None` for a mod sidecar.
pub fn active_source_file() -> Option<&'static Path> {
    SOURCE_FILE.get()?.as_deref()
}

/// The sign-in label when `server` is the active preset's realm.
pub fn realm_label_for_server(server: &str) -> Option<String> {
    let p = active_preset()?;
    server_matches(&p.server(), server).then(|| p.realm_label())
}

fn server_matches(preset_server: &str, server: &str) -> bool {
    let normalize = |s: &str| {
        let s = s.trim().to_ascii_lowercase();
        s.strip_suffix(&format!(":{DEFAULT_REALM_PORT}")).map_or(s.clone(), str::to_owned)
    };
    normalize(preset_server) == normalize(server)
}

/// First match wins, never merged: CLI, then env, then the single enabled mod that declares a realm.
pub(super) fn resolve(
    cli_path: Option<&Path>,
    env_val: Option<&str>,
    enabled_mods: &[EnabledModDir],
    quic_compiled: bool,
) -> Result<Option<PresetState>, String> {
    if let Some(path) = cli_path {
        return load_preset_file(path, quic_compiled).map(|p| Some(PresetState::Valid(p)));
    }
    if let Some(val) = env_val {
        if val.trim().is_empty() {
            return Err(format!("{PRESET_ENV} is set but empty; give a realm preset file path or unset it"));
        }
        return load_preset_file(Path::new(val), quic_compiled).map(|p| Some(PresetState::Valid(p)));
    }
    Ok(resolve_mod_sidecars(enabled_mods, quic_compiled))
}

/// Where a relative or absolute `caCert` may point.
enum CaRule<'a> {
    /// Preset file sources: absolute allowed, relative to the preset file's folder.
    PresetFile { dir: &'a Path },
    /// Mod sidecar: relative, inside the mod folder after symlinks resolve.
    ModSidecar { mod_dir: &'a Path },
}

pub(super) fn load_preset_file(path: &Path, quic_compiled: bool) -> Result<RealmPreset, String> {
    let shown = path.display();
    let canonical = std::fs::canonicalize(path).map_err(|e| format!("realm preset {shown}: cannot open: {e}"))?;
    let text = std::fs::read_to_string(&canonical).map_err(|e| format!("realm preset {shown}: cannot read: {e}"))?;
    reject_duplicate_json_keys(&text).map_err(|e| format!("realm preset {shown}: {e}"))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("realm preset {shown}: invalid JSON: {e}"))?;
    let dir = canonical.parent().unwrap_or(Path::new("."));
    parse_realm(&value, &CaRule::PresetFile { dir }, quic_compiled).map_err(|e| format!("realm preset {shown}: {e}"))
}

struct SidecarRealm {
    id: String,
    outcome: Result<RealmPreset, String>,
}

fn resolve_mod_sidecars(enabled_mods: &[EnabledModDir], quic_compiled: bool) -> Option<PresetState> {
    let mut declared: Vec<SidecarRealm> = Vec::new();
    for m in enabled_mods {
        let file = m.dir.join(SIDECAR_FILE);
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&text) else {
            eprintln!("d2r-client: mod '{}': {} is not a JSON object; ignored for the realm preset", m.id, file.display());
            continue;
        };
        let Some(realm) = root.get("realm") else { continue };
        if realm.is_null() {
            if has_duplicate_top_level_key(&text, "realm") {
                declared.push(SidecarRealm {
                    id: m.id.clone(),
                    outcome: Err(format!("mod '{}' {}: duplicate JSON key 'realm'", m.id, file.display())),
                });
            }
            continue;
        }
        let outcome = reject_duplicate_json_keys(&text)
            .and_then(|()| check_sidecar_header(&root))
            .and_then(|()| parse_realm(realm, &CaRule::ModSidecar { mod_dir: &m.dir }, quic_compiled))
            .map_err(|e| format!("mod '{}' {}: {e}", m.id, file.display()));
        declared.push(SidecarRealm { id: m.id.clone(), outcome });
    }
    declared.sort_by(|a, b| a.id.cmp(&b.id));
    match declared.len() {
        0 => None,
        1 => Some(match declared.remove(0).outcome {
            Ok(p) => PresetState::Valid(p),
            Err(e) => PresetState::Refused(e),
        }),
        _ => {
            let ids: Vec<&str> = declared.iter().map(|d| d.id.as_str()).collect();
            Some(PresetState::Refused(format!(
                "more than one enabled mod declares a realm ({}); enable only one",
                ids.join(", ")
            )))
        }
    }
}

/// Refuses a JSON object that repeats a key (after escapes are decoded), at any depth. Syntax errors are left to the
/// JSON parser, so a malformed text passes here and fails there.
fn reject_duplicate_json_keys(src: &str) -> Result<(), String> {
    let mut scan = KeyScan { bytes: src.as_bytes(), at: 0, check_dups: true };
    match scan.value(0) {
        Err(Scan::Duplicate(key)) => Err(format!("duplicate JSON key '{key}'")),
        Ok(()) | Err(Scan::Malformed) => Ok(()),
    }
}

/// Reports whether a top-level JSON object repeats `target` (after escapes are decoded), independently of any
/// duplicates inside nested values.
fn has_duplicate_top_level_key(src: &str, target: &str) -> bool {
    let mut scan = KeyScan { bytes: src.as_bytes(), at: 0, check_dups: false };
    scan.skip_ws();
    if scan.expect(b'{').is_err() {
        return false;
    }
    scan.skip_ws();
    if scan.peek() == Some(b'}') {
        return false;
    }
    let mut count = 0usize;
    loop {
        scan.skip_ws();
        let Ok(key) = scan.string() else { return false };
        if key == target {
            count += 1;
            if count > 1 {
                return true;
            }
        }
        scan.skip_ws();
        if scan.expect(b':').is_err() || scan.value(1).is_err() {
            return false;
        }
        scan.skip_ws();
        match scan.peek() {
            Some(b',') => scan.at += 1,
            Some(b'}') => return false,
            _ => return false,
        }
    }
}

enum Scan {
    Duplicate(String),
    Malformed,
}

struct KeyScan<'a> {
    bytes: &'a [u8],
    at: usize,
    check_dups: bool,
}

impl KeyScan<'_> {
    /// The parser's own nesting limit; deeper text is malformed.
    const MAX_DEPTH: usize = 128;

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.at += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), Scan> {
        if self.peek() == Some(byte) {
            self.at += 1;
            Ok(())
        } else {
            Err(Scan::Malformed)
        }
    }

    fn value(&mut self, depth: usize) -> Result<(), Scan> {
        if depth > Self::MAX_DEPTH {
            return Err(Scan::Malformed);
        }
        self.skip_ws();
        match self.peek().ok_or(Scan::Malformed)? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => self.string().map(drop),
            _ => {
                let start = self.at;
                while !matches!(self.peek(), None | Some(b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n')) {
                    self.at += 1;
                }
                if self.at == start { Err(Scan::Malformed) } else { Ok(()) }
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<(), Scan> {
        self.expect(b'{')?;
        let mut keys = HashSet::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            self.value(depth + 1)?;
            if self.check_dups && !keys.insert(key.clone()) {
                return Err(Scan::Duplicate(key));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(());
                }
                _ => return Err(Scan::Malformed),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<(), Scan> {
        self.expect(b'[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(());
        }
        loop {
            self.value(depth + 1)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(());
                }
                _ => return Err(Scan::Malformed),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, Scan> {
        let digits = self.bytes.get(self.at..self.at + 4).ok_or(Scan::Malformed)?;
        let text = std::str::from_utf8(digits).map_err(|_| Scan::Malformed)?;
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Scan::Malformed);
        }
        self.at += 4;
        u32::from_str_radix(text, 16).map_err(|_| Scan::Malformed)
    }

    /// A string token with its escapes decoded.
    fn string(&mut self) -> Result<String, Scan> {
        self.expect(b'"')?;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let byte = self.peek().ok_or(Scan::Malformed)?;
            self.at += 1;
            match byte {
                b'"' => return String::from_utf8(out).map_err(|_| Scan::Malformed),
                0..=0x1f => return Err(Scan::Malformed),
                b'\\' => {
                    let esc = self.peek().ok_or(Scan::Malformed)?;
                    self.at += 1;
                    let ch = match esc {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let first = self.hex4()?;
                            let code = match first {
                                0xD800..=0xDBFF => {
                                    self.expect(b'\\')?;
                                    self.expect(b'u')?;
                                    let low = self.hex4()?;
                                    if !(0xDC00..=0xDFFF).contains(&low) {
                                        return Err(Scan::Malformed);
                                    }
                                    0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00)
                                }
                                0xDC00..=0xDFFF => return Err(Scan::Malformed),
                                other => other,
                            };
                            char::from_u32(code).ok_or(Scan::Malformed)?
                        }
                        _ => return Err(Scan::Malformed),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                other => out.push(other),
            }
        }
    }
}

fn check_sidecar_header(root: &Map<String, Value>) -> Result<(), String> {
    if let Some(key) = root.keys().find(|k| !SIDECAR_KEYS.contains(&k.as_str())) {
        return Err(format!("unknown key '{key}'"));
    }
    match root.get("schemaVersion") {
        None => Ok(()),
        Some(v) if v.as_u64() == Some(1) => Ok(()),
        Some(v) => Err(format!("schemaVersion must be 1, found {v}")),
    }
}

/// Mirrors the launcher's `BrandRealm` parse and `validate`, plus the client's CA path and load rules.
fn parse_realm(value: &Value, ca_rule: &CaRule<'_>, quic_compiled: bool) -> Result<RealmPreset, String> {
    let obj = value.as_object().ok_or("realm must be a JSON object")?;
    if let Some(key) = obj.keys().find(|k| !REALM_KEYS.contains(&k.as_str())) {
        return Err(format!("realm has an unknown field '{key}'"));
    }
    let bool_field = |key: &str, default: bool| -> Result<bool, String> {
        match obj.get(key) {
            None => Ok(default),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("realm.{key} must be true or false")),
        }
    };
    let name = match obj.get("name") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("realm.name must be text".into()),
    };
    if name.chars().any(char::is_control) {
        return Err("realm.name must not contain control characters".into());
    }
    let host = match obj.get("host") {
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("realm.host must be text".into()),
        None => return Err("realm.host is required".into()),
    };
    if !is_realm_host(&host) {
        return Err(format!("realm.host '{host}' must be a DNS name or IPv4 address without port or scheme"));
    }
    let port = match obj.get("port") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(p) if (1..=65535).contains(&p) => Some(p as u16),
            _ => return Err("realm.port must be 1-65535".into()),
        },
    };
    let rust_gateway = bool_field("rustGateway", true)?;
    let d2r = bool_field("d2r", true)?;
    if d2r && !rust_gateway {
        return Err("realm.d2r requires realm.rustGateway".into());
    }
    let quic_only = bool_field("quicOnly", false)?;
    let ca_rel = match obj.get("caCert") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err("realm.caCert must be text".into()),
    };
    if let Some(ca) = ca_rel {
        if !has_cert_extension(ca) {
            return Err(format!("realm.caCert '{ca}' must be a .pem or .crt file"));
        }
    }
    if quic_only && ca_rel.is_none() {
        return Err("realm.quicOnly requires realm.caCert (the client fails closed without a realm CA root)".into());
    }
    let spki_pins = match obj.get("spkiPins") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| "realm.spkiPins entries must be text".to_owned()))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("realm.spkiPins must be a list".into()),
    };
    if !quic_only && (ca_rel.is_some() || !spki_pins.is_empty()) {
        return Err("realm.caCert and realm.spkiPins only apply with realm.quicOnly".into());
    }
    if quic_only && !quic_compiled {
        return Err("realm.quicOnly needs a client built with the quic feature".into());
    }
    if spki_pins.len() > MAX_SPKI_PINS {
        return Err(format!("realm.spkiPins allows at most {MAX_SPKI_PINS} pins"));
    }
    let mut seen = HashSet::new();
    for pin in &spki_pins {
        if !is_sha256_hex(pin) {
            return Err(format!("realm.spkiPins entry '{pin}' must be 64 lower-case hex characters"));
        }
        if !seen.insert(pin.as_str()) {
            return Err(format!("realm.spkiPins entry '{pin}' is listed twice"));
        }
    }
    match obj.get("defaultMode") {
        None => {}
        Some(Value::String(s)) if s == "offline" || s == "online" => {}
        Some(_) => return Err("realm.defaultMode must be \"offline\" or \"online\"".into()),
    }
    let ca_cert = ca_rel.map(|rel| resolve_ca(rel, ca_rule)).transpose()?;
    Ok(RealmPreset { name, host, port, rust_gateway, d2r, quic_only, ca_cert, spki_pins })
}

/// Resolves `caCert` under the source's path rules and loads it, so a broken CA fails the preset up front.
fn resolve_ca(rel: &str, rule: &CaRule<'_>) -> Result<PathBuf, String> {
    let path = match rule {
        CaRule::PresetFile { dir } => {
            let given = Path::new(rel);
            if given.is_absolute() { given.to_path_buf() } else { dir.join(given) }
        }
        CaRule::ModSidecar { mod_dir } => confine_in_mod(rel, mod_dir)?,
    };
    let meta = std::fs::metadata(&path).map_err(|e| format!("realm.caCert {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("realm.caCert {} is not a regular file", path.display()));
    }
    d2_realm_tls::load_pem_certs(&path).map_err(|e| format!("realm.caCert: {e}"))?;
    Ok(path)
}

fn confine_in_mod(rel: &str, mod_dir: &Path) -> Result<PathBuf, String> {
    let bad = || format!("realm.caCert '{rel}' must be a relative path inside the mod folder (no '..', no absolute path)");
    if rel.is_empty() || rel.contains(['\\', ':']) || rel.chars().any(char::is_control) {
        return Err(bad());
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() || !rel_path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(bad());
    }
    let root = std::fs::canonicalize(mod_dir).map_err(|e| format!("mod folder {}: {e}", mod_dir.display()))?;
    let resolved = std::fs::canonicalize(root.join(rel_path))
        .map_err(|e| format!("realm.caCert '{rel}' in {}: {e}", mod_dir.display()))?;
    if resolved == root || !resolved.starts_with(&root) {
        return Err(format!("realm.caCert '{rel}' resolves outside the mod folder"));
    }
    Ok(resolved)
}

fn has_cert_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".pem") || lower.ends_with(".crt")
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// An RFC 1123 host name (labels of letters, digits and inner hyphens) or a dotted IPv4 address.
fn is_realm_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return host.parse::<std::net::Ipv4Addr>().is_ok();
    }
    host.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    const PIN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const PIN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir()
                .join(format!("d2r-online-preset-{}-{tag}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn cert_pem() -> &'static str {
        static PEM: OnceLock<String> = OnceLock::new();
        PEM.get_or_init(|| {
            let dir = TempDir::new("cert");
            let files = crate::realm_proof::EphemeralHostCertFiles::generate_in(dir.path()).expect("test cert");
            fs::read_to_string(files.cert_path()).expect("read test cert")
        })
    }

    fn mod_dir(id: &str, order: i32, dir: &Path) -> EnabledModDir {
        EnabledModDir { id: id.to_owned(), load_order: order, dir: dir.to_path_buf() }
    }

    fn tcp_json() -> String {
        r#"{"name":"Example Realm","host":"realm.example.invalid","port":6113,"defaultMode":"online"}"#.to_owned()
    }

    fn quic_json(ca: &str, pins: &[&str]) -> String {
        let pins: Vec<String> = pins.iter().map(|p| format!("\"{p}\"")).collect();
        format!(
            r#"{{"host":"192.0.2.10","quicOnly":true,"caCert":{},"spkiPins":[{}]}}"#,
            Value::String(ca.to_owned()),
            pins.join(",")
        )
    }

    fn parse_preset(text: &str, quic: bool) -> Result<RealmPreset, String> {
        let dir = TempDir::new("parse");
        dir.write("ca.pem", cert_pem());
        let file = dir.write("realm.json", text);
        load_preset_file(&file, quic)
    }

    fn sidecar_state(id: &str, client_json: &str, setup: impl FnOnce(&Path)) -> Option<PresetState> {
        let root = TempDir::new("mod");
        let m = root.path().join(id);
        fs::create_dir_all(&m).unwrap();
        setup(&m);
        fs::write(m.join("client.json"), client_json).unwrap();
        resolve_mod_sidecars(&[mod_dir(id, 0, &m)], true)
    }

    #[test]
    fn tcp_only_preset_with_optional_fields_omitted() {
        let p = parse_preset(r#"{"host":"realm.example.invalid"}"#, false).unwrap();
        assert_eq!(p.name, "");
        assert_eq!(p.port, None);
        assert!(p.rust_gateway && p.d2r && !p.quic_only);
        assert!(p.ca_cert.is_none() && p.spki_pins.is_empty());
        assert_eq!(p.realm_label(), "Realm: realm.example.invalid (realm.example.invalid)");
    }

    #[test]
    fn tcp_preset_with_name_port_and_default_mode() {
        let p = parse_preset(&tcp_json(), false).unwrap();
        assert_eq!(p.server(), "realm.example.invalid:6113");
        assert_eq!(p.realm_label(), "Realm: Example Realm (realm.example.invalid)");
    }

    #[test]
    fn launcher_quic_preset_with_absolute_staged_ca_and_pins() {
        let dir = TempDir::new("quic");
        let ca = dir.write("realm/realm-ca-0123456789abcdef.pem", cert_pem());
        let file = dir.write("realm/realm.json", &quic_json(ca.to_str().unwrap(), &[PIN_A, PIN_B]));
        let p = load_preset_file(&file, true).unwrap();
        assert!(p.quic_only);
        assert_eq!(p.ca_cert.as_deref(), Some(ca.as_path()));
        assert_eq!(p.spki_pins, vec![PIN_A.to_owned(), PIN_B.to_owned()]);
    }

    #[test]
    fn relative_ca_resolves_against_the_preset_folder() {
        let dir = TempDir::new("relca");
        dir.write("certs/ca.crt", cert_pem());
        let file = dir.write("realm.json", &quic_json("certs/ca.crt", &[]));
        let p = load_preset_file(&file, true).unwrap();
        let expected = fs::canonicalize(dir.path()).unwrap().join("certs/ca.crt");
        assert_eq!(p.ca_cert, Some(expected));
    }

    #[test]
    fn invalid_presets_are_rejected() {
        let ca = "ca.pem";
        let cases: Vec<(String, &str)> = vec![
            (r#"{"host":"realm.example.invalid","extra":1}"#.into(), "unknown field"),
            (r#"{"host":"[::1]"}"#.into(), "realm.host"),
            (r#"{"host":"::1"}"#.into(), "realm.host"),
            (r#"{"host":"realm.example.invalid:6112"}"#.into(), "realm.host"),
            (r#"{"host":"https://realm.example.invalid"}"#.into(), "realm.host"),
            (r#"{"host":"999.1.1.1"}"#.into(), "realm.host"),
            (r#"{"name":"a\nb","host":"realm.example.invalid"}"#.into(), "control"),
            (r#"{"name":"x"}"#.into(), "host is required"),
            (r#"{"host":"realm.example.invalid","port":0}"#.into(), "1-65535"),
            (r#"{"host":"realm.example.invalid","port":65536}"#.into(), "1-65535"),
            (r#"{"host":"realm.example.invalid","rustGateway":false}"#.into(), "requires realm.rustGateway"),
            (r#"{"host":"realm.example.invalid","rustGateway":"yes"}"#.into(), "true or false"),
            (format!(r#"{{"host":"realm.example.invalid","caCert":"{ca}"}}"#), "only apply with realm.quicOnly"),
            (format!(r#"{{"host":"realm.example.invalid","spkiPins":["{PIN_A}"]}}"#), "only apply with realm.quicOnly"),
            (r#"{"host":"realm.example.invalid","quicOnly":true}"#.into(), "requires realm.caCert"),
            (quic_json("ca.txt", &[]), ".pem or .crt"),
            (quic_json(ca, &[PIN_A, PIN_A]), "listed twice"),
            (quic_json(ca, &[&PIN_A.to_uppercase()]), "lower-case hex"),
            (quic_json(ca, &["abcd"]), "lower-case hex"),
            (quic_json(ca, &[PIN_A, PIN_B, &"c".repeat(64), &"d".repeat(64), &"e".repeat(64)]), "at most 4"),
            (r#"{"host":"realm.example.invalid","defaultMode":"both"}"#.into(), "defaultMode"),
            (r#"{"host":"realm.example.invalid","defaultMode":null}"#.into(), "defaultMode"),
            (quic_json("missing.pem", &[]), "realm.caCert"),
            ("[]".into(), "JSON object"),
            ("not json".into(), "invalid JSON"),
        ];
        for (text, needle) in cases {
            let err = parse_preset(&text, true).expect_err(&text);
            assert!(err.contains(needle), "{text}: {err}");
        }
    }

    #[test]
    fn unparsable_and_empty_pem_are_rejected_at_parse_time() {
        let dir = TempDir::new("badpem");
        dir.write("garbage.pem", "-----BEGIN CERTIFICATE-----\n!!!notbase64!!!\n-----END CERTIFICATE-----\n");
        dir.write("empty.pem", "no certificate here\n");
        for name in ["garbage.pem", "empty.pem"] {
            let file = dir.write("realm.json", &quic_json(name, &[]));
            let err = load_preset_file(&file, true).unwrap_err();
            assert!(err.contains("realm.caCert"), "{name}: {err}");
        }
        fs::create_dir_all(dir.path().join("dir.pem")).unwrap();
        let file = dir.write("realm.json", &quic_json("dir.pem", &[]));
        assert!(load_preset_file(&file, true).unwrap_err().contains("not a regular file"));
    }

    #[test]
    fn quic_only_needs_a_quic_build() {
        let text = quic_json("ca.pem", &[PIN_A]);
        assert!(parse_preset(&text, true).is_ok());
        assert!(parse_preset(&text, false).unwrap_err().contains("quic feature"));
    }

    #[test]
    fn cli_beats_env_beats_sidecar() {
        let dir = TempDir::new("prec");
        let cli = dir.write("cli.json", r#"{"host":"cli.example.invalid"}"#);
        let env = dir.write("env.json", r#"{"host":"env.example.invalid"}"#);
        let mod_root = dir.path().join("mods/example-mod");
        fs::create_dir_all(&mod_root).unwrap();
        fs::write(mod_root.join("client.json"), r#"{"realm":{"host":"mod.example.invalid"}}"#).unwrap();
        let mods = [mod_dir("example-mod", 0, &mod_root)];
        let host = |state: Option<PresetState>| match state {
            Some(PresetState::Valid(p)) => p.host,
            other => panic!("unexpected {other:?}"),
        };
        let env_str = env.to_str().unwrap();
        assert_eq!(host(resolve(Some(&cli), Some(env_str), &mods, true).unwrap()), "cli.example.invalid");
        assert_eq!(host(resolve(None, Some(env_str), &mods, true).unwrap()), "env.example.invalid");
        assert_eq!(host(resolve(None, None, &mods, true).unwrap()), "mod.example.invalid");
        assert_eq!(resolve(None, None, &[], true).unwrap(), None);
    }

    #[test]
    fn cli_and_env_errors_are_startup_errors_and_never_fall_through() {
        let dir = TempDir::new("fatal");
        let good = dir.write("good.json", r#"{"host":"env.example.invalid"}"#);
        let bad = dir.write("bad.json", r#"{"host":"env.example.invalid","oops":1}"#);
        let mod_root = dir.path().join("mod");
        fs::create_dir_all(&mod_root).unwrap();
        fs::write(mod_root.join("client.json"), r#"{"realm":{"host":"mod.example.invalid"}}"#).unwrap();
        let mods = [mod_dir("example-mod", 0, &mod_root)];
        assert!(resolve(Some(&bad), Some(good.to_str().unwrap()), &mods, true).is_err());
        assert!(resolve(Some(&dir.path().join("missing.json")), None, &mods, true).is_err());
        assert!(resolve(None, Some(bad.to_str().unwrap()), &mods, true).is_err());
        assert!(resolve(None, Some("  "), &mods, true).unwrap_err().contains(PRESET_ENV));
        assert!(resolve(None, Some(""), &[], true).is_err());
        assert!(resolve(Some(&good), Some(""), &[], true).is_ok());
    }

    #[test]
    fn sidecar_single_valid_mod() {
        let state = sidecar_state(
            "example-mod",
            &format!(
                r#"{{"schemaVersion":1,"login":{{"x":1}},"realm":{}}}"#,
                quic_json("certs/ca.pem", &[PIN_A])
            ),
            |m| {
                fs::create_dir_all(m.join("certs")).unwrap();
                fs::write(m.join("certs/ca.pem"), cert_pem()).unwrap();
            },
        );
        match state {
            Some(PresetState::Valid(p)) => {
                assert!(p.quic_only);
                assert!(p.ca_cert.unwrap().ends_with("certs/ca.pem"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn sidecar_without_realm_is_skipped() {
        for text in [r#"{"schemaVersion":1,"login":{}}"#, r#"{"realm":null}"#] {
            assert_eq!(sidecar_state("example-mod", text, |_| {}), None, "{text}");
        }
        assert_eq!(resolve_mod_sidecars(&[mod_dir("example-mod", 0, Path::new("/nonexistent/example-mod"))], true), None);
    }

    #[test]
    fn sidecar_single_broken_mod_is_refused() {
        let cases = [
            r#"{"realm":{"host":"realm.example.invalid","bogus":1}}"#,
            r#"{"schemaVersion":2,"realm":{"host":"realm.example.invalid"}}"#,
            r#"{"extra":1,"realm":{"host":"realm.example.invalid"}}"#,
            r#"{"realm":{"host":"::1"}}"#,
        ];
        for text in cases {
            match sidecar_state("example-mod", text, |_| {}) {
                Some(PresetState::Refused(e)) => assert!(e.contains("example-mod"), "{e}"),
                other => panic!("{text}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn two_declaring_mods_are_refused_naming_both_sorted() {
        let dir = TempDir::new("two");
        let mut mods = Vec::new();
        for (id, text) in [
            ("zeta-mod", r#"{"realm":{"host":"z.example.invalid"}}"#),
            ("alpha-mod", r#"{"realm":{"host":"bad host"}}"#),
            ("quiet-mod", r#"{"login":{}}"#),
        ] {
            let m = dir.path().join(id);
            fs::create_dir_all(&m).unwrap();
            fs::write(m.join("client.json"), text).unwrap();
            mods.push(mod_dir(id, 0, &m));
        }
        match resolve_mod_sidecars(&mods, true) {
            Some(PresetState::Refused(e)) => {
                assert!(e.contains("alpha-mod, zeta-mod"), "{e}");
                assert!(!e.contains("quiet-mod"), "{e}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn sidecar_ca_path_confinement() {
        let abs = format!("/{}", "etc/ca.pem");
        for ca in ["../outside.pem", "a/../../outside.pem", abs.as_str(), "C:\\ca.pem", "a\\ca.pem", "./ca.pem", "ca.txt"] {
            let state = sidecar_state(
                "example-mod",
                &format!(r#"{{"realm":{}}}"#, quic_json(ca, &[])),
                |m| {
                    fs::write(m.join("ca.pem"), cert_pem()).unwrap();
                    fs::write(m.join("../outside.pem"), cert_pem()).unwrap();
                },
            );
            assert!(matches!(state, Some(PresetState::Refused(_))), "{ca}: {state:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn sidecar_symlink_escape_is_refused() {
        let outer = TempDir::new("link");
        let target = outer.write("outside/ca.pem", cert_pem());
        let m = outer.path().join("mods/example-mod");
        fs::create_dir_all(&m).unwrap();
        std::os::unix::fs::symlink(&target, m.join("ca.pem")).unwrap();
        std::os::unix::fs::symlink(outer.path().join("outside"), m.join("dir")).unwrap();
        for ca in ["ca.pem", "dir/ca.pem"] {
            fs::write(m.join("client.json"), format!(r#"{{"realm":{}}}"#, quic_json(ca, &[]))).unwrap();
            match resolve_mod_sidecars(&[mod_dir("example-mod", 0, &m)], true) {
                Some(PresetState::Refused(e)) => assert!(e.contains("outside the mod folder"), "{ca}: {e}"),
                other => panic!("{ca}: unexpected {other:?}"),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn sidecar_symlink_staying_inside_is_allowed() {
        let outer = TempDir::new("inlink");
        let m = outer.path().join("example-mod");
        outer.write("example-mod/real/ca.pem", cert_pem());
        std::os::unix::fs::symlink(m.join("real/ca.pem"), m.join("ca.pem")).unwrap();
        fs::write(m.join("client.json"), format!(r#"{{"realm":{}}}"#, quic_json("ca.pem", &[]))).unwrap();
        assert!(matches!(resolve_mod_sidecars(&[mod_dir("example-mod", 0, &m)], true), Some(PresetState::Valid(_))));
    }

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn take_startup_flag_forms() {
        let mut a = argv(&["--no-mods", "--realm-preset", "/p/realm.json", "realm", "--server", "x"]);
        assert_eq!(take_startup_flag(&mut a).unwrap(), Some(PathBuf::from("/p/realm.json")));
        assert_eq!(a, argv(&["--no-mods", "realm", "--server", "x"]));
        let mut b = argv(&["--realm-preset=/p/realm.json", "realm"]);
        assert_eq!(take_startup_flag(&mut b).unwrap(), Some(PathBuf::from("/p/realm.json")));
        assert_eq!(b, argv(&["realm"]));
        let mut none = argv(&["realm"]);
        assert_eq!(take_startup_flag(&mut none).unwrap(), None);
        assert_eq!(none, argv(&["realm"]));
    }

    #[test]
    fn take_startup_flag_errors() {
        for bad in [
            argv(&["--realm-preset"]),
            argv(&["--realm-preset", ""]),
            argv(&["--realm-preset", "  "]),
            argv(&["--realm-preset="]),
            argv(&["--realm-preset", "--server", "x"]),
            argv(&["--realm-preset", "--realm-preset=a"]),
            argv(&["--realm-preset", "a", "--realm-preset", "b"]),
            argv(&["--realm-preset=a", "--realm-preset=b"]),
            argv(&["--realm-preset", "a", "--realm-preset=a"]),
            argv(&["--realm-preset", "--", "realm"]),
            argv(&["--realm-preset", "--no-mods", "realm"]),
        ] {
            assert!(take_startup_flag(&mut bad.clone()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn realm_preset_before_double_dash_is_a_missing_value_and_leaves_the_argv_alone() {
        let mut a = argv(&["--realm-preset", "--", "realm"]);
        let err = take_startup_flag(&mut a).unwrap_err();
        assert!(err.contains("requires a file path"), "{err}");
        assert_eq!(a, argv(&["--realm-preset", "--", "realm"]));
    }

    #[test]
    fn take_startup_flag_stops_at_double_dash() {
        let mut a = argv(&["--realm-preset", "a.json", "--", "--realm-preset", "b.json"]);
        assert_eq!(take_startup_flag(&mut a).unwrap(), Some(PathBuf::from("a.json")));
        assert_eq!(a, argv(&["--", "--realm-preset", "b.json"]));
        let mut b = argv(&["--", "--realm-preset"]);
        assert_eq!(take_startup_flag(&mut b).unwrap(), None);
        assert_eq!(b, argv(&["--", "--realm-preset"]));
    }

    #[test]
    fn realm_label_and_server_matching() {
        let preset = |port| RealmPreset {
            name: String::new(),
            host: "Realm.Example.Invalid".into(),
            port,
            rust_gateway: true,
            d2r: true,
            quic_only: false,
            ca_cert: None,
            spki_pins: vec![],
        };
        let named = RealmPreset { name: "Example".into(), ..preset(None) };
        assert_eq!(named.realm_label(), "Realm: Example (Realm.Example.Invalid)");
        assert_eq!(preset(None).realm_label(), "Realm: Realm.Example.Invalid (Realm.Example.Invalid)");
        let none = preset(None).server();
        let custom = preset(Some(7000)).server();
        let default = preset(Some(6112)).server();
        assert!(server_matches(&none, "realm.example.invalid"));
        assert!(server_matches(&none, "REALM.example.invalid:6112"));
        assert!(server_matches(&default, "realm.example.invalid"));
        assert!(server_matches(&custom, "realm.example.invalid:7000"));
        assert!(!server_matches(&custom, "realm.example.invalid"));
        assert!(!server_matches(&none, "realm.example.invalid:7000"));
        assert!(!server_matches(&none, "other.example.invalid"));
    }

    #[test]
    fn no_active_preset_gives_no_label() {
        assert_eq!(realm_label_for_server("realm.example.invalid"), None);
    }

    #[test]
    fn duplicate_json_keys_are_rejected_at_any_depth_and_after_escape_decoding() {
        for text in [
            r#"{"host":"a","host":"b"}"#,
            r#"{"host":"a","h\u006fst":"b"}"#,
            r#"{"a":{"x":1,"x":2}}"#,
            r#"{"a":[{"x":1},{"y":1,"y":2}]}"#,
            r#"{"q\"":1,"q\u0022":2}"#,
            r#"{"\ud83d\ude00":1,"\ud83d\ude00":2}"#,
            r#"  {"a" : 1 , "a" : null}  "#,
        ] {
            let err = reject_duplicate_json_keys(text).expect_err(text);
            assert!(err.contains("duplicate JSON key"), "{text}: {err}");
        }
        assert!(reject_duplicate_json_keys(r#"{"host":"a","host":"b"}"#).unwrap_err().contains("'host'"));
    }

    #[test]
    fn distinct_and_nested_json_keys_pass_the_duplicate_check() {
        for text in [
            r#"{"a":{"x":1},"b":{"x":2},"c":[{"x":1},{"x":2}]}"#,
            r#"{"a\\":1,"a":2,"a\"":3,"a\n":4}"#,
            r#"{"s":"a\"b\\c\u0041 {\"x\":1,\"x\":2}","t":[1,2.5e3,true,false,null,"x"]}"#,
            r#"{"k":"\ud83d\ude00","\ud83d\ude01":1}"#,
            "{}",
            "[]",
            r#"[{"a":1},{"a":2}]"#,
            "  7 ",
        ] {
            assert_eq!(reject_duplicate_json_keys(text), Ok(()), "{text}");
        }
    }

    #[test]
    fn malformed_json_is_left_to_the_parser() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        for text in ["", "{", r#"{"a":1,"a"}"#, r#"{"a":1,}"#, r#"{"a":"\ud800"}"#, r#"{"a":"\x"}"#, "{\"a\":\"x\ny\"}", deep.as_str()] {
            assert_eq!(reject_duplicate_json_keys(text), Ok(()), "{text:.40}");
            assert!(serde_json::from_str::<Value>(text).is_err(), "{text:.40}");
        }
    }

    #[test]
    fn a_standalone_preset_with_duplicate_keys_is_rejected() {
        for text in [
            r#"{"host":"realm.example.invalid","host":"other.example.invalid"}"#,
            r#"{"host":"realm.example.invalid","port":6112,"port":7000}"#,
            r#"{"host":"realm.example.invalid","h\u006fst":"other.example.invalid"}"#,
        ] {
            let err = parse_preset(text, true).expect_err(text);
            assert!(err.contains("duplicate JSON key"), "{text}: {err}");
        }
    }

    #[test]
    fn a_sidecar_with_duplicate_keys_is_refused_at_the_top_level_and_inside_realm() {
        for text in [
            r#"{"schemaVersion":1,"realm":{"host":"a.example.invalid"},"realm":{"host":"b.example.invalid"}}"#,
            r#"{"realm":{"host":"a.example.invalid"},"realm":null}"#,
            r#"{"login":{"logo":"a","logo":"b"},"realm":{"host":"a.example.invalid"},"realm":null}"#,
            r#"{"realm":{"host":"a.example.invalid","host":"b.example.invalid"}}"#,
            r#"{"login":{"x":1,"x":2},"realm":{"host":"a.example.invalid"}}"#,
        ] {
            match sidecar_state("example-mod", text, |_| {}) {
                Some(PresetState::Refused(e)) => assert!(e.contains("example-mod") && e.contains("duplicate JSON key"), "{text}: {e}"),
                other => panic!("{text}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn a_login_only_sidecar_with_duplicate_keys_never_declares_a_realm_or_triggers_d4() {
        let login_only = r#"{"login":{"logo":"a","logo":"b"}}"#;
        assert_eq!(sidecar_state("brand-only", login_only, |_| {}), None);
        assert_eq!(sidecar_state("brand-null-realm", r#"{"login":{"realm":"a","realm":"b"},"realm":null}"#, |_| {}), None);

        let dir = TempDir::new("login_only_dup_with_valid_realm");
        let brand_dir = dir.path().join("brand-only");
        let realm_dir = dir.path().join("realm-mod");
        fs::create_dir_all(&brand_dir).unwrap();
        fs::create_dir_all(&realm_dir).unwrap();
        fs::write(brand_dir.join(SIDECAR_FILE), login_only).unwrap();
        fs::write(realm_dir.join(SIDECAR_FILE), r#"{"schemaVersion":1,"realm":{"host":"realm.example.invalid"}}"#).unwrap();
        let mods = vec![
            EnabledModDir { id: "brand-only".into(), load_order: 10, dir: brand_dir },
            EnabledModDir { id: "realm-mod".into(), load_order: 20, dir: realm_dir },
        ];
        match resolve(None, None, &mods, true).unwrap() {
            Some(PresetState::Valid(p)) => assert_eq!(p.host, "realm.example.invalid"),
            other => panic!("expected Valid preset without D4 refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_cli_preset_path_never_reads_the_environment_value() {
        let touched = std::cell::Cell::new(false);
        let read = || {
            touched.set(true);
            Some(invalid_unicode())
        };
        assert_eq!(env_preset_value(Some(Path::new("/p/realm.json")), read), Ok(None));
        assert!(!touched.get());
        assert!(env_preset_value(None, read).unwrap_err().contains(PRESET_ENV));
        assert!(touched.get());
        assert_eq!(env_preset_value(None, || None), Ok(None));
        assert_eq!(env_preset_value(None, || Some("/p/env.json".into())), Ok(Some("/p/env.json".to_owned())));
    }

    #[cfg(unix)]
    fn invalid_unicode() -> OsString {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![0x66, 0xff, 0x6f])
    }

    #[cfg(windows)]
    fn invalid_unicode() -> OsString {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[0x66, 0xD800, 0x6f])
    }

    #[test]
    fn the_winning_source_file_is_the_cli_or_env_preset_and_never_a_sidecar() {
        let dir = TempDir::new("source");
        let cli = dir.write("cli.json", r#"{"host":"cli.example.invalid"}"#);
        let env = dir.write("env.json", r#"{"host":"env.example.invalid"}"#);
        let canonical = |p: &Path| fs::canonicalize(p).unwrap();
        assert_eq!(winning_source_file(Some(&cli), Some(env.to_str().unwrap())), Some(canonical(&cli)));
        assert_eq!(winning_source_file(None, Some(env.to_str().unwrap())), Some(canonical(&env)));
        assert_eq!(winning_source_file(None, None), None);
        assert!(winning_source_file(Some(&cli), None).unwrap().is_absolute());
        assert_eq!(active_source_file(), None);
    }
}
