//! Client persistence and UI adapter for the modular mod manager panel.
//!
//! Persists per-mod enable/disable overrides atomically to `<mods_dir>/mods-state.json`,
//! respects `--no-mods`, translates live [`d2_mod::ModManager`] state and [`d2_mod::PatchLog`]
//! provenance into [`d2r_ui::mods_panel::ModsPanelData`], and wires live toggle/reload actions
//! through [`crate::mods`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use d2_mod::{ModManager, ModManifest, ModSource, PatchConflictKind};
use d2r_ui::mods_panel::{
    ModEntryStatus, ModEntryView, ModKindFlags, ModsKey, ModsPanel, ModsPanelAction, ModsPanelData,
    PatchOverlapEntry, PatchOverlapKind,
};
use d2r_ui::ui::Ui;
use serde_json::{Map, Value};

use crate::mods::{self, ModsStartupConfig};

/// Filename inside `<mods_dir>` storing per-mod enable/disable overrides.
pub const STATE_FILE_NAME: &str = "mods-state.json";
const STATE_SCHEMA_VERSION: u64 = 1;

static RUNTIME_UI_CONFIG: Mutex<Option<ModsStartupConfig>> = Mutex::new(None);
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Persisted per-mod enable/disable and load-order overrides stored in `<mods_dir>/mods-state.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersistedModsState {
    pub enabled: BTreeMap<String, bool>,
    pub load_order: BTreeMap<String, i32>,
}

impl PersistedModsState {
    /// Parses a `mods-state.json` document into [`PersistedModsState`].
    pub fn from_json_str(input: &str) -> Result<Self, String> {
        let root: Value =
            serde_json::from_str(input).map_err(|e| format!("invalid {STATE_FILE_NAME}: {e}"))?;
        let obj = root
            .as_object()
            .ok_or_else(|| format!("invalid {STATE_FILE_NAME}: root must be a JSON object"))?;
        if let Some(ver) = obj.get("version").and_then(Value::as_u64) {
            if ver != STATE_SCHEMA_VERSION {
                return Err(format!(
                    "unsupported {STATE_FILE_NAME} version {ver} (expected {STATE_SCHEMA_VERSION})"
                ));
            }
        }
        let mut enabled = BTreeMap::new();
        if let Some(map_val) = obj.get("enabled") {
            let map = map_val.as_object().ok_or_else(|| {
                format!("invalid {STATE_FILE_NAME}: 'enabled' must be an object")
            })?;
            for (k, v) in map {
                let flag = v.as_bool().ok_or_else(|| {
                    format!("invalid {STATE_FILE_NAME}: enabled['{k}'] must be a boolean")
                })?;
                enabled.insert(k.clone(), flag);
            }
        }
        let mut load_order = BTreeMap::new();
        if let Some(order_val) = obj.get("load_order") {
            let map = order_val.as_object().ok_or_else(|| {
                format!("invalid {STATE_FILE_NAME}: 'load_order' must be an object")
            })?;
            for (k, v) in map {
                let raw = v.as_i64().ok_or_else(|| {
                    format!("invalid {STATE_FILE_NAME}: load_order['{k}'] must be an integer")
                })?;
                let order = i32::try_from(raw).map_err(|_| {
                    format!("invalid {STATE_FILE_NAME}: load_order['{k}'] out of i32 range")
                })?;
                load_order.insert(k.clone(), order);
            }
        }
        Ok(Self {
            enabled,
            load_order,
        })
    }

    /// Serializes [`PersistedModsState`] as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, String> {
        let mut enabled_map = Map::new();
        for (k, v) in &self.enabled {
            enabled_map.insert(k.clone(), Value::Bool(*v));
        }
        let mut root = Map::new();
        root.insert(
            "version".to_owned(),
            Value::Number(STATE_SCHEMA_VERSION.into()),
        );
        root.insert("enabled".to_owned(), Value::Object(enabled_map));
        if !self.load_order.is_empty() {
            let mut order_map = Map::new();
            for (k, &v) in &self.load_order {
                order_map.insert(k.clone(), Value::Number(v.into()));
            }
            root.insert("load_order".to_owned(), Value::Object(order_map));
        }
        serde_json::to_string_pretty(&Value::Object(root))
            .map_err(|e| format!("failed to serialize {STATE_FILE_NAME}: {e}"))
    }
}

/// Loads `<mods_dir>/mods-state.json`, returning default empty overrides if absent.
pub fn load_state(mods_dir: &Path) -> Result<PersistedModsState, String> {
    let path = mods_dir.join(STATE_FILE_NAME);
    match fs::read_to_string(&path) {
        Ok(raw) => PersistedModsState::from_json_str(&raw),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(PersistedModsState::default()),
        Err(err) => Err(format!("failed to read {}: {err}", path.display())),
    }
}

/// Atomically writes `<mods_dir>/mods-state.json` via a synced staging file in the same directory.
pub fn save_state_atomic(mods_dir: &Path, state: &PersistedModsState) -> Result<(), String> {
    fs::create_dir_all(mods_dir)
        .map_err(|e| format!("failed to create mods dir {}: {e}", mods_dir.display()))?;
    let json = state.to_json_pretty()?;
    let dest = mods_dir.join(STATE_FILE_NAME);
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = mods_dir.join(format!(
        "{STATE_FILE_NAME}.tmp.{}.{seq}",
        std::process::id()
    ));

    let write_res = (|| -> io::Result<()> {
        let mut file = File::create_new(&tmp)?;
        file.write_all(json.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        atomic_replace(&tmp, &dest)
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to save {}: {err}", dest.display()));
    }
    Ok(())
}

#[cfg(windows)]
fn atomic_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let src: Vec<u16> = from.as_os_str().encode_wide().chain([0]).collect();
    let dst: Vec<u16> = to.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `src` and `dst` are valid NUL-terminated UTF-16 buffers for the call duration.
    let ok = unsafe {
        MoveFileExW(
            src.as_ptr(),
            dst.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn atomic_replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Records the client startup mod configuration and applies persisted `mods-state.json` overrides.
///
/// Respects `--no-mods`: when disabled, does not read or write `mods-state.json` and leaves the
/// mod runtime untouched.
pub fn configure_runtime(config: &ModsStartupConfig) {
    {
        let mut slot = RUNTIME_UI_CONFIG
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(config.clone());
    }
    if config.disabled {
        return;
    }
    let Some(dir) = config.effective_dir() else {
        return;
    };
    let persisted = match load_state(&dir) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("d2r-client: mods state warning: {err}");
            return;
        }
    };
    if persisted.enabled.is_empty() {
        return;
    }
    let _ = mods::with_manager(|manager| {
        let _ = apply_persisted_overrides(manager, &persisted);
    });
}

/// Returns the active [`ModsStartupConfig`] recorded at startup (or default resolved config).
pub fn current_config() -> ModsStartupConfig {
    let slot = RUNTIME_UI_CONFIG
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    slot.clone().unwrap_or_default()
}

/// Applies persisted enable/disable overrides to `manager`, disabling wanted-off mods first and
/// then enabling wanted-on mods. Returns any non-fatal errors encountered.
pub fn apply_persisted_overrides(
    manager: &mut ModManager,
    persisted: &PersistedModsState,
) -> Vec<String> {
    let mut errors = Vec::new();
    // Disable in reverse active order first so dependent mods deactivate cleanly.
    let active_rev: Vec<String> = manager
        .enabled_mods()
        .iter()
        .rev()
        .map(|id| id.as_str().to_owned())
        .collect();
    for id in active_rev {
        if persisted.enabled.get(&id) == Some(&false) {
            if let Err(err) = manager.disable_mod(&id) {
                errors.push(format!("{id}: {err}"));
            }
        }
    }
    // Enable any discovered mod whose persisted override is true.
    let discovered: Vec<String> = manager
        .statuses()
        .into_iter()
        .map(|s| s.id.as_str().to_owned())
        .collect();
    for id in discovered {
        if persisted.enabled.get(&id) == Some(&true) && !manager.is_enabled(&id) {
            if let Err(err) = manager.enable_mod(&id) {
                errors.push(format!("{id}: {err}"));
            }
        }
    }
    errors
}

/// Builds a live [`ModsPanelData`] snapshot from the active client [`ModManager`], `<mods_dir>`,
/// and captured load/Wasm diagnostics.
pub fn build_panel_data() -> ModsPanelData {
    let config = current_config();
    let diagnostics = mods::diagnostics_snapshot();
    let persisted = if config.disabled {
        PersistedModsState::default()
    } else {
        config
            .effective_dir()
            .and_then(|dir| load_state(&dir).ok())
            .unwrap_or_default()
    };
    let mut snapshot = None;
    let _ = mods::with_manager(|manager| {
        snapshot = Some(build_panel_data_with_diagnostics(
            &config,
            Some(manager),
            &persisted,
            &diagnostics,
        ));
    });
    snapshot.unwrap_or_else(|| {
        build_panel_data_with_diagnostics(&config, None, &persisted, &diagnostics)
    })
}

/// Pure snapshot builder combining optional runtime [`ModManager`] state, disk manifest inspection,
/// and persisted overrides.
pub fn build_panel_data_for(
    config: &ModsStartupConfig,
    manager: Option<&ModManager>,
    persisted: &PersistedModsState,
) -> ModsPanelData {
    build_panel_data_with_diagnostics(
        config,
        manager,
        persisted,
        &mods::ModDiagnosticsSnapshot::default(),
    )
}

/// Pure snapshot builder combining optional runtime [`ModManager`] state, disk manifest inspection,
/// persisted overrides, and captured load/Wasm runtime diagnostics.
pub fn build_panel_data_with_diagnostics(
    config: &ModsStartupConfig,
    manager: Option<&ModManager>,
    persisted: &PersistedModsState,
    diagnostics: &mods::ModDiagnosticsSnapshot,
) -> ModsPanelData {
    let effective_dir = config.effective_dir();
    let mods_dir_label = effective_dir
        .as_ref()
        .map(|d| d.to_string_lossy().into_owned());

    if config.disabled {
        return ModsPanelData {
            mods_dir: mods_dir_label,
            mods_disabled_by_flag: true,
            entries: Vec::new(),
            patch_overlaps: Vec::new(),
            startup_diagnostics: Vec::new(),
        };
    }

    // Collect runtime active ranks and statuses.
    let mut active_rank: HashMap<String, usize> = HashMap::new();
    let mut active_ids: BTreeSet<String> = BTreeSet::new();
    let mut runtime_statuses: HashMap<String, d2_mod::ModStatus> = HashMap::new();
    let mut patch_overlaps = Vec::new();

    if let Some(mgr) = manager {
        for (idx, id) in mgr.enabled_mods().iter().enumerate() {
            let s = id.as_str().to_owned();
            active_rank.insert(s.clone(), idx + 1);
            active_ids.insert(s);
        }
        for st in mgr.statuses() {
            runtime_statuses.insert(st.id.as_str().to_owned(), st);
        }
        patch_overlaps = mgr
            .patch_log()
            .conflicts()
            .into_iter()
            .map(|c| PatchOverlapEntry {
                target: c.target,
                previous_mod: c.previous_mod.as_str().to_owned(),
                current_mod: c.current_mod.as_str().to_owned(),
                kind: match c.kind {
                    PatchConflictKind::Composed => PatchOverlapKind::Composed,
                    PatchConflictKind::Override => PatchOverlapKind::Override,
                },
                previous_value: c.previous_value,
                new_value: c.new_value,
            })
            .collect();
    }

    // Scan disk manifests so inactive, errored, or newly dropped mods also appear cleanly.
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut entries: Vec<ModEntryView> = Vec::new();

    if let Some(dir) = effective_dir.as_deref().filter(|d| d.is_dir()) {
        for disk in scan_disk_manifests(dir) {
            match disk {
                DiskManifestEntry::Parsed {
                    dir: mod_dir,
                    manifest,
                    author,
                    client_plugin,
                } => {
                    let id = manifest.id.clone();
                    // The running client knows more than a copy that was written for the game server.
                    let dependencies = manager.and_then(|m| m.metadata_for(&id))
                        .map_or_else(|| manifest.dependencies.clone(), |m| m.dependencies.iter().map(|d| d.as_str().to_owned()).collect());
                    seen_ids.insert(id.clone());
                    let is_active = active_ids.contains(&id);
                    let wanted = persisted
                        .enabled
                        .get(&id)
                        .copied()
                        .unwrap_or(manifest.enabled);
                    let mut status = classify_status(
                        is_active,
                        wanted,
                        &dependencies,
                        &manifest.conflicts,
                        &active_ids,
                    );
                    if !is_active
                        && matches!(status, ModEntryStatus::Disabled)
                        && let Some(load_err) = diagnostics.load_errors.get(&id)
                    {
                        status = ModEntryStatus::Error(load_err.clone());
                    }
                    let effective_load_order = persisted
                        .load_order
                        .get(&id)
                        .copied()
                        .unwrap_or(manifest.load_order);
                    let runtime_errors = diagnostics
                        .runtime_errors
                        .get(&id)
                        .cloned()
                        .unwrap_or_default();
                    let kinds = ModKindFlags {
                        data: manifest.has_data_layer(),
                        wasm: manifest.wasm_module.is_some(),
                        rust: manifest.builtin_plugin.is_some() || client_plugin.is_some(),
                    };
                    let mut layer_summary = summarize_manifest_layers(&manifest);
                    if manifest.builtin_plugin.is_none()
                        && let Some(cp) = &client_plugin
                    {
                        if !layer_summary.is_empty() {
                            layer_summary.push_str(", ");
                        }
                        layer_summary.push_str(&format!("client:{cp}"));
                    }
                    let source_label = mod_dir
                        .file_name()
                        .map(|n| format!("mods/{}/mod.toml", n.to_string_lossy()))
                        .unwrap_or_else(|| mod_dir.to_string_lossy().into_owned());
                    entries.push(ModEntryView {
                        id: id.clone(),
                        name: manifest.name,
                        version: manifest.version,
                        load_order: effective_load_order,
                        resolved_rank: active_rank.get(&id).copied(),
                        enabled: is_active,
                        kinds,
                        status,
                        description: manifest.description,
                        author,
                        source_label,
                        dependencies,
                        conflicts: manifest.conflicts,
                        layer_summary,
                        runtime_errors,
                    });
                }
                DiskManifestEntry::Invalid { dir: mod_dir, error } => {
                    let folder_name = mod_dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "unknown-mod".to_owned());
                    seen_ids.insert(folder_name.clone());
                    entries.push(ModEntryView {
                        id: folder_name.clone(),
                        name: folder_name.clone(),
                        version: "?".to_owned(),
                        load_order: i32::MAX / 2,
                        resolved_rank: None,
                        enabled: false,
                        kinds: ModKindFlags::default(),
                        status: ModEntryStatus::Error(error),
                        description: "Manifest failed to parse; inspect mod.toml.".to_owned(),
                        author: None,
                        source_label: format!("mods/{folder_name}/mod.toml"),
                        dependencies: Vec::new(),
                        conflicts: Vec::new(),
                        layer_summary: String::new(),
                        runtime_errors: Vec::new(),
                    });
                }
            }
        }
    }

    // Include native Rust or programmatic mods registered directly on ModManager (not on disk).
    for (id, st) in runtime_statuses {
        if seen_ids.contains(&id) {
            continue;
        }
        let is_active = active_ids.contains(&id);
        let bundled = mods::ragdoll_physics::bundled_display_meta(&id)
            .or_else(|| mods::clanker::bundled_display_meta(&id))
            .or_else(|| mods::theorycrafter::bundled_display_meta(&id))
            .or_else(|| mods::devtools::bundled_display_meta(&id));
        let dependencies = manager.and_then(|m| m.metadata_for(&id)).map(|m| m.dependencies.iter().map(|d| d.as_str().to_owned()).collect()).unwrap_or_default();
        let (kinds, source_label, layer_summary, description, author) = if let Some(meta) = bundled {
            (
                ModKindFlags {
                    data: false,
                    wasm: false,
                    rust: true,
                },
                meta.source_label,
                meta.layer_summary,
                meta.description,
                Some(meta.author),
            )
        } else {
            match &st.source {
                ModSource::NativePlugin => (
                    ModKindFlags {
                        data: false,
                        wasm: false,
                        rust: true,
                    },
                    "Built-in Rust Plugin".to_owned(),
                    "native ModPlugin".to_owned(),
                    String::new(),
                    None,
                ),
                ModSource::Manifest => (
                    ModKindFlags {
                        data: true,
                        wasm: false,
                        rust: false,
                    },
                    "In-Memory Manifest".to_owned(),
                    "declarative manifest".to_owned(),
                    String::new(),
                    None,
                ),
                ModSource::Directory(p) => (
                    ModKindFlags {
                        data: true,
                        wasm: false,
                        rust: false,
                    },
                    p.to_string_lossy().into_owned(),
                    String::new(),
                    String::new(),
                    None,
                ),
            }
        };
        entries.push(ModEntryView {
            id: id.clone(),
            name: st.name,
            version: st.version,
            load_order: persisted.load_order.get(&id).copied().unwrap_or(st.load_order),
            resolved_rank: active_rank.get(&id).copied(),
            enabled: is_active,
            kinds,
            status: if is_active {
                ModEntryStatus::Active
            } else if let Some(load_err) = diagnostics.load_errors.get(&id) {
                ModEntryStatus::Error(load_err.clone())
            } else {
                ModEntryStatus::Disabled
            },
            description,
            author,
            source_label,
            dependencies,
            conflicts: Vec::new(),
            layer_summary,
            runtime_errors: diagnostics
                .runtime_errors
                .get(&id)
                .cloned()
                .unwrap_or_default(),
        });
    }

    // Sort: active mods first in exact resolved activation order, then inactive by (load_order, id).
    entries.sort_by(|a, b| match (a.resolved_rank, b.resolved_rank) {
        (Some(ra), Some(rb)) => ra.cmp(&rb),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.load_order.cmp(&b.load_order).then_with(|| a.id.cmp(&b.id)),
    });

    ModsPanelData {
        mods_dir: mods_dir_label,
        mods_disabled_by_flag: false,
        entries,
        patch_overlaps,
        startup_diagnostics: diagnostics.startup_warnings.clone(),
    }
}

/// Live toggles a single mod in the client runtime and atomically persists `<mods_dir>/mods-state.json`.
pub fn toggle_mod(id: &str, enable: bool) -> Result<String, String> {
    let config = current_config();
    if config.disabled {
        return Err("Mods are disabled via --no-mods.".to_owned());
    }
    let Some(dir) = config.effective_dir() else {
        return Err("No mods directory configured.".to_owned());
    };

    let mut persisted = load_state(&dir)?;
    let outcome = mods::with_manager(|manager| toggle_with_dependencies(manager, id, enable));
    mods::sync_declared();

    match outcome {
        Some(Ok((changed, msg))) => {
            for id in changed {
                mods::clear_mod_errors(&id);
                persisted.enabled.insert(id, enable);
            }
            save_state_atomic(&dir, &persisted)?;
            Ok(msg)
        }
        Some(Err(err)) => {
            // If the mod was just added on disk and not yet registered in the current ModManager,
            // persist the desired toggle and perform a clean reload.
            if err.contains("unknown mod") {
                persisted.enabled.insert(id.to_owned(), enable);
                save_state_atomic(&dir, &persisted)?;
                return reload_mods();
            }
            if enable {
                mods::record_mod_load_error(id, &err);
            }
            Err(err)
        }
        None => {
            // No ModManager existed yet (e.g. mods folder was empty at startup).
            persisted.enabled.insert(id.to_owned(), enable);
            save_state_atomic(&dir, &persisted)?;
            reload_mods()
        }
    }
}

/// Computes normalized, strictly increasing load-order overrides after moving `id` by `delta`.
pub fn compute_reordered_load_orders(
    entries: &[ModEntryView],
    id: &str,
    delta: i32,
) -> Result<BTreeMap<String, i32>, String> {
    if delta == 0 {
        return Err("No load-order change requested.".to_owned());
    }
    let Some(idx) = entries.iter().position(|e| e.id == id) else {
        return Err(format!("Cannot reorder unknown mod '{id}'."));
    };
    let target = if delta < 0 {
        if idx == 0 {
            return Err(format!("'{id}' is already first in load order."));
        }
        idx - 1
    } else {
        if idx + 1 >= entries.len() {
            return Err(format!("'{id}' is already last in load order."));
        }
        idx + 1
    };

    let mut ordered_ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    ordered_ids.swap(idx, target);

    let mut load_order = BTreeMap::new();
    for (pos, mod_id) in ordered_ids.into_iter().enumerate() {
        load_order.insert(mod_id.to_owned(), ((pos as i32) + 1) * 10);
    }
    Ok(load_order)
}

/// Persists a load-order move (`delta < 0` earlier, `delta > 0` later) to `mods-state.json`
/// and cleanly reloads active mods so hook priorities and PatchLog winner order update immediately.
pub fn reorder_mod(id: &str, delta: i32) -> Result<String, String> {
    let config = current_config();
    if config.disabled {
        return Err("Mods are disabled via --no-mods.".to_owned());
    }
    let Some(dir) = config.effective_dir() else {
        return Err("No mods directory configured.".to_owned());
    };

    let data = build_panel_data();
    let new_orders = compute_reordered_load_orders(&data.entries, id, delta)?;
    let mut persisted = load_state(&dir)?;
    for (mod_id, order) in new_orders {
        persisted.load_order.insert(mod_id, order);
    }
    save_state_atomic(&dir, &persisted)?;

    let direction = if delta < 0 { "earlier" } else { "later" };
    match reload_mods() {
        Ok(_) => Ok(format!(
            "Moved '{id}' {direction} in load order — live hooks reloaded; table patches apply on next world reload."
        )),
        Err(err) => Err(format!("Saved new load order for '{id}', but reload reported: {err}")),
    }
}

/// Toggles a mod on an arbitrary [`ModManager`] (used by both live runtime and isolated tests).
pub fn toggle_mod_in_manager(
    manager: &mut ModManager,
    id: &str,
    enable: bool,
) -> Result<String, String> {
    if enable {
        manager
            .enable_mod(id)
            .map_err(|e| format!("Cannot enable '{id}': {e}"))?;
        Ok(format!(
            "Enabled '{id}' — live hooks active; reload game/world for table patches."
        ))
    } else {
        let removed = manager
            .disable_mod(id)
            .map_err(|e| format!("Cannot disable '{id}': {e}"))?;
        Ok(format!(
            "Disabled '{id}' ({removed} live hook(s) deregistered)."
        ))
    }
}

/// Toggles a mod together with the mods it needs, or with the active mods that need it. Returns the
/// ids that changed and a message. When one cannot be enabled, none is.
pub fn toggle_with_dependencies(manager: &mut ModManager, id: &str, enable: bool) -> Result<(Vec<String>, String), String> {
    fn add_needed(manager: &ModManager, id: &str, order: &mut Vec<String>, seen: &mut BTreeSet<String>) {
        if !seen.insert(id.to_owned()) {
            return;
        }
        let Some(metadata) = manager.metadata_for(id) else { return };
        for dependency in &metadata.dependencies {
            if !manager.is_enabled(dependency.as_str()) {
                add_needed(manager, dependency.as_str(), order, seen);
            }
        }
        order.push(id.to_owned());
    }
    let mut ids = Vec::new();
    if enable {
        add_needed(manager, id, &mut ids, &mut BTreeSet::new());
    } else {
        // Dependencies come first in the activation order.
        let mut dependents = vec![id.to_owned()];
        for active in manager.enabled_mods() {
            let needs = manager.metadata_for(active.as_str()).is_some_and(|m| m.dependencies.iter().any(|d| dependents.iter().any(|i| i == d.as_str())));
            if needs && active.as_str() != id {
                dependents.push(active.as_str().to_owned());
            }
        }
        dependents.reverse();
        ids = dependents;
    }
    if !ids.iter().any(|i| i == id) {
        ids.push(id.to_owned());
    }
    let mut message = String::new();
    for (i, each) in ids.iter().enumerate() {
        match toggle_mod_in_manager(manager, each, enable) {
            Ok(text) if each == id => message = text,
            Ok(_) => {}
            Err(err) => {
                for done in ids[..i].iter().rev() {
                    let _ = toggle_mod_in_manager(manager, done, !enable);
                }
                return Err(err);
            }
        }
    }
    let others: Vec<_> = ids.iter().filter(|i| *i != id).map(String::as_str).collect();
    if !others.is_empty() {
        let why = if enable { "it needs them" } else { "they need it" };
        message = format!("{message} Also {}: {} ({why}).", if enable { "enabled" } else { "disabled" }, others.join(", "));
    }
    Ok((ids, message))
}

/// Cleanly tears down active mods, re-scans `<mods_dir>`, re-applies persisted `mods-state.json`
/// enable/disable and load-order overrides, and re-initializes hooks.
pub fn reload_mods() -> Result<String, String> {
    let config = current_config();
    if config.disabled {
        return Err("Mods are disabled via --no-mods.".to_owned());
    }
    if config.effective_dir().is_none() {
        return Err("No mods directory configured.".to_owned());
    }

    mods::shutdown("mods panel reload");

    match mods::initialize(&config) {
        Ok(_) => {
            let data = build_panel_data();
            let active = data.enabled_count();
            let total = data.entries.len();
            let diag = mods::diagnostics_snapshot();
            if diag.load_errors.is_empty() && diag.startup_warnings.is_empty() {
                Ok(format!(
                    "Reloaded mods: {active} enabled / {total} discovered."
                ))
            } else {
                let mut problems: Vec<String> = diag
                    .load_errors
                    .iter()
                    .map(|(id, err)| format!("{id}: {err}"))
                    .collect();
                problems.extend(diag.startup_warnings);
                Err(format!(
                    "Reloaded ({active}/{total} enabled) with errors: {}",
                    problems.join("; ")
                ))
            }
        }
        Err(err) => Err(format!("Reload failed: {err}")),
    }
}

/// Host-side controller owned by the Pause menu overlay to drive [`ModsPanel`].
pub struct ModsWindowController {
    panel: ModsPanel,
    data: ModsPanelData,
    last_viewport: [u32; 2],
}

impl Default for ModsWindowController {
    fn default() -> Self {
        Self {
            panel: ModsPanel::default(),
            data: ModsPanelData::default(),
            last_viewport: [1920, 1080],
        }
    }
}

impl ModsWindowController {
    pub fn is_open(&self) -> bool {
        self.panel.is_open()
    }

    /// Opens the Mods panel and refreshes its snapshot from live runtime state.
    pub fn open(&mut self) {
        self.refresh();
        self.panel.clear_status();
        self.panel.open();
    }

    pub fn close(&mut self) {
        self.panel.close();
    }

    pub fn force_close(&mut self) {
        self.panel.close();
    }

    pub fn refresh(&mut self) {
        self.data = build_panel_data();
        self.panel.reconcile_selection(&self.data);
    }

    pub fn handle_key(&mut self, key: ModsKey) {
        if let Some(action) = self.panel.handle_key(key, &self.data, self.last_viewport) {
            self.apply_action(action);
        }
    }

    pub fn draw(&mut self, ui: &mut Ui<'_>) {
        self.last_viewport = [ui.w.max(1.0) as u32, ui.h.max(1.0) as u32];
        if let Some(action) = self.panel.draw(ui, &self.data) {
            self.apply_action(action);
        }
    }

    fn apply_action(&mut self, action: ModsPanelAction) {
        match action {
            ModsPanelAction::ToggleMod { id, enable } => match toggle_mod(&id, enable) {
                Ok(msg) => {
                    self.refresh();
                    self.panel.set_status_info(msg);
                }
                Err(err) => {
                    self.refresh();
                    self.panel.set_status_error(err);
                }
            },
            ModsPanelAction::MoveMod { id, delta } => match reorder_mod(&id, delta) {
                Ok(msg) => {
                    self.refresh();
                    self.panel.select_id(&self.data, &id);
                    self.panel.set_status_info(msg);
                }
                Err(err) => {
                    self.refresh();
                    self.panel.select_id(&self.data, &id);
                    self.panel.set_status_error(err);
                }
            },
            ModsPanelAction::Reload => match reload_mods() {
                Ok(msg) => {
                    self.refresh();
                    self.panel.set_status_info(msg);
                }
                Err(err) => {
                    self.refresh();
                    self.panel.set_status_error(err);
                }
            },
            ModsPanelAction::Close => {
                self.panel.close();
            }
        }
    }
}

enum DiskManifestEntry {
    Parsed {
        dir: PathBuf,
        manifest: ModManifest,
        author: Option<String>,
        client_plugin: Option<String>,
    },
    Invalid {
        dir: PathBuf,
        error: String,
    },
}

fn scan_disk_manifests(mods_root: &Path) -> Vec<DiskManifestEntry> {
    let Ok(read_dir) = fs::read_dir(mods_root) else {
        return Vec::new();
    };
    let mut subdirs: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();

    let mut out = Vec::new();
    for dir in subdirs {
        let manifest_path = dir.join("mod.toml");
        if !manifest_path.is_file() {
            continue;
        }
        match fs::read_to_string(&manifest_path) {
            Ok(raw) => {
                let author = extract_toml_author(&raw);
                let client_plugin = mods::ragdoll_physics::extract_toml_client_plugin(&raw);
                match ModManifest::parse_toml(&raw) {
                    Ok(manifest) => out.push(DiskManifestEntry::Parsed {
                        dir,
                        manifest,
                        author,
                        client_plugin,
                    }),
                    Err(err) => out.push(DiskManifestEntry::Invalid {
                        dir,
                        error: err.to_string(),
                    }),
                }
            }
            Err(err) => out.push(DiskManifestEntry::Invalid {
                dir,
                error: err.to_string(),
            }),
        }
    }
    out
}

/// Extracts an optional top-level `author = "..."` string from `mod.toml` before any `[table]` header.
fn extract_toml_author(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            break;
        }
        let Some((key, rest)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "author" {
            continue;
        }
        let val = rest.trim();
        if let Some(inner) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            let unescaped = inner.replace("\\\"", "\"").replace("\\\\", "\\");
            if !unescaped.trim().is_empty() {
                return Some(unescaped);
            }
        } else if let Some(inner) = val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            if !inner.trim().is_empty() {
                return Some(inner.to_owned());
            }
        }
    }
    None
}

fn classify_status(
    is_active: bool,
    wanted: bool,
    dependencies: &[String],
    conflicts: &[String],
    active_ids: &BTreeSet<String>,
) -> ModEntryStatus {
    if is_active {
        return ModEntryStatus::Active;
    }
    if wanted {
        for dep in dependencies {
            if !active_ids.contains(dep) {
                return ModEntryStatus::MissingDependency(dep.clone());
            }
        }
        for conf in conflicts {
            if active_ids.contains(conf) {
                return ModEntryStatus::Conflict(conf.clone());
            }
        }
    }
    ModEntryStatus::Disabled
}

fn summarize_manifest_layers(manifest: &ModManifest) -> String {
    let mut parts = Vec::new();
    let t = manifest.data_patches.tables.len();
    if t > 0 {
        parts.push(if t == 1 {
            "1 table patch".to_owned()
        } else {
            format!("{t} table patches")
        });
    }
    let j = manifest.data_patches.json.len();
    if j > 0 {
        parts.push(if j == 1 {
            "1 JSON patch".to_owned()
        } else {
            format!("{j} JSON patches")
        });
    }
    let r = manifest.raw_overrides.len();
    if r > 0 {
        parts.push(if r == 1 {
            "1 asset override".to_owned()
        } else {
            format!("{r} asset overrides")
        });
    }
    let l = manifest.localization_overrides.len();
    if l > 0 {
        parts.push(if l == 1 {
            "1 string override".to_owned()
        } else {
            format!("{l} string overrides")
        });
    }
    let s = manifest.shader_overrides.len();
    if s > 0 {
        parts.push(if s == 1 {
            "1 shader override".to_owned()
        } else {
            format!("{s} shader overrides")
        });
    }
    if let Some(wasm) = &manifest.wasm_module {
        parts.push(wasm.clone());
    }
    if let Some(builtin) = &manifest.builtin_plugin {
        parts.push(format!("builtin:{builtin}"));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_assets::mod_hooks::apply_asset_hooks_with;
    use std::sync::Arc;

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "d2r_mods_ui_{tag}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn persisted_state_round_trips_atomically_and_rejects_corrupt_json() {
        let dir = unique_temp_dir("persist");

        // Missing file loads cleanly as empty defaults.
        let initial = load_state(&dir).expect("missing state returns default");
        assert!(initial.enabled.is_empty());

        let mut state = PersistedModsState::default();
        state.enabled.insert("alpha-mod".to_owned(), true);
        state.enabled.insert("beta-mod".to_owned(), false);
        save_state_atomic(&dir, &state).expect("first atomic save");

        // Overwrite atomically and verify no leftover temp files remain.
        state.enabled.insert("gamma-mod".to_owned(), true);
        save_state_atomic(&dir, &state).expect("second atomic save");

        let loaded = load_state(&dir).expect("reload persisted state");
        assert_eq!(loaded, state);

        let files: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, vec![STATE_FILE_NAME.to_owned()]);

        // Corrupt JSON fails cleanly without panicking.
        assert!(PersistedModsState::from_json_str("{not json").is_err());
        assert!(PersistedModsState::from_json_str(r#"{"version": 99}"#).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_mods_flag_disables_panel_data_without_touching_disk() {
        let dir = unique_temp_dir("nomods");
        let cfg = ModsStartupConfig {
            dir: Some(dir.clone()),
            disabled: true,
        };
        let data = build_panel_data_for(&cfg, None, &PersistedModsState::default());
        assert!(data.mods_disabled_by_flag);
        assert!(data.entries.is_empty());
        assert!(!dir.join(STATE_FILE_NAME).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_snapshot_reports_patch_log_merges_overrides_and_statuses() {
        let dir = unique_temp_dir("snapshot");
        fs::create_dir_all(dir.join("mod-a")).unwrap();
        fs::create_dir_all(dir.join("mod-b")).unwrap();
        fs::create_dir_all(dir.join("mod-c-broken")).unwrap();
        fs::create_dir_all(dir.join("mod-d-missing-dep")).unwrap();

        fs::write(
            dir.join("mod-a/mod.toml"),
            r#"
id = "mod-a"
name = "Base Balance"
version = "1.0.0"
author = "Tester One"
description = "Sets baseline maxdam and adds mindam."
load_order = 10

[[data_patches.tables]]
table = "weapons"
key_column = "code"
row_key = "hax"
column = "maxdam"
op = "set"
value = "10"

[[data_patches.tables]]
table = "weapons"
key_column = "code"
row_key = "hax"
column = "mindam"
op = "add"
number = 2
"#,
        )
        .unwrap();

        fs::write(
            dir.join("mod-b/mod.toml"),
            r#"
id = "mod-b"
name = "Extra Tuning"
version = "1.1.0"
author = "Tester Two"
description = "Composes on maxdam and overrides mindam."
load_order = 20
dependencies = ["mod-a"]

[[data_patches.tables]]
table = "weapons"
key_column = "code"
row_key = "hax"
column = "maxdam"
op = "add"
number = 5

[[data_patches.tables]]
table = "weapons"
key_column = "code"
row_key = "hax"
column = "mindam"
op = "set"
value = "9"
"#,
        )
        .unwrap();

        fs::write(dir.join("mod-c-broken/mod.toml"), "id = [invalid toml").unwrap();

        fs::write(
            dir.join("mod-d-missing-dep/mod.toml"),
            r#"
id = "mod-d-missing-dep"
name = "Needs Core"
version = "0.1.0"
load_order = 30
dependencies = ["nonexistent-core"]
"#,
        )
        .unwrap();

        // Load mod-a and mod-b in an isolated manager and execute a TSV hook pass to populate PatchLog.
        let hooks = Arc::new(d2_mod::HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let m_a = ModManifest::load_from_file(&dir.join("mod-a/mod.toml")).unwrap();
        let m_b = ModManifest::load_from_file(&dir.join("mod-b/mod.toml")).unwrap();
        manager.register_manifest(m_a, Some(dir.join("mod-a"))).unwrap();
        manager.register_manifest(m_b, Some(dir.join("mod-b"))).unwrap();
        manager.enable_all().unwrap();

        let raw = b"name\tcode\tmindam\tmaxdam\r\nHand Axe\thax\t3\t6\r\n".to_vec();
        let (patched, modified) =
            apply_asset_hooks_with(manager.hooks(), "data/global/excel/weapons.txt", raw);
        assert!(modified);
        let text = String::from_utf8(patched).unwrap();
        assert!(text.contains("Hand Axe\thax\t9\t15"), "got: {text}");

        let cfg = ModsStartupConfig {
            dir: Some(dir.clone()),
            disabled: false,
        };
        let data = build_panel_data_for(&cfg, Some(&manager), &PersistedModsState::default());

        assert_eq!(data.enabled_count(), 2);
        assert_eq!(data.entries.len(), 4);
        assert_eq!(data.entries[0].id, "mod-a");
        assert_eq!(data.entries[0].resolved_rank, Some(1));
        assert_eq!(data.entries[0].author.as_deref(), Some("Tester One"));
        assert!(data.entries[0].kinds.data);
        assert_eq!(data.entries[1].id, "mod-b");
        assert_eq!(data.entries[1].resolved_rank, Some(2));

        let missing_dep = data
            .entries
            .iter()
            .find(|e| e.id == "mod-d-missing-dep")
            .unwrap();
        assert_eq!(
            missing_dep.status,
            ModEntryStatus::MissingDependency("nonexistent-core".to_owned())
        );

        let broken = data
            .entries
            .iter()
            .find(|e| e.id == "mod-c-broken")
            .unwrap();
        assert!(matches!(broken.status, ModEntryStatus::Error(_)));

        // PatchLog captured both one clean Composed merge (maxdam: 10 -> 15) and one Override (mindam: 5 -> 9).
        assert_eq!(data.patch_overlaps.len(), 2);
        assert!(data.patch_overlaps.iter().any(|p| {
            p.kind == PatchOverlapKind::Composed
                && p.previous_mod == "mod-a"
                && p.current_mod == "mod-b"
                && p.previous_value == "10"
                && p.new_value == "15"
        }));
        assert!(data.patch_overlaps.iter().any(|p| {
            p.kind == PatchOverlapKind::Override
                && p.previous_mod == "mod-a"
                && p.current_mod == "mod-b"
                && p.previous_value == "5"
                && p.new_value == "9"
        }));

        // Live toggle disable -> enable cleanly deregisters and re-registers hooks.
        let msg_off = toggle_mod_in_manager(&mut manager, "mod-b", false).unwrap();
        assert!(msg_off.contains("Disabled 'mod-b'"));
        assert!(!manager.is_enabled("mod-b"));
        let msg_off_a = toggle_mod_in_manager(&mut manager, "mod-a", false).unwrap();
        assert!(msg_off_a.contains("Disabled 'mod-a'"));
        assert!(!manager.hooks().has_any_hooks());

        let msg_on_a = toggle_mod_in_manager(&mut manager, "mod-a", true).unwrap();
        assert!(msg_on_a.contains("Enabled 'mod-a'"));
        assert!(manager.hooks().has_any_hooks());

        // Persisted overrides apply cleanly onto manager.
        let mut persisted = PersistedModsState::default();
        persisted.enabled.insert("mod-a".to_owned(), false);
        let errs = apply_persisted_overrides(&mut manager, &persisted);
        assert!(errs.is_empty());
        assert!(!manager.is_enabled("mod-a"));
        assert!(!manager.hooks().has_any_hooks());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_toml_author_handles_quotes_and_stops_at_section_headers() {
        let s = "id = \"x\"\nauthor = \"Jane \\\"Deckard\\\" Doe\"\n[data_patches]\nauthor = \"ignored\"\n";
        assert_eq!(extract_toml_author(s).as_deref(), Some("Jane \"Deckard\" Doe"));

        let s2 = "id = 'x'\n[data_patches]\nauthor = 'nested'\n";
        assert_eq!(extract_toml_author(s2), None);
    }

    #[test]
    fn persisted_state_load_order_round_trips_and_stays_backwards_compatible() {
        let legacy_json = r#"{"version": 1, "enabled": {"alpha": true}}"#;
        let parsed = PersistedModsState::from_json_str(legacy_json).expect("legacy v1 parses");
        assert_eq!(parsed.enabled.get("alpha"), Some(&true));
        assert!(parsed.load_order.is_empty());

        let mut state = PersistedModsState::default();
        state.enabled.insert("mod-a".to_owned(), true);
        state.load_order.insert("mod-b".to_owned(), 10);
        state.load_order.insert("mod-a".to_owned(), 20);
        let serialized = state.to_json_pretty().expect("serialize with load_order");
        let reparsed = PersistedModsState::from_json_str(&serialized).expect("reparse load_order");
        assert_eq!(reparsed, state);
    }

    #[test]
    fn reorder_and_wasm_diagnostics_surface_into_panel_data() {
        let dir = unique_temp_dir("reorder_diag");
        fs::create_dir_all(dir.join("mod-a")).unwrap();
        fs::create_dir_all(dir.join("mod-b")).unwrap();

        fs::write(
            dir.join("mod-a/mod.toml"),
            "id = \"mod-a\"\nname = \"Mod A\"\nload_order = 0\n",
        )
        .unwrap();
        fs::write(
            dir.join("mod-b/mod.toml"),
            "id = \"mod-b\"\nname = \"Mod B\"\nload_order = 0\nwasm_module = \"mod.wasm\"\n",
        )
        .unwrap();

        let cfg = ModsStartupConfig {
            dir: Some(dir.clone()),
            disabled: false,
        };
        let mut diag = mods::ModDiagnosticsSnapshot::default();
        diag.load_errors.insert(
            "mod-b".to_owned(),
            "Wasm fuel exhausted for mod 'mod-b' (budget: 10000000)".to_owned(),
        );
        diag.runtime_errors.insert(
            "mod-a".to_owned(),
            vec!["[item.tooltip_build] wasm mod 'mod-a' d2r_mod_invoke trapped: unreachable".to_owned()],
        );
        diag.startup_warnings
            .push("invalid mods-state.json: using defaults".to_owned());

        let data = build_panel_data_with_diagnostics(
            &cfg,
            None,
            &PersistedModsState::default(),
            &diag,
        );
        assert_eq!(data.entries.len(), 2);
        assert_eq!(data.entries[0].id, "mod-a");
        assert_eq!(data.entries[1].id, "mod-b");
        assert_eq!(
            data.entries[1].status,
            ModEntryStatus::Error(
                "Wasm fuel exhausted for mod 'mod-b' (budget: 10000000)".to_owned()
            )
        );
        assert_eq!(data.entries[0].runtime_errors.len(), 1);
        assert_eq!(data.startup_diagnostics.len(), 1);

        // Even when both mods started with load_order = 0, moving mod-b up produces distinct
        // persisted load orders with mod-b (#10) ahead of mod-a (#20).
        let new_orders = compute_reordered_load_orders(&data.entries, "mod-b", -1).unwrap();
        assert_eq!(new_orders.get("mod-b"), Some(&10));
        assert_eq!(new_orders.get("mod-a"), Some(&20));

        let mut persisted = PersistedModsState::default();
        persisted.load_order = new_orders;
        let reordered_data =
            build_panel_data_with_diagnostics(&cfg, None, &persisted, &diag);
        assert_eq!(reordered_data.entries[0].id, "mod-b");
        assert_eq!(reordered_data.entries[0].load_order, 10);
        assert_eq!(reordered_data.entries[1].id, "mod-a");
        assert_eq!(reordered_data.entries[1].load_order, 20);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundled_ragdoll_physics_mod_appears_in_panel_and_toggles_cleanly() {
        let dir = unique_temp_dir("ragdoll_panel");
        let hooks = Arc::new(d2_mod::HookRegistry::new());
        let mut manager = ModManager::new(Arc::clone(&hooks));
        mods::register_client_builtins(&mut manager);

        let mut manifest = mods::ragdoll_physics::bundled_manifest().unwrap();
        manifest.builtin_plugin = Some(mods::ragdoll_physics::MOD_ID.to_owned());
        manager.register_manifest(manifest, None).unwrap();

        let cfg = ModsStartupConfig {
            dir: Some(dir.clone()),
            disabled: false,
        };
        let off_data = build_panel_data_for(&cfg, Some(&manager), &PersistedModsState::default());
        assert_eq!(off_data.entries.len(), 1);
        let entry = &off_data.entries[0];
        assert_eq!(entry.id, mods::ragdoll_physics::MOD_ID);
        assert_eq!(entry.version, "0.1.0");
        assert!(!entry.enabled);
        assert!(entry.kinds.rust);
        assert_eq!(entry.author.as_deref(), Some("Idea by 4Spartah"));
        assert!(entry.description.contains("4Spartah"));
        assert!(entry.description.contains("https://www.nexusmods.com/diablo2resurrected/mods/1402"));
        assert!(!hooks.has_any_hooks());

        let msg_on = toggle_mod_in_manager(&mut manager, mods::ragdoll_physics::MOD_ID, true).unwrap();
        assert!(msg_on.contains("Enabled"));
        assert!(mods::ragdoll_physics::is_active());
        assert!(hooks.has_any_hooks());

        let on_data = build_panel_data_for(&cfg, Some(&manager), &PersistedModsState::default());
        assert_eq!(on_data.enabled_count(), 1);
        assert!(on_data.entries[0].enabled);

        let msg_off = toggle_mod_in_manager(&mut manager, mods::ragdoll_physics::MOD_ID, false).unwrap();
        assert!(msg_off.contains("Disabled"));
        assert!(!mods::ragdoll_physics::is_active());
        assert!(!hooks.has_any_hooks());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mod_switches_with_what_it_needs() {
        let mut manager = ModManager::new(Arc::new(d2_mod::HookRegistry::new()));
        for (id, needs) in [("base", ""), ("middle", "\"base\""), ("top", "\"middle\""), ("broken", "\"base\", \"absent\"")] {
            let toml = format!("id = \"{id}\"\nname = \"{id}\"\nenabled = false\ndependencies = [{needs}]\n");
            manager.register_manifest(ModManifest::parse_toml(&toml).unwrap(), None).unwrap();
        }
        let (changed, message) = toggle_with_dependencies(&mut manager, "top", true).unwrap();
        assert_eq!(changed, ["base", "middle", "top"]);
        assert!(message.contains("base, middle"), "{message}");
        let (changed, _) = toggle_with_dependencies(&mut manager, "base", false).unwrap();
        assert_eq!(changed, ["top", "middle", "base"]);
        assert!(manager.enabled_mods().is_empty());
        assert!(toggle_with_dependencies(&mut manager, "broken", true).is_err());
        assert!(manager.enabled_mods().is_empty(), "a failed toggle leaves nothing behind");
        assert!(toggle_with_dependencies(&mut manager, "nowhere", true).unwrap_err().contains("unknown mod"));
    }
}
