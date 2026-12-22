use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use d2_bnet::mcp_client::is_valid_region_id;
use d2_transport::udp::parse_host_port;
use d2r_ui::frontend::RegionOption;
use serde_json::{json, Value};

pub const SAVE_FILE: &str = "realm-region.json";
const FORMAT_VERSION: u64 = 1;
const DEFAULT_BNCS_PORT: u16 = 6112;
const MAX_FILE_BYTES: u64 = 1 << 20;
const TEMP_TRIES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionStore {
    dir: PathBuf,
    server: String,
}

impl RegionStore {
    pub fn new(dir: PathBuf, server: impl Into<String>) -> Self {
        Self { dir, server: server.into() }
    }

    pub fn load(&self) -> Option<String> {
        load(&self.dir, &self.server)
    }

    pub fn save(&self, region_id: Option<&str>) -> Result<PathBuf, String> {
        save(&self.dir, &self.server, region_id)
    }
}

pub fn normalize_server_key(server: &str) -> String {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok((host, port)) = parse_host_port(trimmed, DEFAULT_BNCS_PORT) {
        let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
        if host_lower.is_empty() {
            return String::new();
        }
        if port == DEFAULT_BNCS_PORT {
            host_lower
        } else if host_lower.contains(':') {
            format!("[{host_lower}]:{port}")
        } else {
            format!("{host_lower}:{port}")
        }
    } else {
        trimmed.trim_end_matches('.').to_ascii_lowercase()
    }
}

pub fn resolve_region_index(regions: &[RegionOption], saved_id: Option<&str>) -> usize {
    let auto_idx = regions.iter().position(|r| r.id.is_none()).unwrap_or(0);
    let Some(id) = saved_id else {
        return auto_idx;
    };
    regions.iter().position(|r| r.id.as_deref() == Some(id)).unwrap_or(auto_idx)
}

pub fn sanitize_region_id(region_id: Option<&str>) -> Option<String> {
    region_id.filter(|id| is_valid_region_id(id)).map(str::to_owned)
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join(SAVE_FILE)
}

fn read_document(file: &Path) -> Option<Value> {
    let meta = fs::metadata(file).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let text = fs::read_to_string(file).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value.is_object().then_some(value)
}

pub fn load(dir: &Path, server: &str) -> Option<String> {
    let key = normalize_server_key(server);
    if key.is_empty() {
        return None;
    }
    let doc = read_document(&path(dir))?;
    let entry = doc.get("servers")?.as_object()?.get(&key)?;
    let raw = entry.get("region_id")?.as_str()?;
    sanitize_region_id(Some(raw))
}

fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let pid = std::process::id();
    let mut created = None;
    for _ in 0..TEMP_TRIES {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{SAVE_FILE}.tmp.{pid}.{seq}"));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => {
                created = Some((tmp, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", tmp.display())),
        }
    }
    let Some((tmp, mut file)) = created else {
        return Err(format!("{}: no free temporary file name", target.display()));
    };
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            drop(file);
            fs::rename(&tmp, target)
        });
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {e}", target.display()));
    }
    Ok(())
}

pub fn save(dir: &Path, server: &str, region_id: Option<&str>) -> Result<PathBuf, String> {
    let key = normalize_server_key(server);
    if key.is_empty() {
        return Err("empty realm server host".into());
    }
    let valid = sanitize_region_id(region_id);
    let target = path(dir);
    let mut doc = read_document(&target).unwrap_or_else(|| json!({}));
    if !doc.get("servers").is_some_and(Value::is_object) {
        doc["servers"] = json!({});
    }
    doc["version"] = json!(FORMAT_VERSION);
    doc["servers"][&key] = json!({ "region_id": valid });
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    write_atomic(dir, &target, text.as_bytes())?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "d2r-client-region-store-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn normalize_server_key_handles_case_default_port_custom_port_and_ipv6() {
        assert_eq!(normalize_server_key("Play.Example.COM"), "play.example.com");
        assert_eq!(normalize_server_key("play.example.com:6112"), "play.example.com");
        assert_eq!(normalize_server_key("  PLAY.EXAMPLE.COM.:6112  "), "play.example.com");
        assert_eq!(normalize_server_key("play.example.com:6113"), "play.example.com:6113");
        assert_eq!(normalize_server_key("127.0.0.1"), "127.0.0.1");
        assert_eq!(normalize_server_key("127.0.0.1:6112"), "127.0.0.1");
        assert_eq!(normalize_server_key("127.0.0.1:6114"), "127.0.0.1:6114");
        assert_eq!(normalize_server_key("::1"), "::1");
        assert_eq!(normalize_server_key("[::1]:6112"), "::1");
        assert_eq!(normalize_server_key("[::1]:6115"), "[::1]:6115");
        assert_eq!(normalize_server_key("   "), "");
    }

    #[test]
    fn save_load_round_trip_missing_corrupt_official_community_auto_and_multi_host() {
        let dir = temp_dir("roundtrip");

        assert_eq!(load(&dir, "realm-a.test"), None);

        // Official region round-trip with atomic write leaving no temp files behind.
        let file = save(&dir, "Realm-A.Test:6112", Some("us-east")).expect("save official");
        assert_eq!(file, dir.join(SAVE_FILE));
        assert_eq!(load(&dir, "realm-a.test"), Some("us-east".into()));
        let entries: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![SAVE_FILE.to_string()]);

        // Distinct realm host and distinct port are stored independently without collision.
        save(&dir, "realm-b.test", Some("comm-42")).expect("save community");
        save(&dir, "realm-a.test:6113", Some("eu-west")).expect("save custom port");
        assert_eq!(load(&dir, "realm-a.test"), Some("us-east".into()));
        assert_eq!(load(&dir, "realm-b.test"), Some("comm-42".into()));
        assert_eq!(load(&dir, "realm-a.test:6113"), Some("eu-west".into()));

        // Explicit reset to Auto (None) persists null for realm-a while preserving other realms.
        save(&dir, "realm-a.test", None).expect("save auto");
        assert_eq!(load(&dir, "realm-a.test"), None);
        assert_eq!(load(&dir, "realm-b.test"), Some("comm-42".into()));
        assert_eq!(load(&dir, "realm-a.test:6113"), Some("eu-west".into()));

        // Invalid region IDs in persisted JSON are ignored safely on load.
        fs::write(
            &file,
            r#"{"version":1,"servers":{"realm-a.test":{"region_id":"BAD REGION!"},"realm-b.test":{"region_id":""}}}"#,
        )
        .expect("write invalid ids");
        assert_eq!(load(&dir, "realm-a.test"), None);
        assert_eq!(load(&dir, "realm-b.test"), None);

        // Corrupt JSON returns None on load and recovers cleanly on the next save.
        fs::write(&file, "{not valid json").expect("write corrupt");
        assert_eq!(load(&dir, "realm-a.test"), None);
        save(&dir, "realm-a.test", Some("ap-south")).expect("recover from corrupt");
        assert_eq!(load(&dir, "realm-a.test"), Some("ap-south".into()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_region_index_matches_id_or_falls_back_to_auto() {
        let us = RegionOption { id: Some("us-east".into()), label: "US East".into(), ..Default::default() };
        let comm = RegionOption { id: Some("comm-7".into()), label: "EU".into(), player_hosted: true, ..Default::default() };
        let list = vec![RegionOption::auto(), us.clone(), comm.clone()];

        assert_eq!(resolve_region_index(&[], Some("us-east")), 0);
        assert_eq!(resolve_region_index(&list, None), 0);
        assert_eq!(resolve_region_index(&list, Some("us-east")), 1);
        assert_eq!(resolve_region_index(&list, Some("comm-7")), 2);
        assert_eq!(resolve_region_index(&list, Some("offline-node")), 0);

        let reordered = vec![RegionOption::auto(), comm, us];
        assert_eq!(resolve_region_index(&reordered, Some("comm-7")), 1);
        assert_eq!(resolve_region_index(&reordered, Some("us-east")), 2);
    }
}
