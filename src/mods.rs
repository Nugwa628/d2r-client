//! Client mod runtime wiring (`--mods-dir`, `D2R_MODS_DIR`, `<config_root>/mods`).
//!
//! When no mods directory exists or no mods are enabled, initialization is a fast no-op and leaves
//! [`d2_mod::has_global_hooks`] false so unmodded runs incur zero overhead and zero behavior change.

pub mod belt_refill;
pub mod clanker;
pub mod combat_telemetry;
pub mod dev_menu;
pub mod devtools;
pub mod files;
pub mod hotkeys;
pub mod kit;
pub mod package;
pub mod player_pages;
pub mod ragdoll_physics;
pub mod section;
pub mod stash_send;
pub mod stash_tabs;
pub mod theorycrafter;
pub mod vendor_refresh;
pub mod wasm_host;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use d2r_assets::mod_hooks::GameFilesAssetReader;
use d2_mod::{
    DispatchReport, HookPoint, HookRegistry, ItemTooltipBuild, ItemTooltipBuildPayload,
    LifecycleFrameTick, LifecycleFrameTickPayload, LifecycleShutdown, LifecycleShutdownPayload,
    LifecycleStartup, LifecycleStartupPayload, LifecycleWorldEnter, LifecycleWorldEnterPayload,
    LifecycleWorldLeave, LifecycleWorldLeavePayload, LogLevel, ModError, ModLogger, ModManager,
    ModManifest, ModResult, PluginId,
};
use d2r_ui::item_tooltip::{Line as TooltipLine, Tint as TooltipTint};

use crate::mods::belt_refill::BeltRefillPlugin;
use crate::mods::combat_telemetry::{CombatTelemetryPlugin, TelemetryHandle};
use crate::mods::dev_menu::{DevMenu, DevMenuPlugin};
use crate::mods::player_pages::{PlayerPagesHandle, PlayerPagesPlugin};
use crate::mods::stash_send::StashSend;
use crate::mods::stash_tabs::{StashTabsHandle, StashTabsPlugin};
use crate::mods::vendor_refresh::{VendorRefreshHandle, VendorRefreshPlugin};
use crate::ui::mod_panel_bridge::PanelHost;
use crate::ui::ref_panel_host::{LoadEvent, RefPanelHost, RegisterIssue};

/// Environment variable selecting the client mods directory.
pub const MODS_DIR_ENV: &str = "D2R_MODS_DIR";
/// Environment variable disabling mod loading (`1`, `true`, `yes`).
pub const MODS_DISABLE_ENV: &str = "D2R_NO_MODS";

/// Where and in which game something was asked for. Work that takes time keeps it, so that it never reaches another game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    /// What [`private_game`] said, [`NO_GAME`] also in a game with others.
    pub game: u64,
    /// The number of the connection to a game, which also tells games with others apart. The time between two
    /// connections has a number of its own.
    pub session: u64,
}

impl Origin {
    pub fn now() -> Self {
        Self { game: private_game(), session: devtools::link::link().session().number() }
    }
}

const MAX_RUNTIME_ERRORS_PER_MOD: usize = 8;

/// Snapshot of captured mod load, initialization, and runtime/Wasm errors for UI diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModDiagnosticsSnapshot {
    /// Per-mod fatal load/init errors (manifest parse, missing `.wasm`, Wasm init trap/OOF, etc.).
    pub load_errors: BTreeMap<String, String>,
    /// Per-mod runtime errors captured from hook dispatch (`FuelExhausted`, traps) or error logs.
    pub runtime_errors: BTreeMap<String, Vec<String>>,
    /// General startup warnings (e.g. missing explicit `--mods-dir`, invalid `mods-state.json`).
    pub startup_warnings: Vec<String>,
}

static CLIENT_MOD_MANAGER: Mutex<Option<ModManager>> = Mutex::new(None);
static ACTIVE_STARTUP_CONFIG: Mutex<Option<ModsStartupConfig>> = Mutex::new(None);
static MOD_DIAGNOSTICS: Mutex<ModDiagnosticsSnapshot> = Mutex::new(ModDiagnosticsSnapshot {
    load_errors: BTreeMap::new(),
    runtime_errors: BTreeMap::new(),
    startup_warnings: Vec::new(),
});

struct ClientModLogger;

impl ModLogger for ClientModLogger {
    fn log(&self, plugin_id: &str, level: LogLevel, message: &str) {
        eprintln!("[mod:{plugin_id}] {}: {message}", level.label());
        if level == LogLevel::Error {
            record_mod_runtime_error(plugin_id, message.to_owned());
        }
    }
}

/// Returns a cloned snapshot of all captured mod load, startup, and runtime/Wasm diagnostics.
pub fn diagnostics_snapshot() -> ModDiagnosticsSnapshot {
    MOD_DIAGNOSTICS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Clears all captured process-wide mod diagnostics (called at the start of [`initialize`]).
pub fn clear_diagnostics() {
    let mut diag = MOD_DIAGNOSTICS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    diag.load_errors.clear();
    diag.runtime_errors.clear();
    diag.startup_warnings.clear();
}

/// Records a per-mod load/init failure so the Mods panel surfaces it cleanly alongside stderr.
pub fn record_mod_load_error(mod_id: &str, message: impl Into<String>) {
    let msg = message.into();
    eprintln!("d2r-client: mod '{mod_id}' failed to load: {msg}");
    let mut diag = MOD_DIAGNOSTICS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    diag.load_errors.insert(mod_id.to_owned(), msg);
}

/// Records a per-mod runtime/Wasm error (deduplicated and bounded per mod).
pub fn record_mod_runtime_error(mod_id: &str, message: impl Into<String>) {
    let msg = message.into();
    let mut diag = MOD_DIAGNOSTICS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let list = diag.runtime_errors.entry(mod_id.to_owned()).or_default();
    if list.iter().any(|existing| existing == &msg) {
        return;
    }
    if list.len() >= MAX_RUNTIME_ERRORS_PER_MOD {
        list.remove(0);
    }
    list.push(msg);
}

/// Clears captured load and runtime errors for a single mod (e.g. after clean re-enable/disable).
pub fn clear_mod_errors(mod_id: &str) {
    let mut diag = MOD_DIAGNOSTICS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    diag.load_errors.remove(mod_id);
    diag.runtime_errors.remove(mod_id);
}

/// Records a general startup warning surfaced in the Mods panel status band.
pub fn record_startup_warning(message: impl Into<String>) {
    let msg = message.into();
    eprintln!("d2r-client: mods warning: {msg}");
    let mut diag = MOD_DIAGNOSTICS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !diag.startup_warnings.iter().any(|existing| existing == &msg) {
        diag.startup_warnings.push(msg);
    }
}

/// Records isolated callback/Wasm errors from a [`DispatchReport`] to both stderr and Mods panel
/// diagnostics (`Wasm fuel exhausted`, `d2r_mod_invoke trapped`, JSON decode failures, etc.).
pub fn record_dispatch_errors(report: &DispatchReport) {
    for err in &report.errors {
        let detail = format!("[{}] {}", err.hook_id, err.message);
        eprintln!("d2r-client: mod hook error in {}: {detail}", err.plugin_id);
        record_mod_runtime_error(err.plugin_id.as_str(), detail);
    }
}

/// Mod flags to forward when spawning a locally embedded `d2-server` process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ServerModArgs {
    /// Pass no extra flags (default unmodded launch; stays compatible with older servers).
    #[default]
    None,
    /// Pass `--no-mods` to explicitly disable server-side mod loading.
    NoMods,
    /// Pass `--mods-dir <dir>` so the embedded server loads the same mods folder as the client.
    ModsDir(PathBuf),
}

impl ServerModArgs {
    /// Resolves which mod CLI flags to forward to a locally spawned `d2-server`.
    ///
    /// - When `--no-mods` / `D2R_NO_MODS` is set, forwards `--no-mods`.
    /// - When `--mods-dir` or `D2R_MODS_DIR` was explicitly supplied, forwards `--mods-dir <dir>`.
    /// - When using the default `<config_root>/mods` folder, forwards `--mods-dir <dir>` only
    ///   when active mods are loaded so unmodded default launches pass no extra flags.
    pub fn resolve(
        config: &ModsStartupConfig,
        env_mods_dir: Option<&Path>,
        has_active_mods: bool,
    ) -> Self {
        if config.disabled {
            return Self::NoMods;
        }
        if let Some(dir) = &config.dir {
            return Self::ModsDir(dir.clone());
        }
        if let Some(dir) = env_mods_dir {
            return Self::ModsDir(dir.to_path_buf());
        }
        if has_active_mods && let Some(dir) = config.effective_dir() {
            return Self::ModsDir(dir);
        }
        Self::None
    }

    /// Appends the resolved `d2-server` CLI flags (`--no-mods` or `--mods-dir <dir>`).
    pub fn push_cli_args(&self, args: &mut Vec<String>) {
        match self {
            Self::None => {}
            Self::NoMods => args.push("--no-mods".into()),
            Self::ModsDir(dir) => {
                args.push("--mods-dir".into());
                args.push(dir.display().to_string());
            }
        }
    }
}

/// Resolves the [`ServerModArgs`] for the current client process state.
///
/// Validates that a resolved `--mods-dir` actually exists on disk (so an absent directory does
/// not abort `d2-server` startup with `NotFound`) and absolutizes relative paths so the spawned
/// server sees the exact same directory regardless of working directory.
pub fn active_server_mod_args() -> ServerModArgs {
    let config = ACTIVE_STARTUP_CONFIG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| ModsStartupConfig {
            dir: None,
            disabled: env_disables_mods(),
        });
    let env_dir = std::env::var(MODS_DIR_ENV)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let has_active_mods = with_manager(|m| !m.enabled_mods().is_empty()).unwrap_or(false);
    match ServerModArgs::resolve(&config, env_dir.as_deref(), has_active_mods) {
        ServerModArgs::ModsDir(dir) => {
            if !dir.is_dir() {
                eprintln!(
                    "d2r-client: skipping --mods-dir forwarding to d2-server (directory not found: {})",
                    dir.display()
                );
                return ServerModArgs::None;
            }
            let resolved = if dir.is_relative() {
                std::env::current_dir()
                    .map(|cwd| cwd.join(&dir))
                    .unwrap_or(dir)
            } else {
                dir
            };
            ServerModArgs::ModsDir(resolved)
        }
        other => other,
    }
}

/// The mods directory with which the mods were started, also while they start and end. None before that and without mods.
pub fn startup_dir() -> Option<PathBuf> {
    ACTIVE_STARTUP_CONFIG.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.effective_dir()
}

/// Startup configuration parsed from CLI flags and environment variables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModsStartupConfig {
    pub dir: Option<PathBuf>,
    pub disabled: bool,
}

impl ModsStartupConfig {
    /// Resolves the effective mods directory (explicit CLI `--mods-dir`, else `D2R_MODS_DIR`,
    /// else `<config_root>/mods`).
    pub fn effective_dir(&self) -> Option<PathBuf> {
        if self.disabled {
            return None;
        }
        if let Some(dir) = &self.dir {
            return Some(dir.clone());
        }
        if let Ok(env_dir) = std::env::var(MODS_DIR_ENV) {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
        d2r_assets::app_paths::config_root().map(|root| root.join("mods"))
    }
}

fn env_disables_mods() -> bool {
    std::env::var(MODS_DISABLE_ENV).is_ok_and(|v| {
        let s = v.trim();
        s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("yes")
    })
}

/// Extracts `--mods-dir <PATH>`, `--mods-dir=<PATH>`, and `--no-mods` from startup arguments
/// without altering any other command-line switches.
pub fn take_startup_flags(args: &mut Vec<String>) -> Result<ModsStartupConfig, String> {
    let mut cfg = ModsStartupConfig {
        dir: None,
        disabled: env_disables_mods(),
    };
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--no-mods" {
            cfg.disabled = true;
            args.remove(i);
            continue;
        }
        if args[i] == "--mods-dir" {
            if i + 1 >= args.len() {
                return Err("--mods-dir requires a directory path".to_owned());
            }
            if crate::realm_proof::is_recognized_cli_flag(&args[i + 1]) {
                return Err(format!("--mods-dir requires a directory path, got flag '{}'", args[i + 1]));
            }
            let path = args.remove(i + 1);
            args.remove(i);
            if path.trim().is_empty() {
                return Err("--mods-dir requires a non-empty directory path".to_owned());
            }
            cfg.dir = Some(PathBuf::from(path));
            continue;
        }
        if let Some(rest) = args[i].strip_prefix("--mods-dir=") {
            if rest.trim().is_empty() {
                return Err("--mods-dir= requires a non-empty directory path".to_owned());
            }
            cfg.dir = Some(PathBuf::from(rest));
            args.remove(i);
            continue;
        }
        i += 1;
    }
    Ok(cfg)
}

/// Feature packages that share one builtin name on the client and the server.
#[cfg(test)]
const FEATURE_PACKAGE_IDS: [&str; 7] = [
    player_pages::MOD_ID,
    stash_tabs::MOD_ID,
    stash_send::MOD_ID,
    belt_refill::MOD_ID,
    vendor_refresh::MOD_ID,
    combat_telemetry::MOD_ID,
    dev_menu::MOD_ID,
];

static PANEL_HOST: OnceLock<PanelHost> = OnceLock::new();
static STASH_SEND: OnceLock<StashSend> = OnceLock::new();
static TELEMETRY: OnceLock<TelemetryHandle> = OnceLock::new();

/// The process-wide panel registry shared by the `mod:ui.panel.*` services, the dev menu and the window overlays.
pub fn panel_host() -> PanelHost {
    PANEL_HOST.get_or_init(PanelHost::new).clone()
}

/// The process-wide `player-pages` handle.
pub fn player_pages_handle() -> PlayerPagesHandle {
    PlayerPagesHandle::global()
}

/// The process-wide `stash-tabs` handle.
pub fn stash_tabs_handle() -> StashTabsHandle {
    StashTabsHandle::global()
}

/// The process-wide `stash-send` handle; the builtin plugin and the window share it.
pub fn stash_send_handle() -> StashSend {
    STASH_SEND.get_or_init(StashSend::new).clone()
}

/// The process-wide `combat-telemetry` handle.
pub fn telemetry_handle() -> TelemetryHandle {
    TELEMETRY.get_or_init(TelemetryHandle::default).clone()
}

#[derive(Default)]
struct Retained {
    belt_refill: Option<BeltRefillPlugin>,
    vendor_refresh: Option<VendorRefreshHandle>,
    dev_menu: Option<DevMenu>,
    dev_menu_config: Option<d2_mod::ModConfig>,
}

static RETAINED: Mutex<Retained> = Mutex::new(Retained {
    belt_refill: None,
    vendor_refresh: None,
    dev_menu: None,
    dev_menu_config: None,
});

fn retain(f: impl FnOnce(&mut Retained)) {
    f(&mut RETAINED.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Shared handles of the client feature packages for the window and its overlays.
///
/// The session handles are process-wide and always usable (they report unavailable while their package is off);
/// the others are `Some` only while the package is enabled under its manifest id, so the overlays hide its controls otherwise.
#[derive(Clone)]
pub struct ClientBuiltinHandles {
    pub player_pages: PlayerPagesHandle,
    pub stash_tabs: StashTabsHandle,
    pub stash_send: StashSend,
    pub combat_telemetry: TelemetryHandle,
    pub belt_refill: Option<BeltRefillPlugin>,
    pub vendor_refresh: Option<VendorRefreshHandle>,
    pub dev_menu: Option<DevMenu>,
}

/// Whether the builtin package `id` is enabled on the active client manager.
pub fn package_enabled(id: &str) -> bool {
    with_manager(|manager| manager.enabled_mods().iter().any(|enabled| enabled.as_str() == id)).unwrap_or(false)
}

/// The current handles; the per-enable ones are filtered by whether their package is enabled.
pub fn client_builtin_handles() -> ClientBuiltinHandles {
    let retained = RETAINED.lock().unwrap_or_else(|e| e.into_inner());
    ClientBuiltinHandles {
        player_pages: player_pages_handle(),
        stash_tabs: stash_tabs_handle(),
        stash_send: stash_send_handle(),
        combat_telemetry: telemetry_handle(),
        belt_refill: retained.belt_refill.clone().filter(BeltRefillPlugin::is_enabled),
        vendor_refresh: retained.vendor_refresh.clone().filter(VendorRefreshHandle::is_enabled),
        dev_menu: retained.dev_menu.clone().filter(DevMenu::is_enabled),
    }
}

/// Registers all compiled-in client-only Tier 3 [`d2_mod::ModPlugin`] factories on `manager`.
pub fn register_client_builtins(manager: &mut ModManager) {
    let builtins = manager.builtins_mut();
    builtins.register(ragdoll_physics::MOD_ID, || Box::new(ragdoll_physics::RagdollPhysicsPlugin::default()));
    builtins.register(player_pages::MOD_ID, || Box::new(PlayerPagesPlugin::default()));
    builtins.register(stash_tabs::MOD_ID, || Box::new(StashTabsPlugin::default()));
    builtins.register(stash_send::MOD_ID, || stash_send_handle().plugin());
    builtins.register(belt_refill::MOD_ID, || {
        let plugin = BeltRefillPlugin::default();
        retain(|r| r.belt_refill = Some(plugin.clone()));
        Box::new(plugin)
    });
    builtins.register(vendor_refresh::MOD_ID, || {
        let (plugin, handle) = VendorRefreshPlugin::new();
        retain(|r| r.vendor_refresh = Some(handle));
        Box::new(plugin)
    });
    builtins.register(combat_telemetry::MOD_ID, || Box::new(CombatTelemetryPlugin::with_handle(telemetry_handle())));
    builtins.register(dev_menu::MOD_ID, || {
        let plugin = DevMenuPlugin::new(panel_host());
        let menu = plugin.menu();
        let pending_config = {
            let mut retained = RETAINED.lock().unwrap_or_else(|e| e.into_inner());
            retained.dev_menu = Some(menu.clone());
            retained.dev_menu_config.clone()
        };
        if let Some(cfg) = pending_config {
            menu.set_config(Some(cfg));
        }
        Box::new(plugin)
    });
    builtins.register(theorycrafter::MOD_ID, || {
        Box::new(theorycrafter::TheorycrafterPlugin)
    });
    builtins.register(clanker::MOD_ID, || Box::new(clanker::ClankerPlugin));
    builtins.register(devtools::MOD_ID, || Box::new(devtools::DevToolsPlugin));
}

/// Drops what a disabled plugin left on the shared hosts: HUD layers and floats, open panels, telemetry subscription.
pub fn teardown_plugin(plugin_id: &str) {
    if let Some(hud) = crate::ui::mod_hud_bridge::live_host() {
        hud.on_plugin_disabled(plugin_id);
    }
    panel_host().clear_plugin(plugin_id);
    telemetry_handle().remove_subscriber(plugin_id);
    unregister_reference_panels(plugin_id);
}

static LAST_ENABLED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static PENDING_KEYBIND_RESETS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static MOD_STATE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Counts every change of the enabled plugin set (enable, disable, reload), so the window re-syncs even from or to zero plugins.
pub fn mod_state_generation() -> u64 {
    MOD_STATE_GENERATION.load(Ordering::Acquire)
}

/// Drains plugin ids that went through a disable transition since the last keybind sync, so the
/// window drops their Controls rows and held keys even if the plugin was re-enabled before the next frame.
pub fn take_pending_keybind_resets() -> BTreeSet<String> {
    std::mem::take(&mut *PENDING_KEYBIND_RESETS.lock().unwrap_or_else(|e| e.into_inner()))
}

fn enabled_ids(manager: &ModManager) -> Vec<String> {
    manager.enabled_mods().iter().map(|id| id.as_str().to_owned()).collect()
}

fn enabled_fingerprint(manager: &ModManager) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    manager.enabled_mods().iter().for_each(|id| id.as_str().hash(&mut hasher));
    hasher.finish()
}

/// Synchronous teardown invoked by `ModManager::disable_mod` at the exact disable transition,
/// before any subsequent `enable_mod` in the same closure can initialize a replacement instance.
fn on_plugin_disabled_now(plugin_id: &str) {
    teardown_plugin(plugin_id);
    PENDING_KEYBIND_RESETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(plugin_id.to_owned());
    MOD_STATE_GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Records `now` as the enabled set and tears down any plugin that left it without already being
/// torn down synchronously via [`on_plugin_disabled_now`].
fn settle_enabled_set(now: Vec<String>, already_disabled: Vec<String>) -> Vec<String> {
    let gone: Vec<String> = {
        let mut last = LAST_ENABLED.lock().unwrap_or_else(|e| e.into_inner());
        if *last == now {
            return Vec::new();
        }
        let gone = last.iter().filter(|id| !now.contains(id)).cloned().collect();
        *last = now;
        gone
    };
    MOD_STATE_GENERATION.fetch_add(1, Ordering::AcqRel);
    let mut torn = Vec::new();
    for id in gone {
        if already_disabled.contains(&id) {
            continue;
        }
        PENDING_KEYBIND_RESETS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone());
        teardown_plugin(&id);
        torn.push(id);
    }
    torn
}

/// Tears down every plugin that left the enabled set since the last settle; returns their ids.
///
/// [`with_manager`] and [`shutdown`] settle on the spot, so this only catches a manager changed outside them.
pub fn reap_disabled_plugins() -> Vec<String> {
    let (now, disabled) = with_manager(|manager| {
        let disabled = manager
            .take_disabled_transitions()
            .into_iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        (enabled_ids(manager), disabled)
    })
    .unwrap_or_else(|| (Vec::new(), Vec::new()));
    settle_enabled_set(now, disabled)
}

static HUD_CAMERA: Mutex<Option<([f32; 2], [f32; 2])>> = Mutex::new(None);

/// The window's gameplay camera (focus in subtiles, output size in pixels) for the HUD unit projection; `None` clears it.
pub fn set_hud_camera(camera: Option<([f32; 2], [f32; 2])>) {
    *HUD_CAMERA.lock().unwrap_or_else(|e| e.into_inner()) = camera;
}

/// The gameplay view the HUD projects units with, as the world frame frames the hero; `None` before the window set one.
pub fn hud_view() -> Option<crate::monster_view::GameplayView> {
    let (focus, size) = (*HUD_CAMERA.lock().unwrap_or_else(|e| e.into_inner()))?;
    let mut view = crate::monster_view::GameplayView::new(Some(d2_gs::d2gs::Position { x: 0, y: 0 }), size, crate::monster_view::ViewPan::Closed)?
        .with_zoom(crate::ui::live::camera_zoom_scale())
        .with_perspective(crate::ui::live::camera_perspective_on());
    view.focus = focus;
    Some(view)
}

/// One mod's `[[keybinds]]` declarations and whether the mod is enabled now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModKeybindSet {
    pub mod_id: String,
    pub decls: Vec<d2_mod::data_patch::KeybindDecl>,
    pub enabled: bool,
}

static DECLARED_KEYBINDS: Mutex<Vec<(String, Vec<d2_mod::data_patch::KeybindDecl>)>> = Mutex::new(Vec::new());

/// The keybind declarations of every discovered directory mod with the live enabled flag, for the Controls rows.
pub fn declared_keybinds() -> Vec<ModKeybindSet> {
    let declared = DECLARED_KEYBINDS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    declared
        .into_iter()
        .map(|(mod_id, decls)| ModKeybindSet { enabled: package_enabled(&mod_id), mod_id, decls })
        .collect()
}

fn bind_client_plugin_if_needed(manifest: &mut ModManifest, raw_toml: Option<&str>) {
    if manifest.builtin_plugin.is_some() || manifest.wasm_module.is_some() {
        return;
    }
    if let Some(plugin) = raw_toml.and_then(ragdoll_physics::extract_toml_client_plugin) {
        manifest.builtin_plugin = Some(plugin);
    } else if manifest.id == ragdoll_physics::MOD_ID {
        manifest.builtin_plugin = Some(ragdoll_physics::MOD_ID.to_owned());
    }
}

/// Returns whether the environment keeps the mod off.
fn apply_bundled_env_override(manifest: &mut ModManifest, ragdolls: ragdoll_physics::EnvOverride) -> bool {
    if manifest.id == ragdoll_physics::MOD_ID {
        match ragdolls {
            ragdoll_physics::EnvOverride::ForceDisabled => {
                manifest.enabled = false;
                return true;
            }
            ragdoll_physics::EnvOverride::ForceEnabled { .. } => manifest.enabled = true,
            ragdoll_physics::EnvOverride::Unset => {}
        }
    }
    false
}

/// A manifest that is read but not registered yet.
struct FoundMod {
    manifest: ModManifest,
    dir: Option<PathBuf>,
    toml: String,
    /// The environment keeps it off, whoever needs it.
    forced_off: bool,
}

/// Applies the player's switches and load order and the environment to a manifest.
fn found_mod(mut manifest: ModManifest, dir: Option<PathBuf>, toml: String, persisted: &crate::mods_ui::PersistedModsState) -> FoundMod {
    bind_client_plugin_if_needed(&mut manifest, Some(&toml));
    if let Some(&flag) = persisted.enabled.get(&manifest.id) {
        manifest.enabled = flag;
    }
    if let Some(&order) = persisted.load_order.get(&manifest.id) {
        manifest.load_order = order;
    }
    let forced_off = apply_bundled_env_override(&mut manifest, ragdoll_physics::env_override());
    FoundMod { manifest, dir, toml, forced_off }
}

/// The form of a mod's id in the names of its tools and hooks, which have no signs.
fn plain_id(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect()
}

/// Keeps one mod of each id. A second one would share the first one's switch, tools and keys, also when the two ids
/// differ only in signs or capitals. The ids of the client's own mods belong to these and to copies of them.
fn drop_doubles(found: &mut Vec<FoundMod>, load_errors: &mut Vec<(String, String)>) {
    let own = [ragdoll_physics::MOD_ID, clanker::MOD_ID, theorycrafter::MOD_ID, devtools::MOD_ID];
    let mut first: BTreeMap<String, String> = BTreeMap::new();
    found.retain(|f| {
        let id = &f.manifest.id;
        let name = format!("{id} in {}", f.dir.as_ref().map_or_else(String::new, |d| d.display().to_string()));
        let plain = plain_id(id);
        let other = first.get(&plain).cloned().or_else(|| own.iter().find(|o| plain_id(o) == plain && *o != id).map(|o| format!("{o} in the client")));
        if let Some(other) = other {
            load_errors.push((id.clone(), format!("{name} is not loaded: its id is the same as that of {other}")));
            return false;
        }
        first.insert(plain, name);
        true
    });
}

/// Adds the mods that come with the client, unless the mods directory has its own copy. Call it after [`drop_doubles`].
fn add_bundled_mods(found: &mut Vec<FoundMod>, persisted: &crate::mods_ui::PersistedModsState, load_errors: &mut Vec<(String, String)>) {
    let bundled = [
        (ragdoll_physics::MOD_ID, ragdoll_physics::BUNDLED_MANIFEST_TOML, ragdoll_physics::bundled_manifest()),
        (clanker::MOD_ID, clanker::BUNDLED_MANIFEST_TOML, clanker::bundled_manifest()),
        (theorycrafter::MOD_ID, theorycrafter::BUNDLED_MANIFEST_TOML, theorycrafter::bundled_manifest()),
        (devtools::MOD_ID, devtools::BUNDLED_MANIFEST_TOML, devtools::bundled_manifest()),
    ];
    for (mod_id, toml, manifest) in bundled {
        let copy = found.iter().position(|f| f.manifest.id == mod_id);
        // The client writes the copies of these for the game server. They lack what only the client has.
        if copy.is_some() && ![theorycrafter::MOD_ID, devtools::MOD_ID].contains(&mod_id) {
            continue;
        }
        match manifest {
            Ok(mut manifest) => {
                if let Some(i) = copy {
                    manifest.enabled = found.remove(i).manifest.enabled;
                }
                found.push(found_mod(manifest, None, toml.to_owned(), persisted));
            }
            Err(err) => load_errors.push((mod_id.to_owned(), err.to_string())),
        }
    }
}

/// Switches on what the wanted mods depend on. A dependency the player has switched off stays off.
fn want_dependencies(found: &mut [FoundMod], persisted: &crate::mods_ui::PersistedModsState) {
    loop {
        let needed: Vec<String> = found.iter().filter(|f| f.manifest.enabled).flat_map(|f| f.manifest.dependencies.clone()).collect();
        let next = found.iter_mut().find(|f| {
            !f.manifest.enabled && !f.forced_off && needed.contains(&f.manifest.id) && persisted.enabled.get(&f.manifest.id) != Some(&false)
        });
        match next {
            Some(f) => f.manifest.enabled = true,
            None => return,
        }
    }
}

/// Reads all mods and decides which of them are wanted.
fn gather(mods_dir: Option<&Path>, persisted: &crate::mods_ui::PersistedModsState, load_errors: &mut Vec<(String, String)>) -> ModResult<Vec<FoundMod>> {
    let mut found = mods_dir.map_or_else(|| Ok(Vec::new()), |dir| read_manifests(dir, persisted, load_errors))?;
    drop_doubles(&mut found, load_errors);
    add_bundled_mods(&mut found, persisted, load_errors);
    want_dependencies(&mut found, persisted);
    Ok(found)
}

/// Registers the manifests and switches the wanted ones on.
fn register_and_activate(manager: &mut ModManager, found: Vec<FoundMod>, load_errors: &mut Vec<(String, String)>) -> Vec<PluginId> {
    let mut wanted: Vec<(i32, String)> = Vec::new();
    for FoundMod { manifest, dir, .. } in found {
        let (id, is_wanted, order) = (manifest.id.clone(), manifest.enabled, manifest.load_order);
        match manager.register_manifest(manifest, dir) {
            Ok(_) if is_wanted => wanted.push((order, id)),
            Ok(_) => {}
            Err(err) => load_errors.push((id, err.to_string())),
        }
    }
    activate_wanted_resilient(manager, wanted, load_errors)
}

/// The manifest texts of all registered mods, for the sections that only this client reads.
static MANIFEST_TEXTS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Tells Clanker and the Controls page what the mods that are switched on now declare. Call it after every change of
/// them.
pub fn sync_declared() {
    let manifests = sync_clanker();
    let (commands, wrong) = hotkeys::commands(&manifests);
    for (mod_id, error) in wrong {
        record_mod_runtime_error(&mod_id, error);
    }
    // Tests must not write into the settings of this computer.
    let store = if cfg!(test) {
        Arc::new(std::sync::RwLock::new(d2r_ui::options::store::Store::memory()))
    } else {
        crate::item_sounds::npc_talk::settings_store()
    };
    if let Err(error) = d2r_ui::bindings::mod_keys::install(&store, commands) {
        record_startup_warning(format!("Hotkeys of mods: {error}"));
    }
}

fn sync_clanker() -> Vec<clanker::extensions::Manifest> {
    let texts = MANIFEST_TEXTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let manifests: Vec<_> = with_manager(|manager| {
        manager.enabled_metadata().into_iter().filter_map(|m| {
            let toml = texts.get(m.id.as_str())?.clone();
            Some(clanker::extensions::Manifest { mod_id: m.id.as_str().to_owned(), name: m.name, toml })
        }).collect()
    }).unwrap_or_default();
    for (mod_id, error) in clanker::extensions::extensions().declare(manifests.clone()) {
        record_mod_runtime_error(&mod_id, error);
    }
    manifests
}

/// The number of no game.
pub const NO_GAME: u64 = 0;

static PRIVATE_GAME: AtomicU64 = AtomicU64::new(NO_GAME);

/// The number of the running game when this client hosts it for itself alone, else [`NO_GAME`]. Work that takes time
/// keeps the number with which it was asked for, so that it never reaches the next game.
pub fn private_game() -> u64 {
    PRIVATE_GAME.load(Ordering::Acquire)
}

/// A game starts or ends. Each private one gets a number of its own.
pub fn set_private_game(on: bool) -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(NO_GAME);
    let number = if on { LAST.fetch_add(1, Ordering::AcqRel) + 1 } else { NO_GAME };
    PRIVATE_GAME.store(number, Ordering::Release);
    number
}

/// The game server goes by the copies in the mods directory. After a client that did not end properly they can still be
/// on while the mod is off.
fn switch_off_server_parts(mods_dir: &Path, enabled: &[PluginId]) {
    let parts: [(&str, fn(&Path, bool) -> Result<(), String>); 2] =
        [(theorycrafter::MOD_ID, theorycrafter::install_server_part), (devtools::MOD_ID, devtools::install_server_part)];
    for (mod_id, install) in parts {
        if !enabled.iter().any(|id| id.as_str() == mod_id)
            && let Err(error) = install(mods_dir, false)
        {
            // Somebody's own mod may well be there.
            eprintln!("d2r-client: {error}");
        }
    }
}

/// Initializes the process-wide client [`ModManager`] from `config`.
///
/// Applies persisted enable/disable and load-order overrides from `<mods_dir>/mods-state.json`
/// before activating mods, isolates per-mod manifest/Wasm/dependency errors so healthy mods still
/// load, and records all failures into [`diagnostics_snapshot`] for the Mods overlay panel.
///
/// Registers bundled client-only showcase mods (default disabled unless toggled in `mods-state.json`
/// or enabled via `D2R_RAGDOLL_PHYSICS`) so they appear in the Mods panel immediately while keeping
/// zero overhead and zero active hooks on unmodded runs.
pub fn initialize(config: &ModsStartupConfig) -> ModResult<Vec<PluginId>> {
    clear_diagnostics();
    clear_reference_panels();
    {
        let mut cfg_slot = ACTIVE_STARTUP_CONFIG
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *cfg_slot = Some(config.clone());
    }
    let Some(mods_dir) = config.effective_dir() else {
        return Ok(Vec::new());
    };

    let dir_exists = mods_dir.is_dir();
    if !dir_exists {
        let explicit = config.dir.is_some()
            || std::env::var(MODS_DIR_ENV)
                .ok()
                .is_some_and(|v| !v.trim().is_empty());
        if explicit {
            record_startup_warning(format!(
                "Configured mods directory does not exist: {}",
                mods_dir.display()
            ));
        }
    }

    let persisted = if dir_exists {
        match crate::mods_ui::load_state(&mods_dir) {
            Ok(s) => s,
            Err(err) => {
                record_startup_warning(err);
                crate::mods_ui::PersistedModsState::default()
            }
        }
    } else {
        crate::mods_ui::PersistedModsState::default()
    };

    let hooks = Arc::clone(d2_mod::global_hooks());
    let mut manager = ModManager::new(Arc::clone(&hooks));
    manager.set_on_plugin_disabled(Arc::new(on_plugin_disabled_now));
    manager.set_asset_reader(Arc::new(GameFilesAssetReader));
    manager.set_logger(Arc::new(ClientModLogger));
    manager.set_net_sender(crate::play::mod_net::global_sender());
    register_client_builtins(&mut manager);

    let mut load_errors = Vec::new();
    let found = gather(dir_exists.then_some(&*mods_dir), &persisted, &mut load_errors)?;
    let discovered_count = found.len() + load_errors.len();
    *MANIFEST_TEXTS.lock().unwrap_or_else(|e| e.into_inner()) = found.iter().map(|f| (f.manifest.id.clone(), f.toml.clone())).collect();
    let enabled = register_and_activate(&mut manager, found, &mut load_errors);
    if dir_exists {
        switch_off_server_parts(&mods_dir, &enabled);
    }
    for (mod_id, err) in load_errors {
        record_mod_load_error(&mod_id, err);
    }

    if discovered_count == 0 {
        return Ok(Vec::new());
    }

    mount_asset_overlays(&manager)?;
    if !enabled.is_empty() {
        ensure_host_bridges();
    }
    install_declared_assets(&manager);

    if !enabled.is_empty() {
        let mut payload = LifecycleStartupPayload {
            mods_dir: Some(mods_dir.to_string_lossy().into_owned()),
            enabled_mods: enabled.iter().map(|id| id.as_str().to_owned()).collect(),
        };
        let report = hooks.dispatch::<LifecycleStartup>(&mut payload);
        record_dispatch_errors(&report);
        eprintln!(
            "d2r-client: loaded {} mod(s) from {}: {}",
            enabled.len(),
            mods_dir.display(),
            payload.enabled_mods.join(", ")
        );
    }

    let now = enabled_ids(&manager);
    let disabled = manager
        .take_disabled_transitions()
        .into_iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    *CLIENT_MOD_MANAGER.lock().unwrap_or_else(|e| e.into_inner()) = Some(manager);
    settle_enabled_set(now, disabled);
    sync_declared();
    Ok(enabled)
}

/// Registers the HUD and panel host services on the process-wide hooks (a second call is a no-op).
pub fn ensure_host_bridges() {
    let _ = crate::ui::mod_hud_bridge::global_host();
    crate::ui::mod_panel_bridge::register_host_services(d2_mod::global_hooks(), &panel_host());
}

/// Publishes what the mod manifests declare to the host: default loot filters, reference panels, and keybinds for the Controls rows.
fn install_declared_assets(manager: &ModManager) {
    let enabled = directory_manifests(manager, true);
    let (filters, rejected) = mod_loot_filters(&enabled);
    for (mod_id, err) in rejected {
        record_mod_load_error(&mod_id, err);
    }
    for err in crate::loot::store::set_mod_filter_files(filters) {
        record_startup_warning(format!("mod loot filter rejected: {err}"));
    }
    register_reference_panels(&enabled);
    sync_stash_send_rules(&enabled);
    sync_dev_menu_config(&enabled);
    let declared = directory_manifests(manager, false)
        .into_iter()
        .filter(|(manifest, _)| !manifest.keybinds.is_empty())
        .map(|(manifest, _)| (manifest.id, manifest.keybinds))
        .collect();
    *DECLARED_KEYBINDS.lock().unwrap_or_else(|e| e.into_inner()) = declared;
}

fn sync_stash_send_rules(enabled: &[(ModManifest, PathBuf)]) {
    let mut pages = BTreeSet::new();
    let mut codes = BTreeSet::new();
    for (manifest, _) in enabled {
        if manifest.builtin_plugin.as_deref() != Some(stash_send::MOD_ID) {
            continue;
        }
        if let Some(arr) = manifest.config.get("stash-send.stackable_pages").and_then(|v| v.as_array()) {
            for val in arr {
                if let Some(p) = val.as_integer().and_then(|n| u8::try_from(n).ok()) {
                    pages.insert(p);
                }
            }
        }
        if let Some(arr) = manifest.config.get("stash-send.stackable_codes").and_then(|v| v.as_array()) {
            for val in arr {
                if let Some(code) = val.as_str() {
                    codes.insert(code.to_owned());
                }
            }
        }
    }
    stash_send_handle().set_rules(pages, codes);
}

fn extract_dev_menu_config(enabled: &[(ModManifest, PathBuf)]) -> Option<d2_mod::ModConfig> {
    let has_ubers = |cfg: &d2_mod::ModConfig| {
        !d2_mod::net::builtin_wire::dev_menu::parse_uber_levels_config(cfg).is_empty()
    };
    let mut from_dev_menu: Option<d2_mod::ModConfig> = None;
    let mut from_other: Option<d2_mod::ModConfig> = None;
    for (manifest, _) in enabled {
        let is_dev_menu = manifest.builtin_plugin.as_deref() == Some(dev_menu::MOD_ID)
            || manifest.id == dev_menu::MOD_ID;
        if is_dev_menu {
            if has_ubers(&manifest.config) {
                from_dev_menu = Some(manifest.config.clone());
            } else if from_dev_menu.is_none() && !manifest.config.is_empty() {
                from_dev_menu = Some(manifest.config.clone());
            }
        } else if manifest.config.get("dev-menu.uber_levels").is_some() && has_ubers(&manifest.config) {
            from_other = Some(manifest.config.clone());
        }
    }
    from_dev_menu.filter(has_ubers).or(from_other)
}

fn sync_dev_menu_config(enabled: &[(ModManifest, PathBuf)]) {
    let cfg = extract_dev_menu_config(enabled);
    let menu = {
        let mut retained = RETAINED.lock().unwrap_or_else(|e| e.into_inner());
        retained.dev_menu_config = cfg.clone();
        retained.dev_menu.clone()
    };
    if let Some(menu) = menu {
        menu.set_config(cfg);
    }
}

#[derive(Default)]
struct ReferencePanels {
    host: RefPanelHost,
    registered: BTreeSet<String>,
}

static REFERENCE_PANELS: OnceLock<Mutex<ReferencePanels>> = OnceLock::new();

fn reference_panels() -> std::sync::MutexGuard<'static, ReferencePanels> {
    REFERENCE_PANELS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` on the process-wide reference panel host the window toggles, keys and draws; never call [`with_manager`] inside `f`.
pub fn with_reference_panels<R>(f: impl FnOnce(&mut RefPanelHost) -> R) -> R {
    f(&mut reference_panels().host)
}

fn report_reference_issues(issues: Vec<RegisterIssue>) {
    for issue in issues {
        let message = format!("reference panel {}: {}", issue.panel_id, issue.message);
        if issue.rejected {
            record_mod_load_error(&issue.mod_id, message);
        } else {
            record_startup_warning(format!("mod {}: {message}", issue.mod_id));
        }
    }
}

/// Registers the enabled mods' `[[reference_panels]]` not registered yet and drops the rest; opens files itself, so call it off the UI thread.
fn register_reference_panels(enabled: &[(ModManifest, PathBuf)]) {
    let mut slots = crate::ui::ref_panel_host::OpenSlots::default();
    let mods = enabled
        .iter()
        .map(|(manifest, dir)| PreparedMod { manifest: manifest.clone(), panels: crate::ui::ref_panel_host::prepare_decls(dir, &manifest.reference_panels, &mut slots, &|| false) })
        .collect();
    register_prepared_panels(mods);
}

/// [`register_reference_panels`] over already opened declarations: no disk work.
fn register_prepared_panels(enabled: Vec<PreparedMod>) {
    let issues = {
        let mut panels = reference_panels();
        let ReferencePanels { host, registered } = &mut *panels;
        let stale: Vec<String> = registered.iter().filter(|id| !enabled.iter().any(|m| &m.manifest.id == *id)).cloned().collect();
        for id in stale {
            host.unregister_mod(&id);
            registered.remove(&id);
        }
        let mut issues = Vec::new();
        for m in enabled {
            if !m.panels.is_empty() && registered.insert(m.manifest.id.clone()) {
                issues.extend(host.register_prepared(&m.manifest.id, m.panels));
            }
        }
        issues
    };
    report_reference_issues(issues);
}

fn unregister_reference_panels(mod_id: &str) {
    let mut panels = reference_panels();
    panels.host.unregister_mod(mod_id);
    panels.registered.remove(mod_id);
}

/// Drops every registered reference panel (startup, shutdown).
pub fn clear_reference_panels() {
    let mut panels = reference_panels();
    panels.host.clear();
    panels.registered.clear();
}

/// Records the failed reference panel loads in the Mods diagnostics and logs the finished ones.
pub fn record_reference_load_events(events: &[LoadEvent]) {
    for event in events {
        match &event.result {
            Ok(entries) => eprintln!("d2r-client: mod '{}' reference panel '{}' ready ({entries} entries)", event.mod_id, event.panel_id),
            Err(why) => {
                eprintln!("d2r-client: mod '{}' reference panel '{}' failed to load: {why}", event.mod_id, event.panel_id);
                record_mod_runtime_error(&event.mod_id, format!("reference panel {}: {why}", event.panel_id));
            }
        }
    }
}

/// Collects the reference panel loads that finished since the last call (never blocks) and records them.
pub fn poll_reference_panels() {
    let events = with_reference_panels(RefPanelHost::poll_ready);
    record_reference_load_events(&events);
}

/// File a mod supplies at its root to replace the stat book's pages.
pub const STATBOOK_FILE: &str = "statbook.txt";
/// Where a mod package keeps its stat book: the asset overlay folder of the exported packages first, then the package root.
const STATBOOK_PATHS: [&str; 2] = ["data/statbook/statbook.txt", STATBOOK_FILE];
const MAX_STATBOOK_BYTES: u64 = 1024 * 1024;
/// Stat books one sync opens (each is read and closed before the next, so never more than one handle is open).
const MAX_STATBOOK_FILES: usize = 16;

fn read_confined_text(mod_dir: &Path, rel: &str, limit: u64, cancelled: &dyn Fn() -> bool) -> Result<Option<String>, String> {
    use crate::ui::bounded_loader::{ReadError, read_limited};
    let file = match d2_mod::confined_fs::open_confined_file(mod_dir, rel, true) {
        Ok(file) => file,
        Err(d2_mod::confined_fs::ConfinedOpenError::NotFound) => return Ok(None),
        Err(err) => return Err(format!("{rel}: {err}")),
    };
    let bytes = read_limited(file, limit, cancelled).map_err(|e| match e {
        ReadError::Cancelled => format!("{rel}: cancelled"),
        other => format!("{rel}: {other}"),
    })?;
    String::from_utf8(bytes).map(Some).map_err(|_| format!("{rel}: not valid UTF-8"))
}

/// The stat book ([`STATBOOK_PATHS`]) of the last enabled mod (load order) that has one, with the mods whose file was unreadable.
fn statbook_text_of(manifests: &[(ModManifest, PathBuf)], cancelled: &dyn Fn() -> bool) -> (Option<String>, Vec<(String, String)>) {
    let (mut text, mut rejected) = (None, Vec::new());
    let mut opened = 0;
    for (manifest, dir) in manifests {
        if cancelled() {
            break;
        }
        if opened >= MAX_STATBOOK_FILES {
            rejected.push((manifest.id.clone(), format!("{STATBOOK_FILE}: not read, more than {MAX_STATBOOK_FILES} stat books in one sync")));
            continue;
        }
        for rel in STATBOOK_PATHS {
            match read_confined_text(dir, rel, MAX_STATBOOK_BYTES, cancelled) {
                Ok(Some(found)) => {
                    opened += 1;
                    text = Some(found);
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    opened += 1;
                    rejected.push((manifest.id.clone(), err));
                    break;
                }
            }
        }
    }
    (text, rejected)
}

/// The stat book the enabled mods supply, parsed off the UI thread ([`request_info_sync`]), with what to report about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatBookLoad {
    /// The mod's book, or the plain book when no mod supplies one or the text is unusable.
    pub book: d2r_ui::stat_book::Book,
    /// Why a supplied text was unusable.
    pub parse_error: Option<d2r_ui::stat_book::ParseError>,
    /// `(mod id, reason)` of each unreadable `statbook.txt`.
    pub rejected: Vec<(String, String)>,
}

impl StatBookLoad {
    /// Records the unreadable and unusable books in the Mods diagnostics and returns the book to show.
    pub fn report(self) -> d2r_ui::stat_book::Book {
        for (mod_id, err) in self.rejected {
            record_mod_load_error(&mod_id, format!("stat book {err}"));
        }
        if let Some(err) = self.parse_error {
            record_startup_warning(format!("mod {STATBOOK_FILE}: {err}"));
        }
        self.book
    }
}

fn load_stat_book(manifests: &[(ModManifest, PathBuf)], cancelled: &dyn Fn() -> bool) -> StatBookLoad {
    let (text, rejected) = statbook_text_of(manifests, cancelled);
    let (book, parse_error) = d2r_ui::stat_book::Book::from_mod_text(text.as_deref());
    StatBookLoad { book, parse_error, rejected }
}

/// One enabled mod as the info-panel worker prepared it: its manifest and its reference files, already opened.
struct PreparedMod {
    manifest: ModManifest,
    panels: Vec<crate::ui::ref_panel_host::PreparedDecl>,
}

/// What the info-panel worker prepared for the enabled mods.
pub struct InfoSyncDone {
    mods: Vec<PreparedMod>,
    stat_book: StatBookLoad,
}

/// The disk work of an info-panel sync (manifests, confined reference files, stat book) for the loader thread; `None` once superseded.
fn prepare_info(dirs: &[(String, PathBuf)], cancelled: &dyn Fn() -> bool) -> Option<InfoSyncDone> {
    let mut manifests = Vec::with_capacity(dirs.len());
    for (_, dir) in dirs {
        if cancelled() {
            return None;
        }
        if let Ok(manifest) = ModManifest::load_from_file(&dir.join("mod.toml")) {
            manifests.push((manifest, dir.clone()));
        }
    }
    let stat_book = load_stat_book(&manifests, cancelled);
    if cancelled() {
        return None;
    }
    let mut slots = crate::ui::ref_panel_host::OpenSlots::default();
    let mut mods = Vec::with_capacity(manifests.len());
    for (manifest, dir) in manifests {
        let panels = crate::ui::ref_panel_host::prepare_decls(&dir, &manifest.reference_panels, &mut slots, cancelled);
        if cancelled() {
            return None;
        }
        mods.push(PreparedMod { manifest, panels });
    }
    Some(InfoSyncDone { mods, stat_book })
}

struct InfoSync {
    lane: crate::ui::bounded_loader::Lane,
    pending: Option<std::sync::mpsc::Receiver<InfoSyncDone>>,
}

static INFO_SYNC: OnceLock<Mutex<InfoSync>> = OnceLock::new();

fn info_sync() -> std::sync::MutexGuard<'static, InfoSync> {
    INFO_SYNC.get_or_init(|| Mutex::new(InfoSync { lane: Default::default(), pending: None })).lock().unwrap_or_else(|e| e.into_inner())
}

/// Queues the info-panel sync on the host's loader thread, superseding a pending one; the UI thread only snapshots the enabled mod directories.
pub fn request_info_sync() {
    let dirs = with_manager(|manager| enabled_directory_mod_dirs(manager)).unwrap_or_default();
    let loader = with_reference_panels(|host| host.loader());
    let mut slot = info_sync();
    let ticket = slot.lane.next();
    let (tx, rx) = std::sync::mpsc::channel();
    let queued = loader.submit(ticket, move |ticket| {
        if let Some(done) = prepare_info(&dirs, &|| !ticket.is_current()) {
            let _ = tx.send(done);
        }
    });
    match queued {
        Ok(()) => slot.pending = Some(rx),
        Err(why) => {
            slot.pending = None;
            drop(slot);
            record_startup_warning(format!("info panels: {why}"));
        }
    }
}

/// Registers the prepared reference panels of a finished sync and returns its stat book (never blocks, no disk work); `None` while the sync runs.
pub fn poll_info_sync() -> Option<StatBookLoad> {
    let done = {
        let mut slot = info_sync();
        match slot.pending.as_ref()?.try_recv() {
            Ok(done) => {
                slot.pending = None;
                done
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                slot.pending = None;
                return None;
            }
        }
    };
    register_prepared_panels(done.mods);
    Some(done.stat_book)
}

static ASSET_OVERLAYS_MOUNTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The `mod.toml` and directory of every directory mod (`enabled_only`: the enabled ones, in load order).
fn directory_manifests(manager: &ModManager, enabled_only: bool) -> Vec<(ModManifest, PathBuf)> {
    directory_mod_dirs(manager, enabled_only)
        .into_iter()
        .filter_map(|(_, dir)| ModManifest::load_from_file(&dir.join("mod.toml")).ok().map(|manifest| (manifest, dir)))
        .collect()
}

/// The enabled directory mods as `(id, directory)`, in load order (memory only, no disk).
fn enabled_directory_mod_dirs(manager: &ModManager) -> Vec<(String, PathBuf)> {
    directory_mod_dirs(manager, true)
}

/// The id and directory of every directory mod (`enabled_only`: the enabled ones, in load order).
fn directory_mod_dirs(manager: &ModManager, enabled_only: bool) -> Vec<(String, PathBuf)> {
    let mut dirs: std::collections::HashMap<_, _> = manager
        .statuses()
        .into_iter()
        .filter_map(|status| match status.source {
            d2_mod::ModSource::Directory(dir) => Some((status.id, (dir, status.enabled))),
            _ => None,
        })
        .collect();
    let ids: Vec<PluginId> = if enabled_only {
        manager.enabled_mods().to_vec()
    } else {
        let mut ids: Vec<PluginId> = dirs.keys().cloned().collect();
        ids.sort();
        ids
    };
    ids.iter().filter_map(|id| dirs.remove(id).map(|(dir, _)| (id.as_str().to_owned(), dir))).collect()
}

/// The `mod.toml` of every enabled directory mod, in load order.
fn enabled_manifests(manager: &ModManager) -> Vec<ModManifest> {
    directory_manifests(manager, true).into_iter().map(|(manifest, _)| manifest).collect()
}

/// Opens `rel` as a regular file strictly confined inside `mod_dir`, reusing `d2_mod::confined_fs`
/// so validation and opening share one handle with no check-then-open race or FIFO hang.
fn open_in_mod_dir(mod_dir: &Path, rel: &str) -> Result<std::fs::File, String> {
    d2_mod::confined_fs::open_confined_file(mod_dir, rel, true)
        .map_err(|err| format!("path {rel:?}: {err}"))
}

/// The enabled mods' `[[loot_filters]]` as (mod name, format, opened confined file); rejected declarations are returned apart.
fn mod_loot_filters(manifests: &[(ModManifest, PathBuf)]) -> (Vec<(String, d2_mod::data_patch::LootFilterFormat, std::fs::File)>, Vec<(String, String)>) {
    let (mut filters, mut rejected) = (Vec::new(), Vec::new());
    for (manifest, dir) in manifests {
        for decl in &manifest.loot_filters {
            match open_in_mod_dir(dir, &decl.path) {
                Ok(file) => filters.push((manifest.name.clone(), decl.format, file)),
                Err(err) => rejected.push((manifest.id.clone(), format!("loot filter {}: {err}", decl.path))),
            }
        }
    }
    (filters, rejected)
}

/// The native data profile the enabled mods declare: all declarations must agree; none leaves the vanilla default.
fn declared_data_profile(manifests: &[ModManifest]) -> ModResult<Option<d2_tables::DataProfile>> {
    let mut declared = manifests.iter().filter_map(|m| m.data_profile.map(|p| (m.id.as_str(), p))).filter(|(_, p)| p.is_d2r_schema());
    let Some((first_id, profile)) = declared.next() else { return Ok(None) };
    match declared.find(|(_, other)| *other != profile) {
        Some((id, other)) => Err(ModError::Asset(format!("mods {first_id} ({profile}) and {id} ({other}) declare different data profiles"))),
        None => Ok(Some(profile)),
    }
}

/// Mounts the enabled mods' asset overlays onto the game files, opening them first, so every later reader sees them.
fn mount_asset_overlays(manager: &ModManager) -> ModResult<()> {
    use std::sync::atomic::Ordering;
    let manifests = enabled_manifests(manager);
    if let Some(profile) = declared_data_profile(&manifests)? {
        crate::native_profile::set_data_profile(profile).map_err(ModError::Asset)?;
    }
    if ASSET_OVERLAYS_MOUNTED.load(Ordering::Acquire) {
        record_startup_warning("Asset overlays are mounted once per process; restart the client to apply overlay changes.");
        return Ok(());
    }
    if !manifests.iter().any(|m| !m.asset_overlays.is_empty()) {
        return Ok(());
    }
    let files = crate::play::open_game_files().map_err(|e| ModError::Asset(e.0))?;
    files.mount_mod_overlays(manager).map_err(|e| ModError::Asset(e.0))?;
    ASSET_OVERLAYS_MOUNTED.store(true, Ordering::Release);
    Ok(())
}

/// Discovers mods in `mods_dir`, applies persisted `enabled` and `load_order` overrides onto each
/// manifest prior to registration, and activates healthy mods in deterministic topological order
/// while isolating individual manifest, Wasm, dependency, or conflict failures.
#[cfg(test)]
pub(crate) fn discover_and_enable_resilient(
    manager: &mut ModManager,
    mods_dir: &Path,
    persisted: &crate::mods_ui::PersistedModsState,
) -> ModResult<(usize, Vec<PluginId>, Vec<(String, String)>)> {
    let mut load_errors = Vec::new();
    let found = read_manifests(mods_dir, persisted, &mut load_errors)?;
    let count = found.len() + load_errors.len();
    let enabled = register_and_activate(manager, found, &mut load_errors);
    Ok((count, enabled, load_errors))
}

/// Reads the manifest of every mod directory. One that cannot be read is an error of that mod alone.
fn read_manifests(mods_dir: &Path, persisted: &crate::mods_ui::PersistedModsState, load_errors: &mut Vec<(String, String)>) -> ModResult<Vec<FoundMod>> {
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(mods_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    let mut found = Vec::new();
    for dir in subdirs {
        let manifest_path = dir.join("mod.toml");
        if !manifest_path.is_file() {
            continue;
        }
        let folder_name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "unknown-mod".to_owned());
        let read = std::fs::read_to_string(&manifest_path).map_err(|e| e.to_string())
            .and_then(|toml| ModManifest::parse_toml(&toml).map(|m| (m, toml)).map_err(|e| e.to_string()));
        match read {
            Ok((manifest, toml)) => found.push(found_mod(manifest, Some(dir), toml, persisted)),
            Err(err) => load_errors.push((folder_name, err)),
        }
    }
    Ok(found)
}

fn activate_wanted_resilient(
    manager: &mut ModManager,
    mut wanted: Vec<(i32, String)>,
    load_errors: &mut Vec<(String, String)>,
) -> Vec<PluginId> {
    if wanted.is_empty() {
        return Vec::new();
    }

    wasm_host::register_host_services(manager.hooks());

    // Fast path: all wanted mods satisfy dependencies, conflicts, and Wasm init cleanly.
    if let Ok(enabled) = manager.enable_all() {
        if !manager.hooks().has_hooks(wasm_host::HOOK_PHYSICS_EVENTS) {
            wasm_host::deregister_host_services(manager.hooks());
        }
        return enabled;
    }

    // Isolated fallback: activate healthy mods in deterministic `(load_order, id)` topological
    // passes so a single broken Wasm module or missing dependency never blocks sibling mods.
    wanted.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut pending: Vec<String> = wanted.into_iter().map(|(_, id)| id).collect();
    loop {
        let mut progressed = false;
        let mut next_pending = Vec::new();
        for id in pending {
            match manager.enable_mod(&id) {
                Ok(()) => progressed = true,
                Err(ModError::MissingDependency { .. }) => {
                    next_pending.push(id);
                }
                Err(err) => {
                    load_errors.push((id, err.to_string()));
                }
            }
        }
        pending = next_pending;
        if !progressed || pending.is_empty() {
            break;
        }
    }
    for id in pending {
        if let Err(err) = manager.enable_mod(&id) {
            load_errors.push((id, err.to_string()));
        }
    }

    if !manager.hooks().has_hooks(wasm_host::HOOK_PHYSICS_EVENTS) {
        wasm_host::deregister_host_services(manager.hooks());
    }
    manager.enabled_mods().to_vec()
}

/// Dispatches `lifecycle.shutdown` and disables all active mods cleanly on process exit.
pub fn shutdown(reason: &str) {
    clear_reference_panels();
    d2r_ui::bindings::mod_keys::suspend();
    let taken = CLIENT_MOD_MANAGER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(mut manager) = taken else {
        return;
    };
    if !manager.enabled_mods().is_empty() {
        let mut payload = LifecycleShutdownPayload {
            reason: reason.to_owned(),
        };
        let report = manager.hooks().dispatch::<LifecycleShutdown>(&mut payload);
        record_dispatch_errors(&report);
        manager.disable_all();
        wasm_host::deregister_host_services(manager.hooks());
    }
    let disabled = manager
        .take_disabled_transitions()
        .into_iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    settle_enabled_set(Vec::new(), disabled);
    sync_clanker();
}

/// Runs `f` against the active client [`ModManager`], if initialized.
///
/// Any plugin that leaves the enabled set or transitions through disable during `f` (including a
/// disable and re-enable inside one closure) is torn down before this returns.
pub fn with_manager<R>(f: impl FnOnce(&mut ModManager) -> R) -> Option<R> {
    let (result, settle) = {
        let mut slot = CLIENT_MOD_MANAGER.lock().unwrap_or_else(|e| e.into_inner());
        let manager = slot.as_mut()?;
        let before = enabled_fingerprint(manager);
        let result = f(manager);
        let disabled: Vec<String> = manager
            .take_disabled_transitions()
            .into_iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        let needs_settle = enabled_fingerprint(manager) != before || !disabled.is_empty();
        (result, needs_settle.then(|| (enabled_ids(manager), disabled)))
    };
    if let Some((now, disabled)) = settle {
        settle_enabled_set(now, disabled);
    }
    Some(result)
}

/// Directory metadata for an enabled directory-backed mod (`ModSource::Directory`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnabledModDir {
    pub id: String,
    pub load_order: i32,
    pub dir: PathBuf,
}

/// Returns enabled mods that originated from an on-disk directory (`ModSource::Directory`), by `(load_order, id)`.
pub fn enabled_mod_dirs() -> Vec<EnabledModDir> {
    let mut dirs = with_manager(|manager| {
        manager
            .statuses()
            .into_iter()
            .filter(|status| status.enabled)
            .filter_map(|status| match status.source {
                d2_mod::ModSource::Directory(dir) => Some(EnabledModDir {
                    id: status.id.to_string(),
                    load_order: status.load_order,
                    dir,
                }),
                _ => None,
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    dirs.sort_by(|a, b| a.load_order.cmp(&b.load_order).then_with(|| a.id.cmp(&b.id)));
    dirs
}

/// Loads mods from `mods_dir` into a fresh isolated [`ModManager`] (useful for tooling and tests).
pub fn load_isolated(mods_dir: &Path) -> ModResult<ModManager> {
    let hooks = Arc::new(d2_mod::HookRegistry::new());
    let mut manager = ModManager::new(hooks);
    manager.set_asset_reader(Arc::new(GameFilesAssetReader));
    register_client_builtins(&mut manager);
    manager.discover_dir(mods_dir)?;
    manager.enable_all()?;
    Ok(manager)
}

/// Resolves a localization key through the process-wide `localization.resolve` hook.
///
/// Fast-paths immediately when no global hooks are registered.
#[inline]
pub fn resolve_localized(key: &str, locale: &str, default_text: Option<&str>) -> Option<String> {
    d2r_ui::assets::resolve_localized(key, locale, default_text)
}

/// Resolves a localization key through an explicit [`HookRegistry`]'s `localization.resolve` hooks.
#[inline]
pub fn resolve_localized_with(
    hooks: &HookRegistry,
    key: &str,
    locale: &str,
    default_text: Option<&str>,
) -> Option<String> {
    d2r_ui::assets::resolve_localized_with(hooks, key, locale, default_text)
}

/// Maps client [`crate::presentation::HoverQuality`] to classic item quality numeric codes (`1..=9`).
#[inline]
pub fn hover_quality_code(quality: Option<crate::presentation::HoverQuality>) -> u8 {
    use crate::presentation::HoverQuality;
    match quality {
        Some(HoverQuality::Inferior) => 1,
        Some(HoverQuality::Normal) => 2,
        Some(HoverQuality::Superior) => 3,
        Some(HoverQuality::Magic) => 4,
        Some(HoverQuality::Set) => 5,
        Some(HoverQuality::Rare) => 6,
        Some(HoverQuality::Unique) => 7,
        Some(HoverQuality::Crafted) => 8,
        Some(HoverQuality::Tempered) => 9,
        Some(HoverQuality::Other(v)) => v,
        None => 0,
    }
}

/// Runs process-wide `item.tooltip_build` hooks over assembled tooltip lines.
///
/// Zero-overhead fast path when no global hooks are registered.
#[inline]
pub fn apply_item_tooltip_hooks<'a>(
    item_code: &str,
    item_name: &str,
    quality: u8,
    lines: &mut Vec<TooltipLine<'a>>,
) {
    if !d2_mod::has_global_hooks() {
        return;
    }
    apply_item_tooltip_hooks_with(d2_mod::global_hooks(), item_code, item_name, quality, lines);
}

/// Runs `item.tooltip_build` hooks from an explicit [`HookRegistry`] over assembled tooltip lines.
///
/// Existing line tints are preserved by position; newly appended lines default to
/// [`TooltipTint::Default`] (and may embed inline `ÿc` colour codes).
pub fn apply_item_tooltip_hooks_with<'a>(
    hooks: &HookRegistry,
    item_code: &str,
    item_name: &str,
    quality: u8,
    lines: &mut Vec<TooltipLine<'a>>,
) {
    if !hooks.has_hooks(ItemTooltipBuild::ID) {
        return;
    }
    let orig_tints: Vec<TooltipTint> = lines.iter().map(|line| line.tint).collect();
    let mut payload = ItemTooltipBuildPayload {
        item_code: item_code.to_owned(),
        item_name: item_name.to_owned(),
        quality,
        lines: lines.iter().map(|line| line.text.to_string()).collect(),
    };
    let report = hooks.dispatch::<ItemTooltipBuild>(&mut payload);
    if !report.errors.is_empty() {
        record_dispatch_errors(&report);
    }
    if report.invoked == 0 {
        return;
    }
    *lines = payload
        .lines
        .into_iter()
        .enumerate()
        .map(|(idx, text)| {
            let tint = orig_tints.get(idx).copied().unwrap_or(TooltipTint::Default);
            TooltipLine::new(text, tint)
        })
        .collect();
}

/// Tracks world area transitions and per-frame ticks for `lifecycle.world_enter`,
/// `lifecycle.world_leave`, and `lifecycle.frame_tick`.
///
/// When no hooks are registered, [`on_frame_tick`] and [`on_world_snapshot`] short-circuit via a
/// single relaxed atomic check (`d2_mod::has_global_hooks()`) with zero locks or allocations.
#[derive(Debug)]
pub struct WorldLifecycleTracker {
    active_area: Option<u32>,
    frame_index: u64,
    last_tick: Option<Instant>,
    uses_global: bool,
}

impl Default for WorldLifecycleTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl WorldLifecycleTracker {
    /// Creates a tracker wired to the process-wide [`d2_mod::global_hooks`] registry.
    pub const fn new() -> Self {
        Self {
            active_area: None,
            frame_index: 0,
            last_tick: None,
            uses_global: true,
        }
    }

    /// Creates an isolated tracker for tests (never dispatches to `global_hooks()` on drop).
    pub const fn new_isolated() -> Self {
        Self {
            active_area: None,
            frame_index: 0,
            last_tick: None,
            uses_global: false,
        }
    }

    pub const fn active_area(&self) -> Option<u32> {
        self.active_area
    }

    pub const fn frame_index(&self) -> u64 {
        self.frame_index
    }

    /// Updates world area state from a presentation snapshot and fires `lifecycle.world_leave` /
    /// `lifecycle.world_enter` on transitions.
    #[inline]
    pub fn on_world_snapshot(&mut self, area_id: Option<u32>, act: u8, difficulty: u8) {
        if area_id == self.active_area {
            return;
        }
        if !d2_mod::has_global_hooks() {
            self.active_area = area_id;
            return;
        }
        self.on_world_snapshot_with(d2_mod::global_hooks(), area_id, act, difficulty);
    }

    /// Explicit-registry variant of [`Self::on_world_snapshot`].
    pub fn on_world_snapshot_with(
        &mut self,
        hooks: &HookRegistry,
        area_id: Option<u32>,
        act: u8,
        difficulty: u8,
    ) {
        if area_id == self.active_area {
            return;
        }
        if let Some(prev) = self.active_area {
            if hooks.has_hooks(LifecycleWorldLeave::ID) {
                let mut payload = LifecycleWorldLeavePayload { area_id: prev };
                let report = hooks.dispatch::<LifecycleWorldLeave>(&mut payload);
                if !report.errors.is_empty() {
                    record_dispatch_errors(&report);
                }
            }
        }
        self.active_area = area_id;
        if let Some(next) = area_id {
            if hooks.has_hooks(LifecycleWorldEnter::ID) {
                let mut payload = LifecycleWorldEnterPayload {
                    area_id: next,
                    act,
                    difficulty,
                };
                let report = hooks.dispatch::<LifecycleWorldEnter>(&mut payload);
                if !report.errors.is_empty() {
                    record_dispatch_errors(&report);
                }
            }
        }
    }

    /// Dispatches `lifecycle.frame_tick` once per presented frame when hooks are active.
    #[inline]
    pub fn on_frame_tick(&mut self, now: Instant) {
        let dt_seconds = self
            .last_tick
            .replace(now)
            .map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f32());
        self.frame_index = self.frame_index.wrapping_add(1);
        if !d2_mod::has_global_hooks() {
            return;
        }
        self.dispatch_frame_tick_with(d2_mod::global_hooks(), dt_seconds);
    }

    /// Explicit-registry variant of [`Self::on_frame_tick`].
    pub fn on_frame_tick_with(&mut self, hooks: &HookRegistry, now: Instant) {
        let dt_seconds = self
            .last_tick
            .replace(now)
            .map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f32());
        self.frame_index = self.frame_index.wrapping_add(1);
        self.dispatch_frame_tick_with(hooks, dt_seconds);
    }

    fn dispatch_frame_tick_with(&self, hooks: &HookRegistry, dt_seconds: f32) {
        if !hooks.has_hooks(LifecycleFrameTick::ID) {
            return;
        }
        let mut payload = LifecycleFrameTickPayload {
            frame_index: self.frame_index,
            dt_seconds,
        };
        let report = hooks.dispatch::<LifecycleFrameTick>(&mut payload);
        if !report.errors.is_empty() {
            record_dispatch_errors(&report);
        }
    }

    /// Fires `lifecycle.world_leave` if a world area is currently active and clears active state.
    pub fn on_world_leave(&mut self) {
        let Some(prev) = self.active_area.take() else {
            return;
        };
        if !d2_mod::has_global_hooks() {
            return;
        }
        let hooks = d2_mod::global_hooks();
        if hooks.has_hooks(LifecycleWorldLeave::ID) {
            let mut payload = LifecycleWorldLeavePayload { area_id: prev };
            let report = hooks.dispatch::<LifecycleWorldLeave>(&mut payload);
            if !report.errors.is_empty() {
                record_dispatch_errors(&report);
            }
        }
    }

    /// Explicit-registry variant of [`Self::on_world_leave`].
    pub fn on_world_leave_with(&mut self, hooks: &HookRegistry) {
        let Some(prev) = self.active_area.take() else {
            return;
        };
        if hooks.has_hooks(LifecycleWorldLeave::ID) {
            let mut payload = LifecycleWorldLeavePayload { area_id: prev };
            let report = hooks.dispatch::<LifecycleWorldLeave>(&mut payload);
            if !report.errors.is_empty() {
                record_dispatch_errors(&report);
            }
        }
    }
}

impl Drop for WorldLifecycleTracker {
    fn drop(&mut self) {
        if self.uses_global {
            self.on_world_leave();
        }
    }
}

/// Returns the currently enabled client mods formatted for the D2R `0xEA` mod handshake.
pub fn installed_mod_entries() -> Vec<d2_gs::d2r::ClientModEntry> {
    with_manager(|manager| crate::wire::mod_protocol::installed_client_mods(manager))
        .unwrap_or_default()
}

/// Installs `sender` on the active client [`ModManager`], if initialized.
pub fn install_net_sender(sender: Arc<dyn d2_mod::ModNetSender>) {
    let _ = with_manager(|manager| {
        manager.set_net_sender(sender);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_assets::mod_hooks::apply_asset_hooks_with;

    #[test]
    fn startup_flags_extract_mods_dir_and_no_mods_cleanly() {
        let mut args = vec![
            "realm".to_owned(),
            "--mods-dir".to_owned(),
            "C:/example/mods".to_owned(),
            "--server".to_owned(),
            "127.0.0.1".to_owned(),
        ];
        let cfg = take_startup_flags(&mut args).expect("parse flags");
        assert_eq!(cfg.dir, Some(PathBuf::from("C:/example/mods")));
        assert!(!cfg.disabled);
        assert_eq!(args, vec!["realm", "--server", "127.0.0.1"]);

        let mut args2 = vec![
            "--mods-dir=/opt/d2mods".to_owned(),
            "--no-mods".to_owned(),
            "--version".to_owned(),
        ];
        let cfg2 = take_startup_flags(&mut args2).expect("parse eq flags");
        assert_eq!(cfg2.dir, Some(PathBuf::from("/opt/d2mods")));
        assert!(cfg2.disabled);
        assert_eq!(cfg2.effective_dir(), None);
        assert_eq!(args2, vec!["--version"]);

        let mut missing = vec!["--mods-dir".to_owned()];
        assert!(take_startup_flags(&mut missing).is_err());

        let mut blank = vec!["--mods-dir".to_owned(), "   ".to_owned()];
        assert!(take_startup_flags(&mut blank).is_err());

        let mut blank_eq = vec!["--mods-dir=   ".to_owned()];
        assert!(take_startup_flags(&mut blank_eq).is_err());

        // Mod flags before or after `realm` leave ruleset switches intact for ruleset parsing.
        for (input, expected_dir, expected_disabled, expected_rest) in [
            (
                vec!["--d2r", "--mods-dir", "foo", "realm"],
                Some(PathBuf::from("foo")),
                false,
                vec!["--d2r", "realm"],
            ),
            (
                vec!["--d2r", "--no-mods", "realm"],
                None,
                true,
                vec!["--d2r", "realm"],
            ),
            (
                vec!["realm", "--d2r", "--mods-dir", "foo"],
                Some(PathBuf::from("foo")),
                false,
                vec!["realm", "--d2r"],
            ),
        ] {
            let mut argv: Vec<String> = input.iter().map(|s| (*s).to_owned()).collect();
            let parsed = take_startup_flags(&mut argv).expect("parse ordered flags");
            assert_eq!(parsed.dir, expected_dir, "{input:?}");
            assert_eq!(parsed.disabled, expected_disabled, "{input:?}");
            assert_eq!(argv, expected_rest, "{input:?}");
        }
    }

    #[test]
    fn missing_or_empty_mods_dir_is_zero_overhead_noop() {
        let missing = ModsStartupConfig {
            dir: Some(std::env::temp_dir().join("d2r_nonexistent_mods_dir_check")),
            disabled: false,
        };
        let loaded = initialize(&missing).expect("missing dir should be a no-op");
        assert!(loaded.is_empty());
    }

    #[test]
    fn server_mod_args_forward_only_when_explicit_or_active() {
        // Default unmodded config with no active mods passes zero extra flags.
        let default_cfg = ModsStartupConfig::default();
        assert_eq!(
            ServerModArgs::resolve(&default_cfg, None, false),
            ServerModArgs::None
        );
        let mut args = vec!["serve-control".to_owned()];
        ServerModArgs::None.push_cli_args(&mut args);
        assert_eq!(args, vec!["serve-control"]);

        // Explicit --no-mods forwards --no-mods even if a dir was also specified.
        let disabled_cfg = ModsStartupConfig {
            dir: Some(PathBuf::from("C:/D2Mods")),
            disabled: true,
        };
        let resolved_no_mods = ServerModArgs::resolve(
            &disabled_cfg,
            Some(Path::new("C:/EnvMods")),
            true,
        );
        assert_eq!(resolved_no_mods, ServerModArgs::NoMods);
        let mut no_mods_args = vec!["serve-control".to_owned()];
        resolved_no_mods.push_cli_args(&mut no_mods_args);
        assert_eq!(no_mods_args, vec!["serve-control", "--no-mods"]);

        // Explicit CLI --mods-dir takes precedence over env and forwards even with 0 active mods.
        let explicit_cfg = ModsStartupConfig {
            dir: Some(PathBuf::from("C:/CustomMods")),
            disabled: false,
        };
        let resolved_cli = ServerModArgs::resolve(
            &explicit_cfg,
            Some(Path::new("C:/EnvMods")),
            false,
        );
        assert_eq!(
            resolved_cli,
            ServerModArgs::ModsDir(PathBuf::from("C:/CustomMods"))
        );
        let mut cli_args = vec!["serve-control".to_owned()];
        resolved_cli.push_cli_args(&mut cli_args);
        assert_eq!(
            cli_args,
            vec!["serve-control", "--mods-dir", "C:/CustomMods"]
        );

        // Explicit D2R_MODS_DIR forwards --mods-dir.
        assert_eq!(
            ServerModArgs::resolve(&default_cfg, Some(Path::new("C:/EnvMods")), false),
            ServerModArgs::ModsDir(PathBuf::from("C:/EnvMods"))
        );

        // Default folder forwards --mods-dir when active mods are loaded.
        if let Some(expected_default) = default_cfg.effective_dir() {
            assert_eq!(
                ServerModArgs::resolve(&default_cfg, None, true),
                ServerModArgs::ModsDir(expected_default)
            );
        }
    }

    #[test]
    fn isolated_client_mod_loader_patches_weapons_table_through_assets() {
        let tmp = std::env::temp_dir().join(format!(
            "d2r_client_mod_test_{}",
            std::process::id()
        ));
        let mod_dir = tmp.join("hand-axe-boost");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&mod_dir).expect("create temp mod dir");

        let manifest = r#"
id = "hand-axe-boost"
name = "Hand Axe Boost"
version = "1.0.0"
load_order = 10

[[data_patches.tables]]
table = "weapons"
key_column = "code"
row_key = "hax"
column = "maxdam"
op = "add"
number = 4
"#;
        std::fs::write(mod_dir.join("mod.toml"), manifest).expect("write mod.toml");

        let mut manager = load_isolated(&tmp).expect("load isolated mods");
        assert_eq!(manager.enabled_mods().len(), 1);
        assert_eq!(manager.enabled_mods()[0].as_str(), "hand-axe-boost");

        let raw = b"name\tcode\tmindam\tmaxdam\r\nHand Axe\thax\t3\t6\r\n".to_vec();
        let (patched, modified) =
            apply_asset_hooks_with(manager.hooks(), "data/global/excel/weapons.txt", raw);
        assert!(modified);
        let text = String::from_utf8(patched).expect("utf8");
        assert!(text.contains("Hand Axe\thax\t3\t10"), "got: {text}");

        let removed = manager
            .disable_mod("hand-axe-boost")
            .expect("disable mod");
        assert_eq!(removed, 1);
        assert!(!manager.hooks().has_any_hooks());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn startup_mounts_enabled_mod_asset_overlays_onto_game_files() {
        let files = d2r_assets::gamefiles::require();
        let tmp = std::env::temp_dir().join(format!("d2r_client_overlay_mount_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let mods = tmp.join("mods");
        let overlay = mods.join("overlay-mod/files");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(overlay.join("Fresh.TXT"), b"overlay bytes").unwrap();
        std::fs::write(
            mods.join("overlay-mod/mod.toml"),
            "id = \"overlay-mod\"\nname = \"Overlay\"\nversion = \"1.0.0\"\n\n[[asset_overlays]]\ndir = \"files\"\nvirtual_prefix = \"data/overlay_startup_probe\"\n",
        )
        .unwrap();
        let path = "data/overlay_startup_probe/fresh.txt";
        assert!(!files.contains(path));

        let mut manager = ModManager::new(Arc::new(d2_mod::HookRegistry::new()));
        let (found, enabled, errors) =
            discover_and_enable_resilient(&mut manager, &mods, &crate::mods_ui::PersistedModsState::default()).unwrap();
        assert_eq!((found, enabled.len(), errors.len()), (1, 1, 0), "{errors:?}");
        mount_asset_overlays(&manager).unwrap();

        assert!(files.contains(path));
        assert_eq!(files.read(path).unwrap(), b"overlay bytes");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // -----------------------------------------------------------------------
    // Minimal pure-Rust Core Wasm encoder for real `wasmi` client hook tests
    // -----------------------------------------------------------------------

    fn wasm_uleb(out: &mut Vec<u8>, mut val: u32) {
        loop {
            let mut byte = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if val == 0 {
                break;
            }
        }
    }

    fn wasm_sleb_i32(out: &mut Vec<u8>, mut val: i32) {
        loop {
            let byte = (val & 0x7F) as u8;
            val >>= 7;
            let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
            out.push(if done { byte } else { byte | 0x80 });
            if done {
                break;
            }
        }
    }

    fn wasm_sleb_i64(out: &mut Vec<u8>, mut val: i64) {
        loop {
            let byte = (val & 0x7F) as u8;
            val >>= 7;
            let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
            out.push(if done { byte } else { byte | 0x80 });
            if done {
                break;
            }
        }
    }

    fn wasm_name(out: &mut Vec<u8>, s: &str) {
        wasm_uleb(out, s.len() as u32);
        out.extend_from_slice(s.as_bytes());
    }

    fn wasm_section(module: &mut Vec<u8>, id: u8, payload: &[u8]) {
        module.push(id);
        wasm_uleb(module, payload.len() as u32);
        module.extend_from_slice(payload);
    }

    fn wasm_func_type(params: &[u8], results: &[u8]) -> Vec<u8> {
        let mut b = vec![0x60];
        wasm_uleb(&mut b, params.len() as u32);
        b.extend_from_slice(params);
        wasm_uleb(&mut b, results.len() as u32);
        b.extend_from_slice(results);
        b
    }

    fn wasm_code_body(locals: &[(u32, u8)], body: &[u8]) -> Vec<u8> {
        let mut inner = Vec::new();
        wasm_uleb(&mut inner, locals.len() as u32);
        for &(count, ty) in locals {
            wasm_uleb(&mut inner, count);
            inner.push(ty);
        }
        inner.extend_from_slice(body);
        inner.push(0x0B);
        let mut out = Vec::new();
        wasm_uleb(&mut out, inner.len() as u32);
        out.extend_from_slice(&inner);
        out
    }

    /// Builds a real Core Wasm module that registers on `hook_name` and replaces the first
    /// occurrence of `needle` with `replacement` in the JSON payload.
    fn build_wasm_replacer(
        hook_name: &str,
        phase: i32,
        priority: i32,
        needle: &[u8],
        replacement: &[u8],
    ) -> Vec<u8> {
        const I32: u8 = 0x7F;
        const I64: u8 = 0x7E;
        let hook_bytes = hook_name.as_bytes();
        let off_hook: i32 = 0;
        let off_needle: i32 = 256;
        let off_repl: i32 = 512;
        let n_len = needle.len() as i32;
        let r_len = replacement.len() as i32;
        let delta = r_len - n_len;

        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 4);
        sec.extend_from_slice(&wasm_func_type(&[I32; 5], &[I64]));
        sec.extend_from_slice(&wasm_func_type(&[I32], &[I32]));
        sec.extend_from_slice(&wasm_func_type(&[], &[]));
        sec.extend_from_slice(&wasm_func_type(&[I32; 3], &[I64]));
        wasm_section(&mut wasm, 1, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        wasm_name(&mut sec, "d2r_host");
        wasm_name(&mut sec, "register_hook");
        sec.push(0x00);
        wasm_uleb(&mut sec, 0);
        wasm_section(&mut wasm, 2, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 3);
        wasm_uleb(&mut sec, 1);
        wasm_uleb(&mut sec, 2);
        wasm_uleb(&mut sec, 3);
        wasm_section(&mut wasm, 3, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        sec.push(0x00);
        wasm_uleb(&mut sec, 4);
        wasm_section(&mut wasm, 5, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        sec.push(I32);
        sec.push(0x01);
        sec.push(0x41);
        wasm_sleb_i32(&mut sec, 4096);
        sec.push(0x0B);
        wasm_section(&mut wasm, 6, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 4);
        wasm_name(&mut sec, "memory");
        sec.push(0x02);
        wasm_uleb(&mut sec, 0);
        for (name, idx) in [("d2r_mod_alloc", 1u32), ("d2r_mod_init", 2), ("d2r_mod_invoke", 3)] {
            wasm_name(&mut sec, name);
            sec.push(0x00);
            wasm_uleb(&mut sec, idx);
        }
        wasm_section(&mut wasm, 7, &sec);

        let body_alloc = vec![0x23, 0x00, 0x21, 0x01, 0x20, 0x01, 0x20, 0x00, 0x6A, 0x24, 0x00, 0x20, 0x01];
        let code_alloc = wasm_code_body(&[(1, I32)], &body_alloc);

        let mut body_init = Vec::new();
        for v in [off_hook, hook_bytes.len() as i32, phase, priority, 1] {
            body_init.push(0x41);
            wasm_sleb_i32(&mut body_init, v);
        }
        body_init.extend_from_slice(&[0x10, 0x00, 0x1A]);
        let code_init = wasm_code_body(&[], &body_init);

        let mut b = Vec::new();
        b.push(0x41);
        wasm_sleb_i32(&mut b, -1);
        b.extend_from_slice(&[0x21, 0x04, 0x41, 0x00, 0x21, 0x03, 0x20, 0x02, 0x41]);
        wasm_sleb_i32(&mut b, n_len);
        b.extend_from_slice(&[0x6B, 0x21, 0x08]);

        b.extend_from_slice(&[0x02, 0x40, 0x03, 0x40]);
        b.extend_from_slice(&[0x20, 0x03, 0x20, 0x08, 0x4A, 0x0D, 0x01]);
        b.extend_from_slice(&[0x41, 0x01, 0x21, 0x0A, 0x41, 0x00, 0x21, 0x09]);
        b.extend_from_slice(&[0x02, 0x40, 0x03, 0x40]);
        b.extend_from_slice(&[0x20, 0x09, 0x41]);
        wasm_sleb_i32(&mut b, n_len);
        b.extend_from_slice(&[0x4E, 0x0D, 0x01]);
        b.extend_from_slice(&[0x20, 0x01, 0x20, 0x03, 0x6A, 0x20, 0x09, 0x6A, 0x2D, 0x00, 0x00]);
        b.push(0x41);
        wasm_sleb_i32(&mut b, off_needle);
        b.extend_from_slice(&[0x20, 0x09, 0x6A, 0x2D, 0x00, 0x00]);
        b.extend_from_slice(&[0x47, 0x04, 0x40, 0x41, 0x00, 0x21, 0x0A, 0x0C, 0x02, 0x0B]);
        b.extend_from_slice(&[0x20, 0x09, 0x41, 0x01, 0x6A, 0x21, 0x09, 0x0C, 0x00, 0x0B, 0x0B]);
        b.extend_from_slice(&[0x20, 0x0A, 0x04, 0x40, 0x20, 0x03, 0x21, 0x04, 0x0C, 0x02, 0x0B]);
        b.extend_from_slice(&[0x20, 0x03, 0x41, 0x01, 0x6A, 0x21, 0x03, 0x0C, 0x00, 0x0B, 0x0B]);

        b.extend_from_slice(&[0x20, 0x04, 0x41, 0x00, 0x48, 0x04, 0x40, 0x42, 0x00, 0x0F, 0x0B]);

        b.extend_from_slice(&[0x20, 0x02, 0x41]);
        wasm_sleb_i32(&mut b, delta);
        b.extend_from_slice(&[0x6A, 0x21, 0x06, 0x20, 0x06, 0x10, 0x01, 0x21, 0x05]);

        b.extend_from_slice(&[0x41, 0x00, 0x21, 0x07, 0x02, 0x40, 0x03, 0x40]);
        b.extend_from_slice(&[0x20, 0x07, 0x20, 0x04, 0x4E, 0x0D, 0x01]);
        b.extend_from_slice(&[0x20, 0x05, 0x20, 0x07, 0x6A, 0x20, 0x01, 0x20, 0x07, 0x6A, 0x2D, 0x00, 0x00, 0x3A, 0x00, 0x00]);
        b.extend_from_slice(&[0x20, 0x07, 0x41, 0x01, 0x6A, 0x21, 0x07, 0x0C, 0x00, 0x0B, 0x0B]);

        b.extend_from_slice(&[0x41, 0x00, 0x21, 0x07, 0x02, 0x40, 0x03, 0x40]);
        b.extend_from_slice(&[0x20, 0x07, 0x41]);
        wasm_sleb_i32(&mut b, r_len);
        b.extend_from_slice(&[0x4E, 0x0D, 0x01]);
        b.extend_from_slice(&[0x20, 0x05, 0x20, 0x04, 0x6A, 0x20, 0x07, 0x6A]);
        b.push(0x41);
        wasm_sleb_i32(&mut b, off_repl);
        b.extend_from_slice(&[0x20, 0x07, 0x6A, 0x2D, 0x00, 0x00, 0x3A, 0x00, 0x00]);
        b.extend_from_slice(&[0x20, 0x07, 0x41, 0x01, 0x6A, 0x21, 0x07, 0x0C, 0x00, 0x0B, 0x0B]);

        b.extend_from_slice(&[0x20, 0x04, 0x41]);
        wasm_sleb_i32(&mut b, n_len);
        b.extend_from_slice(&[0x6A, 0x21, 0x07, 0x02, 0x40, 0x03, 0x40]);
        b.extend_from_slice(&[0x20, 0x07, 0x20, 0x02, 0x4E, 0x0D, 0x01]);
        b.extend_from_slice(&[0x20, 0x05, 0x20, 0x07, 0x6A, 0x41]);
        wasm_sleb_i32(&mut b, delta);
        b.extend_from_slice(&[0x6A, 0x20, 0x01, 0x20, 0x07, 0x6A, 0x2D, 0x00, 0x00, 0x3A, 0x00, 0x00]);
        b.extend_from_slice(&[0x20, 0x07, 0x41, 0x01, 0x6A, 0x21, 0x07, 0x0C, 0x00, 0x0B, 0x0B]);

        b.extend_from_slice(&[0x20, 0x05, 0xAD, 0x42]);
        wasm_sleb_i64(&mut b, 32);
        b.extend_from_slice(&[0x86, 0x20, 0x06, 0xAD, 0x84]);
        let code_invoke = wasm_code_body(&[(8, I32)], &b);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 3);
        sec.extend_from_slice(&code_alloc);
        sec.extend_from_slice(&code_init);
        sec.extend_from_slice(&code_invoke);
        wasm_section(&mut wasm, 10, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 3);
        for (off, bytes) in [(off_hook, hook_bytes), (off_needle, needle), (off_repl, replacement)] {
            sec.push(0x00);
            sec.push(0x41);
            wasm_sleb_i32(&mut sec, off);
            sec.push(0x0B);
            wasm_uleb(&mut sec, bytes.len() as u32);
            sec.extend_from_slice(bytes);
        }
        wasm_section(&mut wasm, 11, &sec);

        wasm
    }

    /// Builds a real Core Wasm module that logs every payload received on `hook_name`.
    fn build_wasm_logger(hook_name: &str, phase: i32, priority: i32) -> Vec<u8> {
        const I32: u8 = 0x7F;
        const I64: u8 = 0x7E;
        let hook_bytes = hook_name.as_bytes();
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 5);
        sec.extend_from_slice(&wasm_func_type(&[I32; 5], &[I64])); // 0 register_hook
        sec.extend_from_slice(&wasm_func_type(&[I32; 3], &[])); // 1 log
        sec.extend_from_slice(&wasm_func_type(&[I32], &[I32])); // 2 alloc
        sec.extend_from_slice(&wasm_func_type(&[], &[])); // 3 init
        sec.extend_from_slice(&wasm_func_type(&[I32; 3], &[I64])); // 4 invoke
        wasm_section(&mut wasm, 1, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 2);
        for (name, ty) in [("register_hook", 0u32), ("log", 1)] {
            wasm_name(&mut sec, "d2r_host");
            wasm_name(&mut sec, name);
            sec.push(0x00);
            wasm_uleb(&mut sec, ty);
        }
        wasm_section(&mut wasm, 2, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 3);
        wasm_uleb(&mut sec, 2);
        wasm_uleb(&mut sec, 3);
        wasm_uleb(&mut sec, 4);
        wasm_section(&mut wasm, 3, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        sec.push(0x00);
        wasm_uleb(&mut sec, 2);
        wasm_section(&mut wasm, 5, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 4);
        wasm_name(&mut sec, "memory");
        sec.push(0x02);
        wasm_uleb(&mut sec, 0);
        for (name, idx) in [("d2r_mod_alloc", 2u32), ("d2r_mod_init", 3), ("d2r_mod_invoke", 4)] {
            wasm_name(&mut sec, name);
            sec.push(0x00);
            wasm_uleb(&mut sec, idx);
        }
        wasm_section(&mut wasm, 7, &sec);

        let mut body_alloc = vec![0x41];
        wasm_sleb_i32(&mut body_alloc, 1024);
        let code_alloc = wasm_code_body(&[], &body_alloc);

        let mut body_init = Vec::new();
        for v in [0i32, hook_bytes.len() as i32, phase, priority, 1] {
            body_init.push(0x41);
            wasm_sleb_i32(&mut body_init, v);
        }
        body_init.extend_from_slice(&[0x10, 0x00, 0x1A]);
        let code_init = wasm_code_body(&[], &body_init);

        // invoke(cb=0, ptr=1, len=2): log(2, ptr, len); return 0
        let code_invoke = wasm_code_body(&[], &[0x41, 0x02, 0x20, 0x01, 0x20, 0x02, 0x10, 0x01, 0x42, 0x00]);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 3);
        sec.extend_from_slice(&code_alloc);
        sec.extend_from_slice(&code_init);
        sec.extend_from_slice(&code_invoke);
        wasm_section(&mut wasm, 10, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        sec.push(0x00);
        sec.push(0x41);
        wasm_sleb_i32(&mut sec, 0);
        sec.push(0x0B);
        wasm_uleb(&mut sec, hook_bytes.len() as u32);
        sec.extend_from_slice(hook_bytes);
        wasm_section(&mut wasm, 11, &sec);

        wasm
    }

    #[derive(Default)]
    struct TestLogger {
        messages: Mutex<Vec<(String, String)>>,
    }

    impl d2_mod::ModLogger for TestLogger {
        fn log(&self, plugin_id: &str, _level: d2_mod::LogLevel, message: &str) {
            self.messages
                .lock()
                .unwrap()
                .push((plugin_id.to_owned(), message.to_owned()));
        }
    }

    #[test]
    fn localization_resolve_client_strings_rust_and_wasm_with_teardown() {
        use d2_mod::{
            HookFlow, LocalizationResolve, ModContext, ModPlugin, Phase, PluginMetadata,
            WasmLimits, WasmPlugin,
        };

        struct RustLocPlugin;
        impl ModPlugin for RustLocPlugin {
            fn metadata(&self) -> PluginMetadata {
                PluginMetadata::new("rust-loc", "Rust Loc", "1.0.0")
            }
            fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
                ctx.register_hook::<LocalizationResolve, _>(Phase::After, 0, |p| {
                    if p.key == "sysmsg3" {
                        if let Some(t) = p.text.as_mut() {
                            t.push_str(" [Rust]");
                        }
                    }
                    HookFlow::Continue
                });
                Ok(())
            }
        }

        let strings = crate::wire::strings::table(&[(3641, "sysmsg3", "%s joined")]);
        let hooks = Arc::new(HookRegistry::new());
        // Zero-overhead unmodded lookup
        assert_eq!(strings.resolve_key_with(&hooks, "sysmsg3").as_deref(), Some("%s joined"));

        let mut manager = ModManager::new(Arc::clone(&hooks));
        let wasm = build_wasm_replacer(
            "localization.resolve",
            1, // Replace
            0,
            br#""%s joined""#,
            br#""%s entered""#,
        );
        manager
            .register_plugin(Box::new(WasmPlugin::from_bytes(
                PluginMetadata::new("wasm-loc", "Wasm Loc", "1.0.0"),
                wasm,
                WasmLimits::default(),
            )))
            .unwrap();
        manager.register_plugin(Box::new(RustLocPlugin)).unwrap();
        manager.enable_all().unwrap();

        assert_eq!(
            strings.resolve_key_with(&hooks, "sysmsg3").as_deref(),
            Some("%s entered [Rust]")
        );

        manager.disable_all();
        assert!(!hooks.has_any_hooks());
        assert_eq!(strings.resolve_key_with(&hooks, "sysmsg3").as_deref(), Some("%s joined"));
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn loot_evaluate_rust_and_wasm_compose_with_existing_filter_and_teardown() {
        use std::collections::{BTreeMap, BTreeSet};

        use d2_items::items::{ItemAction, ItemMode};
        use d2_mod::{
            HookFlow, LootEvaluate, ModContext, ModPlugin, Phase, PluginMetadata, WasmLimits,
            WasmPlugin,
        };

        use crate::ground_pick::{GroundAmount, GroundItemView, GroundKey};
        use crate::loot::{self, Facts, Runtime};

        struct RustLootPlugin;
        impl ModPlugin for RustLootPlugin {
            fn metadata(&self) -> PluginMetadata {
                PluginMetadata::new("rust-loot", "Rust Loot", "1.0.0")
            }
            fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
                ctx.register_hook::<LootEvaluate, _>(Phase::After, 0, |p| {
                    if p.item_code == "uit" && p.sockets == Some(4) {
                        p.visible = true;
                        p.glow = true;
                        p.highlight_color = Some("gold".to_owned());
                        p.label = Some("4os Monarch [Mod]".to_owned());
                        p.sound_cue = Some("item_rune".to_owned());
                        p.alert = Some("Mod found 4os Monarch!".to_owned());
                    }
                    HookFlow::Continue
                });
                Ok(())
            }
        }

        let mut rt = Runtime::default();
        rt.settings.advanced_enabled = true;
        rt.settings.advanced = loot::advanced::Script::parse(
            br#"{"rules":[{"when":{"code":"uit"},"show":false}]}"#,
        )
        .unwrap();

        let key = GroundKey { id: 77, spawn: 1 };
        let drop = GroundItemView {
            key,
            arrival: 1,
            subtile: [5000, 5000],
            depth: 100.0,
            code: Some("uit".into()),
            label: Some("Monarch".into()),
            art: None,
            hover: Default::default(),
            action: ItemAction::AddToGround,
            mode: Some(ItemMode::Dropping),
            held_drop: false,
            refusal_replay: false,
            table: None,
            amount: GroundAmount::None,
            size: Some([2, 4]),
            quality: None,
            quality_row: None,
        };
        let facts = BTreeMap::from([(
            key,
            Facts {
                code: "uit".into(),
                name: "Monarch".into(),
                rarity: Some("normal".into()),
                sockets: Some(4),
                level: Some(85),
                ..Default::default()
            },
        )]);

        let hooks = Arc::new(HookRegistry::new());
        let now = Instant::now();

        // Unmodded: existing JSON filter hides Monarch.
        rt.update_with_hooks(std::slice::from_ref(&drop), Some(&facts), now, Some(&hooks));
        assert!(!rt.visible(key));
        assert_eq!(rt.glowing().count(), 0);

        // Enable both a Wasm plugin (flips visible false->true in Before) and Rust plugin (After).
        let mut manager = ModManager::new(Arc::clone(&hooks));
        let wasm_loot = build_wasm_replacer(
            "loot.evaluate",
            0, // Phase::Before
            0,
            br#""visible":false"#,
            br#""visible":true"#,
        );
        manager
            .register_plugin(Box::new(WasmPlugin::from_bytes(
                PluginMetadata::new("wasm-loot", "Wasm Loot", "1.0.0"),
                wasm_loot,
                WasmLimits::default(),
            )))
            .unwrap();
        manager.register_plugin(Box::new(RustLootPlugin)).unwrap();
        manager.enable_all().unwrap();

        // Fresh drop with hooks active: Wasm + Rust override visibility, glow, label, color, sound, alert.
        rt.reset();
        rt.update_with_hooks(std::slice::from_ref(&drop), Some(&facts), now, Some(&hooks));
        assert!(rt.visible(key));
        assert_eq!(rt.name(key), Some("\u{ff}c44os Monarch [Mod]"));
        assert_eq!(rt.glowing().collect::<Vec<_>>(), vec![key]);
        assert_eq!(rt.take_glow_arrivals(), vec![key]);
        assert_eq!(rt.take_sounds(), vec!["item_rune"]);
        assert_eq!(rt.alerts().collect::<Vec<_>>(), vec!["Mod found 4os Monarch!"]);

        // Disable mods: cached decisions automatically invalidate and revert to JSON filter hide!
        manager.disable_all();
        assert!(!hooks.has_any_hooks());
        rt.update_with_hooks(std::slice::from_ref(&drop), Some(&facts), now, Some(&hooks));
        assert!(!rt.visible(key));
        assert_eq!(rt.glowing().count(), 0);
    }

    #[test]
    fn item_tooltip_build_rust_and_wasm_modify_and_preserve_tints() {
        use d2_mod::{
            HookFlow, ModContext, ModPlugin, Phase, PluginMetadata, WasmLimits, WasmPlugin,
        };

        struct RustTooltipPlugin;
        impl ModPlugin for RustTooltipPlugin {
            fn metadata(&self) -> PluginMetadata {
                PluginMetadata::new("rust-tooltip", "Rust Tooltip", "1.0.0")
            }
            fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
                ctx.register_hook::<ItemTooltipBuild, _>(Phase::After, 0, |p| {
                    if p.item_code == "hax" {
                        p.lines.push("ÿc4[Item Tier: Normal]".to_owned());
                    }
                    HookFlow::Continue
                });
                Ok(())
            }
        }

        let hooks = Arc::new(HookRegistry::new());
        let base_lines = vec![
            TooltipLine::new("Hand Axe", TooltipTint::Unique),
            TooltipLine::new("One-Hand Damage: 3 to 6", TooltipTint::Default),
        ];

        // Zero-hook bypass leaves lines untouched.
        let mut untouched = base_lines.clone();
        apply_item_tooltip_hooks_with(&hooks, "hax", "Hand Axe", 7, &mut untouched);
        assert_eq!(untouched, base_lines);

        let mut manager = ModManager::new(Arc::clone(&hooks));
        let wasm_tip = build_wasm_replacer(
            "item.tooltip_build",
            1, // Replace
            0,
            br#""One-Hand Damage: 3 to 6""#,
            br#""One-Hand Damage: 9 to 18""#,
        );
        manager
            .register_plugin(Box::new(WasmPlugin::from_bytes(
                PluginMetadata::new("wasm-tooltip", "Wasm Tooltip", "1.0.0"),
                wasm_tip,
                WasmLimits::default(),
            )))
            .unwrap();
        manager.register_plugin(Box::new(RustTooltipPlugin)).unwrap();
        manager.enable_all().unwrap();

        let mut modded = base_lines.clone();
        apply_item_tooltip_hooks_with(&hooks, "hax", "Hand Axe", 7, &mut modded);
        assert_eq!(modded.len(), 3);
        assert_eq!(modded[0], TooltipLine::new("Hand Axe", TooltipTint::Unique));
        assert_eq!(
            modded[1],
            TooltipLine::new("One-Hand Damage: 9 to 18", TooltipTint::Default)
        );
        assert_eq!(
            modded[2],
            TooltipLine::new("ÿc4[Item Tier: Normal]", TooltipTint::Default)
        );

        manager.disable_all();
        assert!(!hooks.has_any_hooks());
        let mut after_disable = base_lines.clone();
        apply_item_tooltip_hooks_with(&hooks, "hax", "Hand Axe", 7, &mut after_disable);
        assert_eq!(after_disable, base_lines);
    }

    #[test]
    fn lifecycle_world_enter_leave_and_frame_tick_rust_and_wasm() {
        use std::time::Duration;

        use d2_mod::{
            HookFlow, ModContext, ModPlugin, Phase, PluginMetadata, WasmLimits, WasmPlugin,
        };

        let events = Arc::new(Mutex::new(Vec::<String>::new()));

        struct RustLifecyclePlugin {
            events: Arc<Mutex<Vec<String>>>,
        }
        impl ModPlugin for RustLifecyclePlugin {
            fn metadata(&self) -> PluginMetadata {
                PluginMetadata::new("rust-lifecycle", "Rust Lifecycle", "1.0.0")
            }
            fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
                let e1 = Arc::clone(&self.events);
                ctx.register_hook::<LifecycleWorldEnter, _>(Phase::After, 0, move |p| {
                    e1.lock()
                        .unwrap()
                        .push(format!("enter:{}:{}:{}", p.area_id, p.act, p.difficulty));
                    HookFlow::Continue
                });
                let e2 = Arc::clone(&self.events);
                ctx.register_hook::<LifecycleWorldLeave, _>(Phase::After, 0, move |p| {
                    e2.lock().unwrap().push(format!("leave:{}", p.area_id));
                    HookFlow::Continue
                });
                let e3 = Arc::clone(&self.events);
                ctx.register_hook::<LifecycleFrameTick, _>(Phase::After, 0, move |p| {
                    e3.lock()
                        .unwrap()
                        .push(format!("tick:{}:{:.3}", p.frame_index, p.dt_seconds));
                    HookFlow::Continue
                });
                Ok(())
            }
        }

        let hooks = Arc::new(HookRegistry::new());
        let logger = Arc::new(TestLogger::default());
        let mut tracker = WorldLifecycleTracker::new_isolated();
        let t0 = Instant::now();

        // Zero-hook bypass still advances tracker state without invoking callbacks.
        tracker.on_frame_tick_with(&hooks, t0);
        assert_eq!(tracker.frame_index(), 1);
        assert!(events.lock().unwrap().is_empty());

        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager.set_logger(logger.clone());
        manager
            .register_plugin(Box::new(RustLifecyclePlugin {
                events: Arc::clone(&events),
            }))
            .unwrap();
        manager
            .register_plugin(Box::new(WasmPlugin::from_bytes(
                PluginMetadata::new("wasm-enter-log", "Wasm Enter Log", "1.0.0"),
                build_wasm_logger("lifecycle.world_enter", 0, 0),
                WasmLimits::default(),
            )))
            .unwrap();
        manager
            .register_plugin(Box::new(WasmPlugin::from_bytes(
                PluginMetadata::new("wasm-leave-log", "Wasm Leave Log", "1.0.0"),
                build_wasm_logger("lifecycle.world_leave", 0, 0),
                WasmLimits::default(),
            )))
            .unwrap();
        manager
            .register_plugin(Box::new(WasmPlugin::from_bytes(
                PluginMetadata::new("wasm-tick-log", "Wasm Tick Log", "1.0.0"),
                build_wasm_logger("lifecycle.frame_tick", 0, 0),
                WasmLimits::default(),
            )))
            .unwrap();
        manager.enable_all().unwrap();

        // Enter Rogue Encampment (area 1, act 0, Hell=2), same area is no-op, tick, transition to Blood Moor (area 2), leave.
        tracker.on_world_snapshot_with(&hooks, Some(1), 0, 2);
        tracker.on_world_snapshot_with(&hooks, Some(1), 0, 2);
        tracker.on_frame_tick_with(&hooks, t0 + Duration::from_millis(16));
        tracker.on_world_snapshot_with(&hooks, Some(2), 0, 2);
        tracker.on_world_leave_with(&hooks);

        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "enter:1:0:2",
                "tick:2:0.016",
                "leave:1",
                "enter:2:0:2",
                "leave:2",
            ]
        );
        {
            let wasm_logs = logger.messages.lock().unwrap();
            assert!(
                wasm_logs
                    .iter()
                    .any(|(id, msg)| id == "wasm-enter-log" && msg.contains(r#""area_id":1"#)),
                "wasm enter log missing: {wasm_logs:?}"
            );
            assert!(
                wasm_logs
                    .iter()
                    .any(|(id, msg)| id == "wasm-leave-log" && msg.contains(r#""area_id":2"#)),
                "wasm leave log missing: {wasm_logs:?}"
            );
            assert!(
                wasm_logs
                    .iter()
                    .any(|(id, msg)| id == "wasm-tick-log" && msg.contains(r#""frame_index":2"#)),
                "wasm tick log missing: {wasm_logs:?}"
            );
        }

        manager.disable_all();
        assert!(!hooks.has_any_hooks());
        events.lock().unwrap().clear();
        tracker.on_world_snapshot_with(&hooks, Some(40), 1, 2);
        tracker.on_frame_tick_with(&hooks, t0 + Duration::from_millis(32));
        tracker.on_world_leave_with(&hooks);
        assert!(events.lock().unwrap().is_empty());
    }

    /// Builds a real Core Wasm module whose `d2r_mod_init` traps (`unreachable`) or loops until fuel exhaustion.
    fn build_wasm_trapping_init(infinite_loop: bool) -> Vec<u8> {
        const I32: u8 = 0x7F;
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 2);
        sec.extend_from_slice(&wasm_func_type(&[I32], &[I32])); // 0 alloc
        sec.extend_from_slice(&wasm_func_type(&[], &[])); // 1 init
        wasm_section(&mut wasm, 1, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 2);
        wasm_uleb(&mut sec, 0);
        wasm_uleb(&mut sec, 1);
        wasm_section(&mut wasm, 3, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        sec.push(0x00);
        wasm_uleb(&mut sec, 1);
        wasm_section(&mut wasm, 5, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 3);
        wasm_name(&mut sec, "memory");
        sec.push(0x02);
        wasm_uleb(&mut sec, 0);
        for (name, idx) in [("d2r_mod_alloc", 0u32), ("d2r_mod_init", 1)] {
            wasm_name(&mut sec, name);
            sec.push(0x00);
            wasm_uleb(&mut sec, idx);
        }
        wasm_section(&mut wasm, 7, &sec);

        let code_alloc = wasm_code_body(&[], &[0x41, 0x00]);
        let init_body: &[u8] = if infinite_loop {
            &[0x03, 0x40, 0x0C, 0x00, 0x0B] // loop { br 0 }
        } else {
            &[0x00] // unreachable trap
        };
        let code_init = wasm_code_body(&[], init_body);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 2);
        sec.extend_from_slice(&code_alloc);
        sec.extend_from_slice(&code_init);
        wasm_section(&mut wasm, 10, &sec);

        wasm
    }

    /// Builds a real Core Wasm module that registers on `hook_name` and exhausts fuel inside `d2r_mod_invoke`.
    fn build_wasm_fuel_exhaust_invoke(hook_name: &str) -> Vec<u8> {
        const I32: u8 = 0x7F;
        const I64: u8 = 0x7E;
        let hook_bytes = hook_name.as_bytes();
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 4);
        sec.extend_from_slice(&wasm_func_type(&[I32; 5], &[I64])); // 0 register_hook
        sec.extend_from_slice(&wasm_func_type(&[I32], &[I32])); // 1 alloc
        sec.extend_from_slice(&wasm_func_type(&[], &[])); // 2 init
        sec.extend_from_slice(&wasm_func_type(&[I32; 3], &[I64])); // 3 invoke
        wasm_section(&mut wasm, 1, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        wasm_name(&mut sec, "d2r_host");
        wasm_name(&mut sec, "register_hook");
        sec.push(0x00);
        wasm_uleb(&mut sec, 0);
        wasm_section(&mut wasm, 2, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 3);
        wasm_uleb(&mut sec, 1);
        wasm_uleb(&mut sec, 2);
        wasm_uleb(&mut sec, 3);
        wasm_section(&mut wasm, 3, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        sec.push(0x00);
        wasm_uleb(&mut sec, 1);
        wasm_section(&mut wasm, 5, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 4);
        wasm_name(&mut sec, "memory");
        sec.push(0x02);
        wasm_uleb(&mut sec, 0);
        for (name, idx) in [("d2r_mod_alloc", 1u32), ("d2r_mod_init", 2), ("d2r_mod_invoke", 3)] {
            wasm_name(&mut sec, name);
            sec.push(0x00);
            wasm_uleb(&mut sec, idx);
        }
        wasm_section(&mut wasm, 7, &sec);

        let mut body_alloc = vec![0x41];
        wasm_sleb_i32(&mut body_alloc, 512);
        let code_alloc = wasm_code_body(&[], &body_alloc);

        let mut body_init = Vec::new();
        for v in [0i32, hook_bytes.len() as i32, 0, 0, 1] {
            body_init.push(0x41);
            wasm_sleb_i32(&mut body_init, v);
        }
        body_init.extend_from_slice(&[0x10, 0x00, 0x1A]);
        let code_init = wasm_code_body(&[], &body_init);

        // invoke: loop { br 0 } followed by i64.const 0
        let code_invoke = wasm_code_body(&[], &[0x03, 0x40, 0x0C, 0x00, 0x0B, 0x42, 0x00]);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 3);
        sec.extend_from_slice(&code_alloc);
        sec.extend_from_slice(&code_init);
        sec.extend_from_slice(&code_invoke);
        wasm_section(&mut wasm, 10, &sec);

        let mut sec = Vec::new();
        wasm_uleb(&mut sec, 1);
        sec.push(0x00);
        sec.push(0x41);
        wasm_sleb_i32(&mut sec, 0);
        sec.push(0x0B);
        wasm_uleb(&mut sec, hook_bytes.len() as u32);
        sec.extend_from_slice(hook_bytes);
        wasm_section(&mut wasm, 11, &sec);

        wasm
    }

    #[test]
    fn resilient_discovery_isolates_wasm_init_traps_and_applies_persisted_load_order() {
        let tmp = std::env::temp_dir().join(format!(
            "d2r_client_resilient_mod_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("mod-alpha")).unwrap();
        std::fs::create_dir_all(tmp.join("mod-beta")).unwrap();
        std::fs::create_dir_all(tmp.join("mod-wasm-trap")).unwrap();
        std::fs::create_dir_all(tmp.join("mod-wasm-oof")).unwrap();

        std::fs::write(
            tmp.join("mod-alpha/mod.toml"),
            r#"
id = "mod-alpha"
name = "Alpha"
load_order = 10

[[data_patches.tables]]
table = "weapons"
key_column = "code"
row_key = "hax"
column = "maxdam"
op = "set"
value = "10"
"#,
        )
        .unwrap();

        std::fs::write(
            tmp.join("mod-beta/mod.toml"),
            r#"
id = "mod-beta"
name = "Beta"
load_order = 20

[[data_patches.tables]]
table = "weapons"
key_column = "code"
row_key = "hax"
column = "maxdam"
op = "set"
value = "25"
"#,
        )
        .unwrap();

        std::fs::write(
            tmp.join("mod-wasm-trap/mod.toml"),
            "id = \"mod-wasm-trap\"\nname = \"Trap\"\nload_order = 5\nwasm_module = \"trap.wasm\"\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("mod-wasm-trap/trap.wasm"),
            build_wasm_trapping_init(false),
        )
        .unwrap();

        std::fs::write(
            tmp.join("mod-wasm-oof/mod.toml"),
            "id = \"mod-wasm-oof\"\nname = \"OOF\"\nload_order = 6\nwasm_module = \"oof.wasm\"\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("mod-wasm-oof/oof.wasm"),
            build_wasm_trapping_init(true),
        )
        .unwrap();

        // Persist reversed load order: beta (#5) runs before alpha (#50), so alpha wins!
        let mut persisted = crate::mods_ui::PersistedModsState::default();
        persisted.load_order.insert("mod-beta".to_owned(), 5);
        persisted.load_order.insert("mod-alpha".to_owned(), 50);

        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager.set_wasm_limits(d2_mod::WasmLimits {
            init_fuel: 5_000,
            ..d2_mod::WasmLimits::default()
        });

        let (discovered, enabled, errors) =
            discover_and_enable_resilient(&mut manager, &tmp, &persisted).unwrap();
        assert_eq!(discovered, 4);
        assert_eq!(
            enabled.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            vec!["mod-beta", "mod-alpha"]
        );
        assert!(
            errors
                .iter()
                .any(|(id, msg)| id == "mod-wasm-trap" && msg.contains("trapped")),
            "expected init trap error, got {errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|(id, msg)| id == "mod-wasm-oof" && msg.to_ascii_lowercase().contains("fuel")),
            "expected init fuel error, got {errors:?}"
        );

        let raw = b"name\tcode\tmaxdam\r\nHand Axe\thax\t6\r\n".to_vec();
        let (patched, modified) =
            apply_asset_hooks_with(manager.hooks(), "data/global/excel/weapons.txt", raw);
        assert!(modified);
        let text = String::from_utf8(patched).unwrap();
        assert!(text.contains("Hand Axe\thax\t10"), "expected alpha (order 50) to win over beta (order 5): {text}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn mods_dir(name: &str, mods: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("d2r-mods-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (folder, toml) in mods {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            std::fs::write(dir.join(folder).join("mod.toml"), toml).unwrap();
        }
        dir
    }

    #[test]
    fn of_two_mods_with_one_id_only_the_first_is_there() {
        let manifest = |id: &str, prompt: &str| {
            format!("id = \"{id}\"\nname = \"{prompt}\"\n[[clanker.prompts]]\nid = \"p\"\ntitle = \"{prompt}\"\ntext = \"{prompt}\"\n")
        };
        let texts = [
            ("a", manifest("kill.counter", "one")), ("b", manifest("kill.counter", "two")), ("c", manifest("Kill-Counter", "three")),
            ("d", manifest("killcounter", "four")), ("e", manifest("Clanker", "five")), ("f", manifest("theorycrafter", "six")),
            ("g", manifest("theorycrafter", "seven")), ("h", manifest("DevTools", "eight")),
        ];
        let dir = mods_dir("doubles", &texts.each_ref().map(|(folder, toml)| (*folder, toml.as_str())));
        let mut errors = Vec::new();
        let found = gather(Some(&dir), &Default::default(), &mut errors).unwrap();
        let ids: Vec<_> = found.iter().map(|f| f.manifest.id.as_str()).collect();
        assert_eq!(ids, ["kill.counter", "killcounter", ragdoll_physics::MOD_ID, clanker::MOD_ID, theorycrafter::MOD_ID, devtools::MOD_ID]);
        assert!(found[0].toml.contains("\"one\""));
        assert_eq!(found[4].toml, theorycrafter::BUNDLED_MANIFEST_TOML);
        let tools = &found[5];
        assert_eq!(tools.toml, devtools::BUNDLED_MANIFEST_TOML);
        assert!(!tools.manifest.enabled && tools.manifest.wasm_module.is_none() && tools.dir.is_none());
        let refused: Vec<_> = errors.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(refused, ["kill.counter", "Kill-Counter", "Clanker", "theorycrafter", "DevTools"]);
        assert!(errors[1].1.contains("kill.counter in "), "{errors:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The command line wins over the environment, also for the copies that the game server reads. It runs in a process
    /// of its own, because the started mods belong to the whole process.
    #[test]
    fn server_parts_go_where_the_mods_were_started() {
        const CHOSEN: &str = "D2R_TEST_CHOSEN_MODS";
        let on = |dir: &Path, id: &str| ModManifest::parse_toml(&std::fs::read_to_string(dir.join(id).join("mod.toml")).unwrap()).unwrap().enabled;
        let parts = [theorycrafter::MOD_ID, devtools::MOD_ID];
        if let Some(chosen) = std::env::var_os(CHOSEN).map(PathBuf::from) {
            let other = PathBuf::from(std::env::var_os(MODS_DIR_ENV).unwrap());
            let empty = || std::fs::read_dir(&other).unwrap().next().is_none();
            let config = ModsStartupConfig { dir: Some(chosen.clone()), disabled: false };
            let started = initialize(&config).unwrap();
            assert!(parts.iter().all(|p| started.iter().any(|s| s.as_str() == *p) && on(&chosen, p)), "{started:?}");
            crate::mods_ui::configure_runtime(&config);
            assert!(empty());
            shutdown("test");
            assert!(parts.iter().all(|p| !on(&chosen, p)) && empty());
            initialize(&ModsStartupConfig { disabled: true, ..config }).unwrap();
            assert_eq!(startup_dir(), None);
            return;
        }
        let [chosen, other, settings] = ["chosen", "other", "settings"].map(|n| mods_dir(&format!("start-{n}"), &[]));
        for dir in [&chosen, &other, &settings] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(chosen.join("mods-state.json"), r#"{"version":1,"enabled":{"theorycrafter":true,"devtools":true}}"#).unwrap();
        let ran = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mods::tests::server_parts_go_where_the_mods_were_started", "--nocapture"])
            .env(CHOSEN, &chosen).env(MODS_DIR_ENV, &other).env_remove(MODS_DISABLE_ENV)
            .env("D2R_SETTINGS_DIR", &settings).env("LOCALAPPDATA", &settings)
            .output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
        assert!(ran.status.success() && text.contains("1 passed"), "{text}");
        for dir in [chosen, other, settings] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_server_part_left_on_goes_off_with_its_mod() {
        let dir = mods_dir("left-on", &[]);
        for install in [theorycrafter::install_server_part, devtools::install_server_part] {
            install(&dir, true).unwrap();
        }
        let on = |id: &str| ModManifest::parse_toml(&std::fs::read_to_string(dir.join(id).join("mod.toml")).unwrap()).unwrap().enabled;
        switch_off_server_parts(&dir, &[PluginId::from(theorycrafter::MOD_ID)]);
        assert!(on(theorycrafter::MOD_ID) && !on(devtools::MOD_ID));
        switch_off_server_parts(&dir, &[]);
        assert!(!on(theorycrafter::MOD_ID));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_mod_the_environment_keeps_off_is_no_dependency() {
        let found = |ragdolls| {
            let mut found: Vec<_> = [ragdoll_physics::BUNDLED_MANIFEST_TOML, "id = \"needs\"\nname = \"Needs\"\ndependencies = [\"ragdoll-physics\"]\n"]
                .into_iter()
                .map(|toml| {
                    let mut manifest = ModManifest::parse_toml(toml).unwrap();
                    let forced_off = apply_bundled_env_override(&mut manifest, ragdolls);
                    FoundMod { manifest, dir: None, toml: toml.to_owned(), forced_off }
                })
                .collect();
            want_dependencies(&mut found, &Default::default());
            found[0].manifest.enabled
        };
        assert!(found(ragdoll_physics::EnvOverride::Unset));
        assert!(!found(ragdoll_physics::EnvOverride::ForceDisabled));
    }

    #[test]
    fn no_key_of_a_mod_works_after_the_mods_end() {
        use d2r_ui::bindings::mod_keys;
        let _one = hotkeys::INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
        let store = Arc::new(std::sync::RwLock::new(d2r_ui::options::store::Store::memory()));
        let command = |id: &str| mod_keys::ModCommand {
            mod_id: id.into(), mod_name: id.into(), id: "go".into(), title: "Go".into(), help: String::new(),
            default: mod_keys::Combo::parse("Ctrl+F10"), on_item: false,
        };
        let (first, second) = (command("first"), command("second"));
        mod_keys::install(&store, vec![first.clone()]).unwrap();
        mod_keys::install(&store, vec![first.clone(), second.clone()]).unwrap();
        let order = store.write().unwrap().held_doc(mod_keys::DOC).unwrap();
        // A start that fails after this leaves it so.
        shutdown("test");
        assert!(mod_keys::active().1.is_empty());
        mod_keys::install(&store, vec![second, first]).unwrap();
        assert_eq!(store.write().unwrap().held_doc(mod_keys::DOC).unwrap(), order, "every command keeps its place");
        mod_keys::install(&store, Vec::new()).unwrap();
    }

    #[test]
    fn wasm_runtime_fuel_exhaustion_is_recorded_in_diagnostics_without_breaking_tooltips() {
        use d2_mod::{PluginMetadata, WasmLimits, WasmPlugin};

        clear_mod_errors("wasm-oof-tooltip");
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager
            .register_plugin(Box::new(WasmPlugin::from_bytes(
                PluginMetadata::new("wasm-oof-tooltip", "OOF Tooltip", "1.0.0"),
                build_wasm_fuel_exhaust_invoke("item.tooltip_build"),
                WasmLimits {
                    fuel_per_call: 2_000,
                    ..WasmLimits::default()
                },
            )))
            .unwrap();
        manager.enable_all().unwrap();

        let mut lines = vec![TooltipLine::new("Hand Axe", TooltipTint::Default)];
        apply_item_tooltip_hooks_with(&hooks, "hax", "Hand Axe", 2, &mut lines);
        assert_eq!(lines.len(), 1);

        let snap = diagnostics_snapshot();
        let errs = snap
            .runtime_errors
            .get("wasm-oof-tooltip")
            .expect("expected runtime fuel error to be captured");
        assert!(
            errs.iter()
                .any(|e| e.contains("item.tooltip_build") && e.to_ascii_lowercase().contains("fuel")),
            "unexpected runtime errors: {errs:?}"
        );

        clear_mod_errors("wasm-oof-tooltip");
        manager.disable_all();
    }

    fn loot_fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("d2r_client_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("mod/filters/sub")).unwrap();
        std::fs::write(root.join("mod/filters/a.filter"), "x").unwrap();
        std::fs::write(root.join("outside.filter"), "x").unwrap();
        root
    }

    #[test]
    fn declared_mod_paths_never_leave_the_mod_directory() {
        use std::io::Read;
        let root = loot_fixture("loot_paths");
        let dir = root.join("mod");
        let mut f = open_in_mod_dir(&dir, "filters/a.filter").unwrap();
        let mut body = String::new();
        f.read_to_string(&mut body).unwrap();
        assert_eq!(body, "x");
        std::fs::write(dir.join("a.filter"), "x").unwrap();
        assert!(open_in_mod_dir(&dir, "./a.filter").is_ok());
        for escape in ["../outside.filter", "filters/../../outside.filter", "filters\\..\\a.filter", "/etc/a.filter", ""] {
            assert!(open_in_mod_dir(&dir, escape).is_err(), "{escape:?} must be refused");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn declared_mod_paths_must_resolve_to_an_existing_regular_file() {
        let root = loot_fixture("loot_missing");
        let dir = root.join("mod");
        assert!(open_in_mod_dir(&dir, "filters/missing.filter").unwrap_err().contains("cannot be opened"));
        assert!(open_in_mod_dir(&dir, "filters/sub").unwrap_err().contains("not a regular file"), "a directory is no filter");
        assert!(open_in_mod_dir(&root.join("no-such-mod"), "a.filter").unwrap_err().contains("cannot be opened"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_symlink_leaving_the_mod_directory_is_refused() {
        let root = loot_fixture("loot_symlink");
        let dir = root.join("mod");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(root.join("outside.filter"), dir.join("filters/link.filter"));
        #[cfg(not(windows))]
        let linked = std::os::unix::fs::symlink(root.join("outside.filter"), dir.join("filters/link.filter"));
        match linked {
            Ok(()) => {
                let err = open_in_mod_dir(&dir, "filters/link.filter").expect_err("a link to a file outside the mod must be refused");
                eprintln!("symlink refusal: {err}");
            }
            Err(err) => eprintln!("symlink unavailable on this host ({err}); escape by link not exercised"),
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn loot_filter_declarations_resolve_per_mod_and_report_the_rejected() {
        use std::io::Read;
        use d2_mod::data_patch::{LootFilterDecl, LootFilterFormat};
        let root = loot_fixture("loot_decls");
        let manifest = |id: &str, paths: &[&str]| {
            let mut manifest = ModManifest::parse_toml(&format!("id = '{id}'\nname = 'Name {id}'\nversion = '1.0.0'\n")).unwrap();
            manifest.loot_filters = paths.iter().map(|path| LootFilterDecl { format: LootFilterFormat::Advanced, path: (*path).to_owned() }).collect();
            manifest
        };
        let (alpha, beta) = (root.join("mod"), root.join("beta"));
        std::fs::create_dir_all(&beta).unwrap();
        let manifests = vec![
            (manifest("alpha", &["filters/a.filter", "../steal", "filters/missing.filter"]), alpha.clone()),
            (manifest("beta", &["/abs"]), beta),
        ];
        let (mut filters, rejected) = mod_loot_filters(&manifests);
        assert_eq!(filters.len(), 1, "only the existing in-directory file reaches set_mod_filter_files");
        let mut body = String::new();
        filters[0].2.read_to_string(&mut body).unwrap();
        assert_eq!((filters[0].0.as_str(), body.as_str()), ("Name alpha", "x"));
        assert_eq!(rejected.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["alpha", "alpha", "beta"]);
        let _ = std::fs::remove_dir_all(root);
    }

    fn info_fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("d2r_client_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["a/docs", "b/docs"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["a/docs/one.tsv", "a/docs/two.tsv", "b/docs/three.tsv"] {
            std::fs::write(root.join(file), "V\t1\nC\tc\tCategory\nE\tc\tEntry\tsub\tentry\nL\twhite\tbody\n").unwrap();
        }
        root
    }

    fn info_manifest(id: &str, panels: &[(&str, &str, Option<&str>)]) -> ModManifest {
        let mut manifest = ModManifest::parse_toml(&format!("id = '{id}'\nname = 'Name {id}'\nversion = '1.0.0'\n")).unwrap();
        manifest.reference_panels = panels
            .iter()
            .map(|(panel, file, key)| d2_mod::data_patch::ReferencePanelDecl {
                id: (*panel).to_owned(),
                title: format!("Title {panel}"),
                file: (*file).to_owned(),
                key: key.map(str::to_owned),
            })
            .collect();
        manifest
    }

    fn registered_panels(mod_ids: &[&str]) -> Vec<(String, String, Option<String>)> {
        with_reference_panels(|host| {
            host.panels().into_iter().filter(|p| mod_ids.contains(&p.mod_id.as_str())).map(|p| (p.mod_id, p.id, p.key)).collect()
        })
    }

    #[test]
    fn reference_panels_register_report_issues_and_tear_down_with_their_mod() {
        let root = info_fixture("ref_panels");
        let mods = vec![
            (
                info_manifest(
                    "refwire-a",
                    &[("help", "docs/one.tsv", Some("F1")), ("bad", "../escape.tsv", None), ("again", "docs/two.tsv", Some("f1"))],
                ),
                root.join("a"),
            ),
            (info_manifest("refwire-b", &[("other", "docs/three.tsv", None)]), root.join("b")),
        ];
        register_reference_panels(&mods);
        let ids = ["refwire-a", "refwire-b"];
        let panels = registered_panels(&ids);
        assert_eq!(panels.len(), 3, "the escaping declaration is not registered: {panels:?}");
        assert!(panels.contains(&("refwire-a".into(), "help".into(), Some("F1".into()))));
        assert!(panels.contains(&("refwire-a".into(), "again".into(), None)), "a key another panel holds is dropped, the panel stays");
        assert!(panels.contains(&("refwire-b".into(), "other".into(), None)));
        let diagnostics = diagnostics_snapshot();
        assert!(diagnostics.load_errors.get("refwire-a").is_some_and(|e| e.contains("bad")), "a rejected declaration is a load error");
        assert!(diagnostics.startup_warnings.iter().any(|w| w.contains("refwire-a") && w.contains("key F1 is already used")));

        register_reference_panels(&mods);
        assert_eq!(registered_panels(&ids).len(), 3, "registering the same mods again adds nothing");

        teardown_plugin("refwire-a");
        assert_eq!(registered_panels(&ids), [("refwire-b".to_owned(), "other".to_owned(), None)], "a disabled mod takes its panels with it");

        register_reference_panels(&[]);
        assert!(registered_panels(&ids).is_empty(), "a mod that left the enabled list loses its panels");

        register_reference_panels(&mods);
        assert_eq!(registered_panels(&ids).len(), 3);
        clear_reference_panels();
        assert!(with_reference_panels(|host| host.is_empty()), "shutdown clears the host");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn failed_reference_loads_reach_the_mod_diagnostics() {
        record_reference_load_events(&[
            LoadEvent { mod_id: "refwire-load".into(), panel_id: "ok".into(), result: Ok(3) },
            LoadEvent { mod_id: "refwire-load".into(), panel_id: "broken".into(), result: Err("cannot open".into()) },
        ]);
        let errors = diagnostics_snapshot().runtime_errors.get("refwire-load").cloned().unwrap_or_default();
        assert_eq!(errors, ["reference panel broken: cannot open"], "only the failed load is an error");
    }

    #[test]
    fn statbook_text_comes_from_the_last_mod_that_has_one_and_stays_confined() {
        let root = info_fixture("statbook");
        let mods = vec![
            (info_manifest("refwire-a", &[]), root.join("a")),
            (info_manifest("refwire-b", &[]), root.join("b")),
        ];
        assert_eq!(statbook_text_of(&mods, &|| false), (None, Vec::new()), "no mod supplies one: the plain book stays");
        std::fs::write(root.join("a").join(STATBOOK_FILE), "statbook\t1\n").unwrap();
        assert_eq!(statbook_text_of(&mods, &|| false).0.as_deref(), Some("statbook\t1\n"));
        std::fs::write(root.join("b").join(STATBOOK_FILE), "statbook\t1\npage\tp\tP\n").unwrap();
        assert_eq!(statbook_text_of(&mods, &|| false).0.as_deref(), Some("statbook\t1\npage\tp\tP\n"), "the later mod in load order wins");

        std::fs::write(root.join("b").join(STATBOOK_FILE), vec![b'x'; MAX_STATBOOK_BYTES as usize + 1]).unwrap();
        let (text, rejected) = statbook_text_of(&mods, &|| false);
        assert_eq!(text.as_deref(), Some("statbook\t1\n"), "an oversized file is refused and the earlier book stays");
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].0, "refwire-b");
        std::fs::write(root.join("b").join(STATBOOK_FILE), [0xff, 0xfe]).unwrap();
        assert!(statbook_text_of(&mods, &|| false).1[0].1.contains("UTF-8"));

        std::fs::remove_file(root.join("b").join(STATBOOK_FILE)).unwrap();
        let exported = root.join("b").join("data").join("statbook");
        std::fs::create_dir_all(&exported).unwrap();
        std::fs::write(exported.join(STATBOOK_FILE), "statbook\t1\nexported\n").unwrap();
        assert_eq!(statbook_text_of(&mods, &|| false).0.as_deref(), Some("statbook\t1\nexported\n"), "the exporter's data/statbook folder is read");
        std::fs::write(root.join("b").join(STATBOOK_FILE), "statbook\t1\nroot\n").unwrap();
        assert_eq!(statbook_text_of(&mods, &|| false).0.as_deref(), Some("statbook\t1\nexported\n"), "the folder wins over the package root");

        assert!(read_confined_text(&root.join("a"), "../b/statbook.txt", 64, &|| false).is_err(), "no path leaves the mod directory");
        assert_eq!(read_confined_text(&root.join("a"), "missing.txt", 64, &|| false), Ok(None));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_sync_reads_at_most_a_bounded_number_of_stat_books_and_stops_when_cancelled() {
        let root = info_fixture("statbook-cap");
        let mods: Vec<_> = (0..MAX_STATBOOK_FILES + 2)
            .map(|i| {
                let dir = root.join(format!("m{i}"));
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join(STATBOOK_FILE), format!("statbook\t1\n# {i}\n")).unwrap();
                (info_manifest(&format!("refwire-cap{i}"), &[]), dir)
            })
            .collect();
        let (text, rejected) = statbook_text_of(&mods, &|| false);
        assert_eq!(text.as_deref(), Some(format!("statbook\t1\n# {}\n", MAX_STATBOOK_FILES - 1).as_str()), "the books past the cap are not opened");
        assert_eq!(rejected.len(), 2);
        assert!(rejected.iter().all(|(_, why)| why.contains("not read")), "{rejected:?}");
        assert_eq!(statbook_text_of(&mods, &|| true), (None, Vec::new()), "a superseded sync opens none");
        let _ = std::fs::remove_dir_all(root);
    }

    fn write_mod(root: &Path, id: &str, extra_toml: &str) -> PathBuf {
        let dir = root.join(id);
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("mod.toml"), format!("id = '{id}'\nname = 'Name {id}'\nversion = '1.0.0'\n{extra_toml}")).unwrap();
        dir
    }

    #[test]
    fn the_info_worker_reads_manifests_files_and_the_stat_book_off_the_ui_thread() {
        let root = std::env::temp_dir().join(format!("d2r_client_info_prepare_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let a = write_mod(&root, "prep-a", "[[reference_panels]]\nid = 'one'\ntitle = 'One'\nfile = 'docs/one.tsv'\n");
        std::fs::write(a.join("docs/one.tsv"), "V\t1\nC\tc\tCategory\nE\tc\tEntry\tsub\tentry\nL\twhite\tbody\n").unwrap();
        let b = write_mod(&root, "prep-b", "");
        std::fs::write(b.join(STATBOOK_FILE), "statbook\t1\npage\tmine\tMine\n").unwrap();
        let broken = root.join("prep-missing");
        let dirs = vec![("prep-a".to_owned(), a), ("prep-b".to_owned(), b), ("prep-missing".to_owned(), broken)];

        let done = prepare_info(&dirs, &|| false).expect("not cancelled");
        assert_eq!(done.mods.iter().map(|m| m.manifest.id.as_str()).collect::<Vec<_>>(), ["prep-a", "prep-b"], "a mod without a manifest is skipped");
        assert_eq!(done.mods[0].panels.len(), 1);
        assert!(done.mods[0].panels[0].file.is_ok(), "the reference file arrives already opened");
        assert!(done.mods[1].panels.is_empty());
        assert_eq!(done.stat_book.book.pages.len(), 1);
        assert_eq!(done.stat_book.book.pages[0].title, "Mine");
        assert!(done.stat_book.parse_error.is_none() && done.stat_book.rejected.is_empty());

        assert!(prepare_info(&dirs, &|| true).is_none(), "a superseded sync stops before reading anything");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unusable_stat_book_falls_back_to_the_plain_book_with_the_reason() {
        let root = std::env::temp_dir().join(format!("d2r_client_info_badbook_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = write_mod(&root, "badbook", "");
        std::fs::write(dir.join(STATBOOK_FILE), "statbook\t1\nrow\tonly\n").unwrap();
        let done = prepare_info(&[("badbook".to_owned(), dir.clone())], &|| false).unwrap();
        assert_eq!(done.stat_book.book, d2r_ui::stat_book::Book::plain());
        assert!(done.stat_book.parse_error.is_some());
        std::fs::write(dir.join(STATBOOK_FILE), vec![b'x'; MAX_STATBOOK_BYTES as usize + 1]).unwrap();
        let done = prepare_info(&[("badbook".to_owned(), dir)], &|| false).unwrap();
        assert_eq!(done.stat_book.rejected.len(), 1);
        assert_eq!(done.stat_book.book, d2r_ui::stat_book::Book::plain());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_prepared_sync_registers_panels_without_touching_the_disk() {
        let root = std::env::temp_dir().join(format!("d2r_client_info_register_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = write_mod(&root, "refwire-prepared", "[[reference_panels]]\nid = 'one'\ntitle = 'One'\nfile = 'docs/one.tsv'\n");
        std::fs::write(dir.join("docs/one.tsv"), "V\t1\nC\tc\tCategory\nE\tc\tEntry\tsub\tentry\nL\twhite\tbody\n").unwrap();
        let done = prepare_info(&[("refwire-prepared".to_owned(), dir)], &|| false).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        register_prepared_panels(done.mods);
        assert_eq!(registered_panels(&["refwire-prepared"]).len(), 1, "the files were opened before they were removed");
        register_prepared_panels(Vec::new());
        assert!(registered_panels(&["refwire-prepared"]).is_empty());
    }

    #[test]
    fn hud_camera_projects_only_after_the_window_set_it() {
        set_hud_camera(None);
        assert!(hud_view().is_none());
        set_hud_camera(Some(([5000., 5000.], [1920., 1080.])));
        let view = hud_view().expect("camera set");
        assert_eq!(view.focus, [5000., 5000.]);
        set_hud_camera(None);
    }

    static RETAINED_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn client_builtins_register_every_feature_package_name() {
        let _guard = RETAINED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut manager = ModManager::new(Arc::new(HookRegistry::new()));
        register_client_builtins(&mut manager);
        let names = [
            "player-pages",
            "stash-tabs",
            "stash-send",
            "belt-refill",
            "vendor-refresh",
            "combat-telemetry",
            "dev-menu",
        ];
        assert_eq!(FEATURE_PACKAGE_IDS, names);
        let builtins = manager.builtins_mut();
        for name in names {
            assert!(builtins.contains(name), "{name} is registered");
            assert_eq!(builtins.create(name).unwrap().metadata().id.as_str(), name);
        }
        assert!(builtins.contains(ragdoll_physics::MOD_ID));
        assert!(builtins.create("not-a-package").is_err());
    }

    #[test]
    fn sync_dev_menu_config_applies_uber_levels_before_and_after_enable() {
        let _guard = RETAINED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let catalog_text = "#devmenu\t4\tfixture\t-1\n\
            I\tU\thax\t7\t0\t0\tTest Axe\n\
            L\t55\t1\t0\t255\tTomb Level 1\n\
            L\t59\t1\t0\t255\tHidden Grove\n\
            U\t59\t55\t0\tCatalog Grove\n";
        let manifest_with_ubers = ModManifest::parse_toml(
            r#"
            id = 'pack-dev-menu'
            name = 'Dev Menu'
            builtin_plugin = 'dev-menu'
            [[config.dev-menu.uber_levels]]
            name = 'Configured Sanctum'
            level_id = 59
            entry_level_id = 55
            portal = true
            map_only = true
            "#,
        )
        .unwrap();
        let manifest_no_ubers = ModManifest::parse_toml(
            "id = 'pack-dev-menu'\nname = 'Dev Menu'\nbuiltin_plugin = 'dev-menu'\n",
        )
        .unwrap();

        let dir = std::env::temp_dir().join(format!("mods_dev_menu_cfg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data/devmenu")).unwrap();
        std::fs::write(dir.join(d2_mod::net::builtin_wire::dev_menu::CATALOG_PATH), catalog_text).unwrap();

        let travel_rows = |menu: &DevMenu| -> Vec<String> {
            menu.set_session_policy(d2_mod::SessionPolicy::SinglePlayer);
            menu.open().unwrap();
            menu.handle_event(&d2_mod::ui_abi::PanelEvent {
                panel_id: dev_menu::PANEL_ID.to_owned(),
                kind: d2_mod::ui_abi::PanelEventKind::TabSelect { node_id: dev_menu::TABS_ID.to_owned(), index: 1 },
            });
            let rows = menu
                .panels()
                .with_panel(dev_menu::PANEL_ID, |v| {
                    let n = v.row_count(dev_menu::TRAVEL_LIST_ID) as u32;
                    v.rows(dev_menu::TRAVEL_LIST_ID, 0..n).map(|r| r.text.clone()).collect()
                })
                .unwrap_or_default();
            let _ = menu.close();
            rows
        };

        // Case 1: config synced before plugin creation and on_enable.
        retain(|r| {
            r.dev_menu = None;
            r.dev_menu_config = None;
        });
        sync_dev_menu_config(&[(manifest_with_ubers.clone(), dir.clone())]);
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(Arc::clone(&hooks));
        register_client_builtins(&mut manager);
        let mut plugin = manager.builtins_mut().create(dev_menu::MOD_ID).unwrap();
        let mut ctx = d2_mod::ModContext::new(
            PluginId::from("pack-dev-menu"),
            hooks,
            None,
            Arc::new(d2_mod::plugin::StderrLogger),
            Some(dir.clone()),
        );
        plugin.on_enable(&mut ctx).unwrap();
        let menu = client_builtin_handles().dev_menu.expect("enabled dev menu");
        let rows = travel_rows(&menu);
        assert_eq!(rows[0], dev_menu::TRAVEL_UBERS_HEADING);
        assert_eq!(rows[1], "Configured Sanctum (Tomb Level 1 portal)");
        assert!(rows.iter().any(|r| r == "Hidden Grove (Act 2) [map only, the fight needs its normal summon]"));

        // Case 2: clearing uber_levels falls back to catalog.tsv ubers, then re-applying after on_enable overrides again.
        sync_dev_menu_config(&[(manifest_no_ubers, dir.clone())]);
        let fallback_rows = travel_rows(&menu);
        assert_eq!(fallback_rows[1], "Catalog Grove (Tomb Level 1)");
        assert!(fallback_rows.iter().any(|r| r == "Hidden Grove (Act 2)"));

        sync_dev_menu_config(&[(manifest_with_ubers, dir.clone())]);
        let updated_rows = travel_rows(&menu);
        assert_eq!(updated_rows[1], "Configured Sanctum (Tomb Level 1 portal)");

        plugin.on_disable(&mut ctx).unwrap();
        retain(|r| {
            r.dev_menu = None;
            r.dev_menu_config = None;
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Returns `true` when the client [`ModManager`] is initialized and has at least one active mod.
pub fn has_active_mods() -> bool {
    with_manager(|manager| !manager.enabled_mods().is_empty()).unwrap_or(false)
}

/// Installs `bridge` on the active client [`ModManager`], if initialized.
pub fn install_world_bridge(bridge: Arc<dyn d2_mod::ModWorldBridge>) {
    let _ = with_manager(|manager| {
        manager.set_world_bridge(bridge);
    });
}

/// Synchronizes the lock-free 256-bit client C2S/S2C packet hook masks with the active
/// [`ModManager`] (or clears both masks when no manager is initialized).
pub fn sync_packet_masks() {
    let masks = with_manager(|manager| (manager.c2s_opcode_mask(), manager.s2c_opcode_mask()));
    match masks {
        Some((c2s, s2c)) => crate::play::mod_packets_bridge::store_packet_masks(c2s, s2c),
        None => crate::play::mod_packets_bridge::clear_packet_masks(),
    }
}

/// Dispatches a decoded D2GS packet in canonical binary ABI format
/// (`[abi_ver=1][dir][opcode][payload...]`) against the active client [`ModManager`].
pub fn dispatch_packet_hook(
    dir: d2_mod::PacketDirection,
    peer_id: u32,
    opcode: u8,
    packet_bin: &mut Vec<u8>,
) -> d2_mod::PacketVerdict {
    with_manager(|manager| manager.dispatch_packet(dir, peer_id, opcode, packet_bin))
        .unwrap_or(d2_mod::PacketVerdict::Allow)
}
