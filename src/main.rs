// crates/client-split: the modules below the hot edit loop are the library target d2r_client_core
// (src/core_lib.rs); the glob keeps their crate:: paths. play, presentation::window, realm_ui, the gate drivers and
// the join bench compile here.
use d2r_client_core::*;
#[cfg(d2r_world_host)]
mod chronicle;
mod play;
/// crates/client-split: the library's presentation with the window (and its entry points) on top.
mod presentation {
    pub use d2r_client_core::presentation::*;
    pub(crate) mod window;
    mod entry;
    pub(crate) use entry::*;
}
mod movement_gate; // crates/client-split: the gate-roof 1210 probes on the library's movement lane
/// crates/client-split: ui's source-rule tests that read bin files compile with the bin's tests, under the
/// same module paths and test names (src/ui/bin_tests.rs, cursor/tests.rs, hud/device_epoch_tests.rs); the rest
/// of ui is the library's.
mod ui {
    pub use d2r_client_core::ui::*;
    #[cfg(test)]
    #[path = "bin_tests.rs"]
    mod tests;
    pub mod cursor {
        #[allow(unused_imports)] // no bin code names a cursor item yet; keeps crate::ui::cursor paths working
        pub use d2r_client_core::ui::cursor::*;
        #[cfg(test)]
        mod tests;
    }
    pub mod hud {
        pub use d2r_client_core::ui::hud::*;
        #[cfg(test)]
        mod device_epoch_tests;
    }
}
mod warlock_writer;
mod realm_ui; // The in-window realm screens (`d2r-client realm`)
mod open_url;
mod star_prompt;
mod open_game; // tcpip-ui: an open (TCP/IP) game's save upload, 0xB3 returns and their write-back
#[cfg(all(windows, feature = "world"))]
mod joinbench; // Headless join timing (`d2r-client join-bench`)
#[cfg(feature = "world")]
mod hang_report;
#[cfg(all(windows, feature = "world"))]
mod frame_bench; // headless world frame timing (`d2r-client frame-bench`, a test driver)
#[cfg(all(windows, feature = "world"))]
mod memcensus; // mem-footprint 1212: memory census files of `frame-bench --census`
#[cfg(all(windows, feature = "world"))]
mod realm_replay; // Offline monster walk replay and map frames (`d2r-client realm-replay`)
#[cfg(all(d2r_world_host, any(windows, target_os = "linux")))]
#[global_allocator]
static ALLOCATOR: allocator::Switch = allocator::Switch;
mod gate_approach; // stall: the release gate approach progress and reachable targets (test driver)
mod gate_block; // gate-roof 1210: the release gate's approach against a blocking monster pack (test driver)
mod gate_edge; // Release gate runs near the A* search boundary.
mod item_parity; // the `Item` steps of the gate route driver (item, stash, Cube, belt and rejoin cases)
mod ownership_check; // legacy ACCOUNT_TS / Steam licence signal (test profile only; see cookie_check)
mod cookie_check; // default player-entry gate: verify the Blizzard-signed D2R ClientSdk cookie signature
mod offline_stage; // The offline effect stage (`d2r-client stage SCENE.json --out DIR`), no login, no server
mod move_script; // Unattended run-key run for the C2S capture (D2R_CLIENT_MOVE_SCRIPT)
mod travel; // travel: the connected travel run's case checks (`scripts/travel_run.py`)

use std::env;
use std::io::{self, BufRead, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use d2_gs::d2gs::{Command, GameLogon, Position, SkillHand, WorldEvent};

mod switch_env;

fn main() {
    if gpu_loss::notice_run() {
        return;
    }
    // SAFETY: this is the first operation, before any worker, option export or relaunch.
    unsafe { switch_env::initialize() };
    let _output = diag::async_output::AtExit; // Also when the main thread unwinds
    let result = run();
    gpu_loss::hold();
    // The render hosts have returned. Reap persistent workers before prompting or exiting.
    #[cfg(feature = "world")]
    d2r_render::pretrans::shutdown();
    let prompt_on_exit = match result {
        Ok(prompt_on_exit) => prompt_on_exit,
        Err(error) => {
            diag::async_output::finish();
            mods::shutdown("client error");
            cookie_check::report_exit(&error.to_string());
            exit::raise_for_exit(); // The process end is not starved (`exit` note)
            std::process::exit(1);
        }
    };
    diag::async_output::finish();
    mods::shutdown("client exit");
    if let Some(code) = realm_ui::online_handoff::run_if_armed() {
        std::process::exit(code);
    }
    if exit::begun() {
        exit::mark("main returns"); // The process end follows
    }
    exit::raise_for_exit(); // The process end is not starved (`exit` note)
    if prompt_on_exit {
        star_prompt::after_client_exit();
    }
}

/// Classic game tickets carry a byte, but 1.14d only defines classes 0 through 6.
/// Direct play/attach and classic realm tickets never negotiate native classes.
fn classic_character_class(class: u8) -> io::Result<u8> {
    if class > d2_save::d2r::LAST_CLASSIC_CLASS {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a 1.14d game ticket requires a character class from 0 to 6"));
    }
    Ok(class)
}

#[test]
fn direct_play_and_attach_accept_only_classic_ticket_classes() {
    for class in 0..=6 {
        assert_eq!(classic_character_class(class).unwrap(), class);
    }
    for class in [7, 8, u8::MAX] {
        assert_eq!(classic_character_class(class).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
}

fn direct_prompt_allowed(test_drivers: bool, set: impl Fn(&str) -> bool) -> bool {
    !set(realm_link::ENV) && star_prompt::allowed_by_env(test_drivers, set)
}

#[cfg(test)]
mod direct_prompt_tests {
    use super::*;

    #[test]
    fn automation_never_requests_a_prompt() {
        assert!(direct_prompt_allowed(false, |_| false));
        assert!(!direct_prompt_allowed(true, |_| false));
        assert!(!direct_prompt_allowed(false, |name| name == realm_link::ENV));
        for key in ["D2R_NO_STAR_PROMPT", "D2R_STOP_FILE", "D2R_CLIENT_EXIT_AFTER_WORLD_S",
                    "D2R_CLIENT_FRAME_DUMP_DIR", "D2R_CLIENT_MOVE_SCRIPT",
                    "D2R_HAND", "D2R_REALM_LOOP", "D2R_TCPIP_AUTO",
                    "D2R_NATIVE_LIFECYCLE", "D2R_CLIENT_PROFILE"] {
            assert!(!direct_prompt_allowed(false, |name| name == key), "{key}");
        }
    }
}

#[cfg(test)]
mod startup_quic_tests {
    use super::*;
    use d2_transport::TransportPolicy;
    use std::path::Path;

    fn vec_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn startup_parser_rejects_missing_value_before_recognized_flags() {
        for bad in [
            vec_args(&["--cookie-path", "--quic-only", "--realm-ca-cert", "ca.pem", "realm", "--server", "realm.example"]),
            vec_args(&["--cookie-path", "--realm-ca-cert=ca.pem", "realm", "--server", "realm.example"]),
            vec_args(&["--mods-dir", "--quic-only", "realm", "--server", "realm.example"]),
            vec_args(&["--ownership-path", "--quic-only", "realm", "--server", "realm.example"]),
            vec_args(&["--realm-proof-ca", "--quic-only", "realm", "--server", "realm.example"]),
            vec_args(&["--realm-ca-cert", "--quic-only", "realm", "--server", "realm.example"]),
        ] {
            let err = parse_startup_flags(&mut bad.clone()).err().unwrap_or_else(|| panic!("expected error for {bad:?}"));
            assert!(err.contains("got flag"), "{bad:?}: {err}");
        }

        let mut valid = vec_args(&[
            "--cookie-path", "/tmp/cookie.bin",
            "--quic-only", "--realm-ca-cert", "ca.pem",
            "realm", "--server", "realm.example",
        ]);
        let parsed = parse_startup_flags(&mut valid).unwrap();
        assert_eq!(parsed.realm_proof.login.cookie_path.as_deref(), Some(Path::new("/tmp/cookie.bin")));
        assert_eq!(parsed.realm_proof.quic.transport, Some(TransportPolicy::QuicOnly));
        assert_eq!(valid, ["realm", "--server", "realm.example"]);
    }

    #[test]
    fn realm_preset_flag_is_taken_before_the_other_startup_flags() {
        let mut args = vec_args(&["--realm-preset", "/opt/example/realm.json", "--no-mods", "--quic-only", "realm"]);
        let parsed = parse_startup_flags(&mut args).unwrap();
        assert_eq!(parsed.realm_preset.as_deref(), Some(Path::new("/opt/example/realm.json")));
        assert!(parsed.mods.disabled);
        assert_eq!(args, ["realm"]);
        let mut twice = vec_args(&["--realm-preset=a.json", "--realm-preset", "b.json", "realm"]);
        assert!(parse_startup_flags(&mut twice).is_err());
    }

    #[test]
    fn offline_sp_lan_ignores_quic_only_and_missing_ca_while_online_realm_fails_closed() {
        let mut offline_args = vec_args(&["--realm-ca-cert", "/nonexistent/realm-ca.pem", "realm"]);
        let offline_flags = parse_startup_flags(&mut offline_args).unwrap();
        assert_eq!(offline_flags.realm_proof.resolve_paths_with_env(None, None, None, Some("quic-only"), Some("/nonexistent/env-ca.pem")).unwrap(), None);
        let offline_opts = realm_ui::classic_realm_options(&offline_args[1..]).unwrap();
        assert!(offline_opts.tcpip_game());
        assert_eq!(plan_online_quic_target(&offline_args, Some(&offline_opts)), None);

        for passive in [vec_args(&["realm", "--help"]), vec_args(&["--ui-preview"]), vec_args(&["cinema"])] {
            assert_eq!(plan_online_quic_target(&passive, None), None, "{passive:?}");
        }

        let mut online_args = vec_args(&["--realm-ca-cert", "/nonexistent/realm-ca.pem", "realm", "--server", "realm.example"]);
        let online_flags = parse_startup_flags(&mut online_args).unwrap();
        let online_opts = realm_ui::classic_realm_options(&online_args[1..]).unwrap();
        assert!(!online_opts.tcpip_game());
        let gateway_server = plan_online_quic_target(&online_args, Some(&online_opts)).expect("online realm target");
        assert_eq!(gateway_server, Some("realm.example"));

        let missing_ca = realm_proof::PendingQuic {
            cli: online_flags.realm_proof.quic,
            env_transport: Some("quic-only".into()),
            env_ca_cert: None,
            env_spki_pins: None,
            proof_profile: None,
            proof_profile_env_invalid: false,
        };
        let err = missing_ca.activate(gateway_server).unwrap_err();
        if cfg!(feature = "quic") {
            assert!(err.contains("--realm-ca-cert"), "{err}");
        } else {
            assert!(err.contains("quic feature"), "{err}");
        }

        let no_ca = realm_proof::PendingQuic {
            cli: realm_proof::QuicCliOptions::default(),
            env_transport: Some("quic-only".into()),
            env_ca_cert: None,
            env_spki_pins: None,
            proof_profile: None,
            proof_profile_env_invalid: false,
        };
        let err = no_ca.activate(gateway_server).unwrap_err();
        if cfg!(feature = "quic") {
            assert!(err.contains("realm CA root"), "{err}");
        } else {
            assert!(err.contains("quic feature"), "{err}");
        }

        let play_args = vec_args(&["play", "127.0.0.1:4000", "1", "2", "0", "Hero"]);
        let play_target = plan_online_quic_target(&play_args, None).expect("play online target");
        assert_eq!(play_target, None);
        let err = no_ca.activate(play_target).unwrap_err();
        if cfg!(feature = "quic") {
            assert!(err.contains("quic-only"), "{err}");
        } else {
            assert!(err.contains("quic feature"), "{err}");
        }
    }

    #[test]
    fn pure_quic_proof_profile_d2r_resolves_without_legacy_realm_proof_ca() {
        let ca = realm_proof::EphemeralHostCertFiles::generate().unwrap();
        let ca_str = ca.cert_path().to_str().unwrap();
        let mut argv = vec_args(&[
            "--quic-only",
            "--realm-ca-cert", ca_str,
            "--realm-proof-profile", "d2r",
            "realm", "--server", "realm.example",
        ]);
        let parsed = parse_startup_flags(&mut argv).unwrap();
        assert_eq!(parsed.realm_proof.resolve_paths_with_env(None, None, None, None, None).unwrap(), None);
        let profile = parsed.realm_proof.resolve_profile_mode(None).unwrap();
        assert_eq!(profile, Some(realm_proof::RealmProofProfileMode::D2r));

        let opts = realm_ui::classic_realm_options(&argv[1..]).unwrap();
        let target = plan_online_quic_target(&argv, Some(&opts)).unwrap();
        let pending = realm_proof::PendingQuic {
            cli: parsed.realm_proof.quic,
            env_transport: None,
            env_ca_cert: None,
            env_spki_pins: None,
            proof_profile: profile,
            proof_profile_env_invalid: false,
        };
        match pending.activate(target) {
            Ok(settings) => {
                assert!(cfg!(feature = "quic"));
                assert_eq!(settings.policy, TransportPolicy::QuicOnly);
                assert_eq!(settings.proof_profile, Some(realm_proof::RealmProofProfileMode::D2r));
                assert!(!settings.realm_roots_der.is_empty());
            }
            Err(err) => {
                assert!(!cfg!(feature = "quic"), "unexpected error with quic feature: {err}");
                assert!(err.contains("quic feature"), "{err}");
            }
        }
    }
}

struct StartupFlags {
    realm_preset: Option<std::path::PathBuf>,
    mods: mods::ModsStartupConfig,
    ownership: ownership_check::StartupConfig,
    realm_proof: realm_proof::RealmProofCliOptions,
}

fn parse_startup_flags(args: &mut Vec<String>) -> Result<StartupFlags, String> {
    let realm_preset = realm_ui::online_preset::take_startup_flag(args)?;
    let mods = mods::take_startup_flags(args)?;
    let ownership = ownership_check::take_startup_flags(args)?;
    let mut realm_proof = realm_proof::take_startup_flags(args)?;
    if realm_proof.login.cookie_path.is_none() {
        realm_proof.login.cookie_path = ownership.cookie_path.clone();
    }
    Ok(StartupFlags { realm_preset, mods, ownership, realm_proof })
}

/// Returns `Some(gateway_server)` for online realm/`play`/`attach` entry, or `None` for SP/LAN and offline verbs.
fn plan_online_quic_target<'a>(args: &[String], realm_options: Option<&'a realm_ui::Options>) -> Option<Option<&'a str>> {
    if let Some(options) = realm_options {
        return (!options.tcpip_game()).then(|| Some(options.server()));
    }
    if matches!(args.first().map(String::as_str), Some("play" | "attach")) && args.len() == 6 {
        return Some(None);
    }
    None
}

fn compiled_features() -> String {
    let mut list = Vec::new();
    if cfg!(feature = "world") {
        list.push("world");
    }
    if cfg!(feature = "quic") {
        list.push("quic");
    }
    if cfg!(feature = "vulkan") {
        list.push("vulkan");
    }
    if cfg!(feature = "map-record") {
        list.push("map-record");
    }
    if cfg!(feature = "wire-raw-send") {
        list.push("wire-raw-send");
    }
    if cfg!(feature = "frame-end-faults") {
        list.push("frame-end-faults");
    }
    if list.is_empty() {
        "none".to_owned()
    } else {
        list.join(",")
    }
}

fn format_active_mods(cfg: &mods::ModsStartupConfig) -> String {
    if cfg.disabled {
        return "disabled".to_owned();
    }
    let mut entries = mods::installed_mod_entries();
    if entries.is_empty() {
        return "none".to_owned();
    }
    entries.sort_by(|a, b| a.mod_id.cmp(&b.mod_id).then_with(|| a.version.cmp(&b.version)));
    entries
        .into_iter()
        .map(|e| format!("{}@{}", e.mod_id, e.version))
        .collect::<Vec<_>>()
        .join(",")
}

fn format_startup_banner(
    version: &str,
    os_arch: &str,
    features: &str,
    settings_dir: &Path,
    mods_summary: &str,
    transport: &str,
) -> String {
    format!(
        "startup version={version} os={os_arch} features={features} settings={} mods={mods_summary} transport={transport}",
        diag::redact_path(settings_dir)
    )
}

fn format_net_log_header(
    version: &str,
    os_arch: &str,
    features: &str,
    transport: &str,
    settings_dir: &Path,
) -> String {
    format!(
        "# SESSION version={version} os={os_arch} features={features} transport={transport} settings={}",
        diag::redact_path(settings_dir)
    )
}

fn panic_payload_text(info: &std::panic::PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

fn install_panic_hook() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info.location().map_or_else(
            || "unknown".to_owned(),
            |loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()),
        );
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("<unnamed>");
        let payload = panic_payload_text(info);
        let headline = format!("thread '{thread_name}' panicked at {location}: {payload}");
        let written = diag::write_crash_report(None, &headline, None, true);
        prev(info);
        if let Some(path) = written {
            let _ = writeln!(
                io::stderr(),
                "d2r-client: crash report written to {}",
                diag::redact_path(&path)
            );
        }
        diag::async_output::flush_report(); // A panic that aborts ends the process here
    }));
}

#[cfg(test)]
mod panic_hook_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn startup_banner_formats_fields_and_redacts_home_dir() {
        let dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join(".d2r-client"))
            .unwrap_or_else(|| PathBuf::from("/tmp/.d2r-client"));
        let banner = format_startup_banner(
            "0.1.0",
            "linux/x86_64",
            "world,quic",
            &dir,
            "none",
            "tcp",
        );
        assert!(banner.contains("version=0.1.0"), "{banner}");
        assert!(banner.contains("os=linux/x86_64"), "{banner}");
        assert!(banner.contains("features=world,quic"), "{banner}");
        assert!(banner.contains("mods=none"), "{banner}");
        assert!(banner.contains("transport=tcp"), "{banner}");
        if std::env::var_os("HOME").is_some() || std::env::var_os("USERPROFILE").is_some() {
            assert!(banner.contains("settings=~/.d2r-client") || banner.contains("settings=~\\.d2r-client"), "{banner}");
        }
    }

    #[test]
    fn net_log_header_formats_session_fields_and_redacts_home_dir() {
        let dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join(".d2r-client"))
            .unwrap_or_else(|| PathBuf::from("/tmp/.d2r-client"));
        let header = format_net_log_header("0.1.0", "linux/x86_64", "world,quic", "quic-only", &dir);
        assert!(header.starts_with("# SESSION "), "{header}");
        assert!(header.contains("version=0.1.0"), "{header}");
        assert!(header.contains("os=linux/x86_64"), "{header}");
        assert!(header.contains("features=world,quic"), "{header}");
        assert!(header.contains("transport=quic-only"), "{header}");
        if std::env::var_os("HOME").is_some() || std::env::var_os("USERPROFILE").is_some() {
            assert!(header.contains("settings=~/.d2r-client") || header.contains("settings=~\\.d2r-client"), "{header}");
        }
    }

    #[test]
    fn panic_hook_writes_redacted_crash_report_and_prunes_to_ten_in_subprocess() {
        const CHILD_ENV: &str = "D2R_TEST_PANIC_SUBPROCESS";
        const DIR_ENV: &str = "D2R_TEST_PANIC_DIR";

        if std::env::var_os(CHILD_ENV).is_some() {
            let dir = PathBuf::from(std::env::var_os(DIR_ENV).expect("panic test dir"));
            diag::set_settings_dir(dir);
            install_panic_hook();
            diag::update_context(|ctx| {
                ctx.version = "0.1.0-test".to_owned();
                ctx.transport = "tcp".to_owned();
            });
            diag::record(
                diag::Category::Lifecycle,
                diag::Level::Info,
                "pre-panic token=secret_breadcrumb",
            );
            panic!(
                "boom password=super_secret_pw email=alice@example.com peer=203.0.113.9:6112 cookie=RAWSECRET"
            );
        }

        let dir = std::env::temp_dir().join(format!("d2r-panic-hook-test-{}", std::process::id()));
        let logs = dir.join("logs");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&logs).unwrap();

        for i in 1..=11u32 {
            let old = logs.join(format!("crash-20260101-0000{i:02}.log"));
            std::fs::write(&old, format!("older crash {i}\n")).unwrap();
        }

        let exe = std::env::current_exe().expect("test binary path");
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "panic_hook_tests::panic_hook_writes_redacted_crash_report_and_prunes_to_ten_in_subprocess",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env(DIR_ENV, &dir)
            .output()
            .expect("spawn panic child");

        assert!(!output.status.success(), "child should exit non-zero on panic");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("panicked at"), "previous panic hook missing: {stderr}");
        assert!(
            stderr.contains("d2r-client: crash report written to "),
            "missing crash report stderr notice: {stderr}"
        );

        let mut crash_files: Vec<PathBuf> = std::fs::read_dir(&logs)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("crash-") && n.ends_with(".log"))
            })
            .collect();
        crash_files.sort();
        assert_eq!(crash_files.len(), 10, "expected pruning to 10 files: {crash_files:?}");

        let newest = crash_files
            .iter()
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with("crash-20260101-"))
            })
            .expect("new panic crash report present");
        let body = std::fs::read_to_string(newest).unwrap();
        assert!(body.contains("=== d2r-client crash report ==="), "{body}");
        assert!(body.contains("kind: panic"), "{body}");
        assert!(body.contains("boom"), "{body}");
        assert!(body.contains("--- context ---"), "{body}");
        assert!(body.contains("--- breadcrumbs ---"), "{body}");
        assert!(body.contains("--- backtrace ---"), "{body}");
        assert!(!body.contains("super_secret_pw"), "{body}");
        assert!(!body.contains("alice@example.com"), "{body}");
        assert!(!body.contains("203.0.113.9"), "{body}");
        assert!(!body.contains("RAWSECRET"), "{body}");
        assert!(!body.contains("secret_breadcrumb"), "{body}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let mut args: Vec<_> = env::args().skip(1).collect();
    let StartupFlags { realm_preset, mods: mods_config, ownership: ownership_config, realm_proof: realm_proof_cli } =
        parse_startup_flags(&mut args)?;
    realm_ui::online_handoff::set_mods_startup(&mods_config);
    ruleset::apply_startup_args(&mut args)?;
    if args.first().map(String::as_str) == Some("realm-proof-demo") {
        if !realm_proof_cli.is_empty() {
            return Err("realm-proof-demo generates an ephemeral test fixture and takes no --realm-proof-* flags".into());
        }
        return realm_proof::run_demo().map(|()| false);
    }
    realm_proof::initialize(&realm_proof_cli)?;
    let test_drivers = args.first().is_some_and(|arg| arg == "play" || arg == "realm")
        && args.last().is_some_and(|arg| arg == "--test-drivers");
    if test_drivers {
        args.pop();
    }
    // Validate before the stable-path relaunch, asset preparation or any worker. The
    // relaunch forwards the original OS arguments, including the explicit switch.
    let realm_options = if ruleset::native_realm() {
        Some(realm_ui::native_realm_options(&args[1..])?)
    } else if ruleset::d2r() {
        Some(realm_ui::d2r_options(&args[1..])?)
    } else if ruleset::rust_gateway() {
        Some(realm_ui::rust_gateway_options(&args[1..])?)
    } else if args.first().map(String::as_str) == Some("realm") && !args[1..].iter().any(|a| a == "--help") {
        Some(realm_ui::classic_realm_options(&args[1..])?)
    } else {
        None
    };
    // A stage recording's window size, dump folder and HUD switch, before any thread exists.
    offline_stage::early_env(&env::args().collect::<Vec<_>>());
    // One program path on every start, so the driver's compiled pipelines survive a new folder.
    #[cfg(windows)]
    stablepath::enter();
    ui::boot::settings_folder(); // ~/.d2r-client, older folders copied once
    let settings_dir = d2r_ui::options::store::file::settings_dir()
        .unwrap_or_else(|| d2r_ui::options::store::file::settings_place().fallback());
    diag::set_settings_dir(settings_dir.clone());
    install_panic_hook();
    diag::os_crash::install();
    #[cfg(feature = "world")]
    hang_report::install();
    let os_arch = format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH);
    let features = compiled_features();
    let initial_mods = if mods_config.disabled { "disabled" } else { "pending" };
    let initial_transport = realm_proof::transport_policy().as_str().to_owned();
    let redacted_settings_dir = diag::redact_path(&settings_dir);
    diag::update_context(|ctx| {
        ctx.version = env!("CARGO_PKG_VERSION").to_owned();
        ctx.os_arch = os_arch.clone();
        ctx.features = features.clone();
        ctx.settings_dir = redacted_settings_dir;
        ctx.mods = initial_mods.to_owned();
        ctx.transport = initial_transport;
    });
    // The DXIL and particle pair caches, set before any thread exists.
    #[cfg(d2r_world_host)]
    // SAFETY: no other thread exists yet.
    unsafe {
        d2r_render::world_host::client::WorldScene::process_caches()
    };
    #[cfg(d2r_world_host)]
    {
        gpu_loss::watch();
        if let Some(line) = d2r_render::dred::arm(&d2r_render::dred::default_dir()) {
            println!("{line}");
        }
    }
    // The class-independent item effects (Fallen torch flame) run from the engine in this hostless
    // world scene (no ES dependency). D2R_CLIENT_ITEM_FX=0 keeps the torch model without its flame.
    #[cfg(feature = "world")]
    d2r_render::world_host::item_fx::use_engine_item_fx();
    // The Bestiary render view draws Stone and the live Chaos Sanctuary in this process on the world's
    // device; its stage child (the camp stand-in, the cached stage ladder) is this executable's `bestiary-stage` verb
    // (d2r-bestiary-view::stage). D2R_BESTIARY_STAGE=0 keeps the Stone floor only.
    // The Bestiary's sound (the viewer's audio) is hosted on the client's mixer
    // (item_sounds::open_output); it never opens a device of its own.
    #[cfg(feature = "world")]
    d2r_bestiary_view::audio::host(None);
    ui::boot::early_exports(); // The stored Video options for the world host, before any thread
    #[cfg(d2r_world_host)]
    stop::watch(); // Only with D2R_STOP_FILE set (capped runners)
    #[cfg(all(d2r_world_host, any(windows, target_os = "linux")))]
    {
        d2r_render::workers::register_allocator_hooks(
            d2r_client_core::allocator_trim::collect_current_thread,
            d2r_client_core::allocator_trim::trim_on_helper_force,
        );
        d2r_client_core::allocator_trim::start(); // Opt in with D2R_ALLOC_TRIM=2000 for a two-second period.
    }
    if test_drivers {
        if args.first().is_some_and(|arg| arg == "realm") {
            play::REALM_TEST_DRIVERS.store(true, std::sync::atomic::Ordering::Relaxed); // tcpip-mp 1212
        }
        #[cfg(all(windows, feature = "world"))]
        joinbench::profile_session();
        mods::devtools::stdio::start();
        presentation::arm_hand(); // The unattended mouse hand (D2R_HAND)
    }
    if args == ["--version"] {
        println!("{} {}", env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
        return Ok(false);
    }
    if args.is_empty() || args == ["--help"] {
        println!("Usage: d2r-client <play|attach> ADDRESS GAME_HASH GAME_TOKEN CLASS CHARACTER");
        println!("       d2r-client --ui-preview | --version");
        println!("       d2r-client realm [--server HOST] [--require-email] [--registration-url HTTPS_URL] [--credentials-stdin]");
        println!("       d2r-client --rust-gateway realm --server HOST (1.14d rules, Rust gateway only)");
        println!("       d2r-client --rust-gateway --d2r [--realm-terror-zones] [--shared-stash] realm --server 127.0.0.1 (3.4 private realm, build 95032)");
        println!("       d2r-client [--d2r [--shared-stash]] realm [--server-exe PATH] [--server-data-dir DIR] (offline TCP/IP, 1.14d by default, 3.4 with --d2r)");
        println!("       d2r-client cinema [--credits] [--check DIR]");
        println!("       d2r-client bestiary3d --check DIR [--monsters ID,ID,...] [--stage-only] (feature world)");
        println!("       d2r-client stage SCENE.json --out DIR [--hud] (feature world: offline effect stage, tools/stage)");
        println!("       d2r-client prepare-casts (feature world: converts this package's skill effects, no window)");
        println!("       d2r-client realm-proof-demo (pure-Rust bnet-crypt-vm + TLS 1.3 self-test; zero game files or credentials)");
        println!("       Optional: --realm-proof-ca PATH");
        println!("                 [--realm-proof-server-name HOST] [--realm-proof-profile extended-114d|d2r]");
        println!("                 (explicit opt-in TLS 1.3 + session-bound realm eligibility proof on D2GS game joins)");
        println!("       QUIC realm (build with --features quic): [--quic-only] [--realm-ca-cert PATH]... [--realm-spki-pin HEX]...");
        println!("                 (D2R_REALM_TRANSPORT=quic-only, D2R_REALM_CA_CERT=PATH; gateway trust is the realm CA root)");
        println!("                 play/attach: [--quic-only] --node-fp HEX --node IP:PORT... (own QUIC endpoint, pinned game node)");
        println!("       Realm preset: --realm-preset PATH (or D2R_REALM_PRESET=PATH) names a realm.json; the offline window then enables its Online tab");
        println!("                 D2R_REALM_SPKI_PINS=HEX[,HEX...] (comma-separated 64-hex SPKI pins, like --realm-spki-pin)");
        println!("       Player entries verify the Battle.net Diablo II: Resurrected ClientSdk cookie (login check).");
        println!("                 Windows: reads cookie.bin, MachineGuid and the game drive volume serial automatically.");
        println!("                 Linux/macOS: pass --cookie-path PATH, --machine-guid GUID and --volume-serial HEX.");
        println!("       Optional: --cookie-path PATH (override the cookie location on any platform)");
        println!("                 --machine-guid GUID (36-char hyphenated hex GUID without braces; override on any platform)");
        println!("                 --volume-serial HEX (8-digit hex volume serial: XXXXXXXX or XXXX-XXXX, optional 0x prefix; override on any platform)");
        println!("       Legacy (metadata only, not the gate): --realm-proof-test-profile, --ownership-path PATH");
        println!("                 (ACCOUNT_TS / Wine user.reg / Steam appmanifest_2536520.acf; superseded by the cookie signature check)");
        println!("Enter the decimal game ticket returned by MCP_JOINGAME.");
        println!("Commands: walk X Y, run X Y, skill ID, cast X Y, cast-on TYPE ID, read, hud, items, monsters, quit.");
        return Ok(false);
    }
    #[cfg(feature = "world")]
    if args.first().map(String::as_str) == Some(d2r_bestiary_view::stage::VERB) {
        // cinema: the Bestiary backdrop stage child (spawned by the render view, viewer child arguments)
        std::process::exit(d2r_bestiary_view::stage::child_main(&args[1..]));
    }
    mods::initialize(&mods_config)?;
    mods_ui::configure_runtime(&mods_config);
    // The preset reads the enabled mods and must be known before the first QUIC activation, which the process keeps
    realm_ui::online_preset::initialize(realm_preset)?;
    if let Some(gateway_server) = plan_online_quic_target(&args, realm_options.as_ref()) {
        let preset_defaults = realm_ui::preset_quic_defaults(gateway_server)?;
        realm_proof::activate_online_quic_with_preset(gateway_server, preset_defaults.as_ref())?;
    }
    let active_mods = format_active_mods(&mods_config);
    let transport = realm_proof::transport_policy().as_str().to_owned();
    diag::update_context(|ctx| {
        ctx.mods = active_mods.clone();
        ctx.transport = transport.clone();
    });
    let banner = format_startup_banner(
        env!("CARGO_PKG_VERSION"),
        &os_arch,
        &features,
        &settings_dir,
        &active_mods,
        &transport,
    );
    diag::emit_stderr(diag::Category::Lifecycle, diag::Level::Info, &banner);
    diag::net_log::set_header(format_net_log_header(
        env!("CARGO_PKG_VERSION"),
        &os_arch,
        &features,
        &transport,
        &settings_dir,
    ));
    let startup_store = d2r_ui::options::store::Store::load(
        Box::new(d2r_ui::options::store::file::FileBackend::user()),
        |k| std::env::var(k).ok(),
    );
    ui::live::sync_diag_options_store(&startup_store);
    #[cfg(feature = "world")]
    if args.first().map(String::as_str) == Some("bestiary3d") {
        return bestiary_check::run(&args[1..]).map(|()| false); // cinema: headless check of the Bestiary render view
    }
    // The player entries run the startup Battle.net login check first; headless checks and test drivers do not.
    // Child `play`/`attach` processes also run it when realm proof is enabled so `PreparedLogin` is ready for join.
    let checked_run = test_drivers || args.iter().any(|arg| arg == "--check");
    let player_entry = matches!(args.first().map(String::as_str), Some("realm" | "cinema" | "--ui-preview"));
    let proof_ticket_entry = matches!(args.first().map(String::as_str), Some("play" | "attach"))
        && (realm_proof::active_config().is_some() || realm_proof::quic_proof_wanted());
    if (player_entry && !checked_run) || proof_ticket_entry {
        // Default: verify the Battle.net Diablo II: Resurrected ClientSdk cookie via `prepare_cookie`
        // (fail-closed, does not start without a valid cookie). The legacy ACCOUNT_TS / Steam
        // metadata check runs only when the isolated opt-in test profile is explicitly selected.
        if ownership_config.is_test_profile() {
            ownership_check::require_with_config(&ownership_config)?;
        } else {
            cookie_check::require(
                realm_proof_cli.login.cookie_path.as_deref(),
                realm_proof_cli.login.machine_guid.as_deref(),
                realm_proof_cli.login.volume_serial.as_deref(),
            )?;
        }
    }
    if args.first().map(String::as_str) == Some("cinema") {
        return cinema::run(&args[1..]).map(|()| false); // cinema
    }
    #[cfg(all(windows, feature = "world"))]
    if args.first().map(String::as_str) == Some("join-bench") {
        return joinbench::run(&args[1..]).map(|()| false); // Headless join timing
    }
    #[cfg(d2r_world_host)]
    if args.first().map(String::as_str) == Some(offline_stage::VERB) {
        return offline_stage::run(&args[1..]).map(|()| false); // The offline effect stage
    }
    #[cfg(all(windows, feature = "world"))]
    if args.first().map(String::as_str) == Some("frame-bench") {
        return frame_bench::run(&args[1..]).map(|()| false);
    }
    #[cfg(all(windows, feature = "world"))]
    if args.first().map(String::as_str) == Some("realm-replay") {
        return realm_replay::run(&args[1..]).map(|()| false);
    }
    #[cfg(feature = "world")]
    if args.first().map(String::as_str) == Some("loadscreen-check") {
        return loadscreen::check(&args[1..]).map(|()| false); // Headless frames of the loading panel
    }
    #[cfg(feature = "world")]
    if args.first().map(String::as_str) == Some(prepare::VERB) {
        return prepare::run(&args[1..]).map(|()| false); // The skill effect entry, headless, then exit
    }
    if args.first().map(String::as_str) == Some("realm") {
        return match realm_options {
            Some(options) => realm_ui::open(options),
            None => realm_ui::run(&args[1..]),
        };
    }
    if args.first().map(String::as_str) == Some("lobby-shots") {
        return realm_ui::lobby_shots::run(&args[1..]).map(|()| false); // Headless GPU frames of the lobby screens
    }
    if args == ["--ui-preview"] {
        play::open_assets()?;
        presentation::run_offline(presentation::Config::default())?;
        return Ok(false);
    }

    let [verb, address, hash, token, class, character] = args.as_slice() else {
        return Err("use --help for usage".into());
    };
    if verb != "attach" && verb != "play" {
        return Err("use --help for usage".into());
    }
    let character_class = classic_character_class(class.parse()?)?;
    if verb == "play" {
        play::open_assets()?;
    } else {
        d2r_assets::gamefiles::init_from_env()?;
    }
    let logon = GameLogon {
        game_hash: hash.parse()?,
        game_token: token.parse()?,
        character_class,
        locale: 0,
        character_name: character,
    };
    // Connect D2GS before `ClientWorld::new` so `casc-preopen` (`open_storage`)
    // overlaps the ~185 ms TCP+logon handshake instead of blocking `[main]` on `actinfo.txt`
    // (`D2R_CONNECT_OVERLAP=0`: legacy serial order).
    let connect_overlap = std::env::var("D2R_CONNECT_OVERLAP").map_or(true, |v| v.trim() != "0");
    let proof_cfg = realm_proof::active_config();
    // A launch with --node-fp and --node dials the node over QUIC from its own endpoint; the address argument is then unused.
    let quic_target = realm_proof::quic_startup_target()?;
    let policy = realm_proof::transport_policy();
    let (mut world, mut session) = if connect_overlap {
        let session = realm_proof::connect_realm_classic_routed(
            policy,
            address.parse::<SocketAddr>()?,
            &logon,
            Duration::from_secs(5),
            proof_cfg.as_deref(),
            quic_target.as_ref(),
        )?;
        let world = world::ClientWorld::new(character);
        (world, session)
    } else {
        let world = world::ClientWorld::new(character);
        let session = realm_proof::connect_realm_classic_routed(
            policy,
            address.parse::<SocketAddr>()?,
            &logon,
            Duration::from_secs(5),
            proof_cfg.as_deref(),
            quic_target.as_ref(),
        )?;
        (world, session)
    };
    println!(
        "D2GS LoadSuccess, expansion={}, difficulty={}",
        session.flags.expansion, session.flags.difficulty
    );
    // The quest record and status the server sends are this game's difficulty (`ClientWorld::set_difficulty`).
    world.set_difficulty(session.flags.difficulty);
    // Both `play` and `attach` join through a realm game ticket (GameLogon 0x68 with the MCP_JOINGAME hash and
    // token): a realm game, which the quest log shows as multiplayer (collide `ClientWorld::multiplayer`).
    // There is no single player path here; a client without an established session mode keeps it unknown.
    world.set_session_mode(world::SessionMode::RealmGame);
    if verb == "play" {
        // Only the graphical ticket entry owns this invitation. The offline stage
        // also runs a presenter, but never comes through this branch.
        let played = play::run(session, world, test_drivers)?;
        if played && env::var_os(realm_link::ENV).is_some() {
            println!("{}", realm_ui::GAME_COMPLETED);
        }
        let prompt_on_exit = cfg!(all(feature = "world", not(test)))
            && played
            && direct_prompt_allowed(test_drivers, |name| env::var_os(name).is_some());
        return Ok(prompt_on_exit);
    }
    // `D2R_MOVE_SCRIPT=bloodmoor[:IDLE_SECONDS]` (or `watch:S` / `past:S`, the duo) runs the headless movement check
    // (`play::movement::script`) instead of the console.
    if let Ok(plan) = std::env::var("D2R_MOVE_SCRIPT") {
        if play::movement::duo::plan(&plan).is_some() {
            return play::movement::duo::run(session, world, &plan).map(|()| false);
        }
        if play::movement::hold::plan(&plan).is_some() {
            return play::movement::hold::run(session, world, &plan).map(|()| false);
        }
        return play::movement::script::run(session, world, &plan).map(|()| false);
    }
    // `D2R_PANELS_SCRIPT=1` runs the headless panels live check (`presentation::panels::live`).
    if std::env::var_os(presentation::panels::live::ENV).is_some() {
        return presentation::panels::live::run(session, world).map(|()| false);
    }
    // `D2R_CLIENT_UI_SCRIPT=menu` runs the headless menu check (`ui::script`).
    if let Ok(plan) = std::env::var("D2R_CLIENT_UI_SCRIPT") {
        return ui::script::run(session, world, &plan).map(|()| false);
    }
    // `D2R_WIRE_CONSOLE=1` runs the headless wire live check (`wire::console`).
    if std::env::var_os("D2R_WIRE_CONSOLE").is_some() {
        return wire::console::run(session, world).map(|()| false);
    }
    loop {
        let event = session
            .next_world_event()?
            .ok_or("D2GS closed before world entry")?;
        world.apply(&event);
        drain_console_events(&mut world);
        if matches!(event, WorldEvent::LoadComplete) {
            println!("D2GS world loaded.");
            break;
        }
        if !matches!(event, WorldEvent::Other(_)) {
            println!("{event:?}");
        }
    }
    for line in io::stdin().lock().lines() {
        let line = line?;
        let words: Vec<_> = line.split_whitespace().collect();
        let pos = |x: &str, y: &str| -> Result<Position, std::num::ParseIntError> {
            Ok(Position {
                x: x.parse()?,
                y: y.parse()?,
            })
        };
        let command = match words.as_slice() {
            [] => continue,
            ["walk", x, y] => Command::Walk(pos(x, y)?),
            ["run", x, y] => Command::Run(pos(x, y)?),
            ["cast", x, y] => Command::CastAt(pos(x, y)?),
            ["cast-on", kind, id] => Command::CastOn {
                unit_type: kind.parse()?,
                unit_id: id.parse()?,
            },
            ["skill", id] => Command::SelectSkill {
                id: id.parse()?,
                hand: SkillHand::Right,
                source: u32::MAX,
            },
            ["read"] => {
                let Some(event) = session.next_world_event()? else {
                    return Ok(false);
                };
                world.apply(&event);
                drain_console_events(&mut world);
                println!("{event:?}");
                continue;
            }
            ["hud"] => {
                println!("{:?}", world.hud);
                continue;
            }
            ["monsters"] => {
                for unit in world.monsters.rows() {
                    println!("{}  {}  {}  ({}, {})", unit.id.0, unit.label(),
                        unit.entity_path().unwrap_or("unresolved model"), unit.position.x, unit.position.y);
                }
                continue;
            }
            ["items"] => {
                for item in &world.items.view().items {
                    println!("{}  {}  {:?}  {}", item.id, item.label, item.location,
                        item.art.as_deref().unwrap_or("unresolved icon"));
                }
                continue;
            }
            ["quit"] => break,
            _ => {
                eprintln!("Unknown command. Use walk, run, skill, cast, cast-on, read, hud, items, monsters, or quit.");
                continue;
            }
        };
        session.send(command)?;
    }
    session.send(Command::Leave)?;
    realm_proof::finish_quic_leave(&mut session);
    Ok(false)
}

fn drain_console_events(world: &mut world::ClientWorld) {
    for note in world.items.take_notes().into_iter().chain(world.monsters.take_notes()) {
        eprintln!("{note}");
    }
    world.items.take_transitions();
}
