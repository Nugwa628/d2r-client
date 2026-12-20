//! The online hand-off: the offline window starts a fresh `d2r-client` with the realm preset's explicit online
//! argv, closes, waits for the child and exits with its code (rules, QUIC and realm-proof settings are process-wide).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use super::online_preset::RealmPreset;
use crate::realm_proof::{HandoffQuicPlan, LoginDeviceArgs, QuicPresetDefaults};
use d2_transport::TransportPolicy;

const TRANSPORT_ENV: &str = "D2R_REALM_TRANSPORT";

/// Variables the child must not inherit: the parent's choices travel as explicit flags (Lane A `REALM_SCRUB_ENV` plus
/// the pin list and the preset path).
pub const HANDOFF_SCRUB_ENV: [&str; 6] = [
    TRANSPORT_ENV,
    "D2R_REALM_CA_CERT",
    "D2R_REALM_PASSWORD",
    "D2R_REALM_GAME_PASSWORD",
    "D2R_REALM_SPKI_PINS",
    "D2R_REALM_PRESET",
];

static ARMED: Mutex<Option<HandoffLaunch>> = Mutex::new(None);
static MODS_STARTUP: OnceLock<HandoffMods> = OnceLock::new();

/// The mods setting the child starts with: always exactly one of `--mods-dir DIR` or `--no-mods`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffMods {
    Dir(PathBuf),
    Disabled,
}

impl HandoffMods {
    fn from_config(config: &crate::mods::ModsStartupConfig) -> Self {
        config.effective_dir().map_or(Self::Disabled, Self::Dir)
    }
}

/// The child to start: its argv and, when flags cannot carry the parent's transport, the one transport variable to set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffLaunch {
    pub args: Vec<OsString>,
    pub transport_env_override: Option<&'static str>,
}

/// Everything the child needs from this process, besides the preset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffContext {
    pub shared_stash: bool,
    pub login_device_args: LoginDeviceArgs,
    pub proof_args: Vec<String>,
    pub mods: HandoffMods,
    /// The preset file that won at start-up (`--realm-preset` or `D2R_REALM_PRESET`); `None` for a mod sidecar.
    pub preset_path: Option<PathBuf>,
}

impl HandoffContext {
    /// This process's rules, login device flags, realm-proof flags and mods setting.
    pub fn from_process() -> Self {
        let mods = MODS_STARTUP
            .get()
            .cloned()
            .unwrap_or_else(|| HandoffMods::from_config(&crate::mods::ModsStartupConfig::default()));
        Self {
            shared_stash: crate::ruleset::shared_stash(),
            login_device_args: crate::realm_proof::login_device_args(),
            proof_args: crate::realm_proof::pending_child_proof_args(),
            mods,
            preset_path: super::online_preset::active_source_file().map(Path::to_path_buf),
        }
    }
}

/// Records this process's mods start-up flags once, for the argv of a later hand-off.
pub fn set_mods_startup(config: &crate::mods::ModsStartupConfig) {
    let _ = MODS_STARTUP.set(HandoffMods::from_config(config));
}

/// The child's launch for `preset`: the QUIC transport resolved from the parent's CLI, environment and the preset.
/// Nothing is activated, so an offline game keeps its settings.
pub fn prepare(preset: &RealmPreset) -> Result<HandoffLaunch, String> {
    let defaults = QuicPresetDefaults::new(preset.quic_only, preset.ca_cert.clone(), &preset.spki_pins)?;
    let plan = crate::realm_proof::plan_handoff_quic(Some(&defaults))?;
    Ok(launch(preset, &HandoffContext::from_process(), &plan))
}

/// Queues the child's launch; the window's exit path starts it (see [`run_if_armed`]).
pub fn arm(launch: HandoffLaunch) {
    *ARMED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(launch);
}

/// The armed launch, once.
pub fn take() -> Option<HandoffLaunch> {
    ARMED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take()
}

/// The argv plus the transport variable the child needs for the resolved `quic_plan`.
pub fn launch(preset: &RealmPreset, ctx: &HandoffContext, quic_plan: &HandoffQuicPlan) -> HandoffLaunch {
    HandoffLaunch { args: args(preset, ctx, quic_plan), transport_env_override: transport_env_override(preset, quic_plan) }
}

/// `--quic-only` carries only the quic-only policy; dual, and tcp against a quic-only preset, travel as the variable.
fn transport_env_override(preset: &RealmPreset, quic_plan: &HandoffQuicPlan) -> Option<&'static str> {
    match quic_plan.policy {
        TransportPolicy::Dual => Some("dual"),
        TransportPolicy::Tcp if preset.quic_only => Some("tcp"),
        TransportPolicy::Tcp | TransportPolicy::QuicOnly => None,
    }
}

/// The child's argv in Lane A's `client_args_online` order.
pub fn args(preset: &RealmPreset, ctx: &HandoffContext, quic_plan: &HandoffQuicPlan) -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::new();
    let mut push = |s: &str| out.push(OsString::from(s));
    if preset.rust_gateway {
        push("--rust-gateway");
    }
    if preset.d2r {
        push("--d2r");
        if ctx.shared_stash {
            push("--shared-stash");
        }
    }
    for token in ctx.login_device_args.to_cli_args().iter().chain(&ctx.proof_args) {
        push(token);
    }
    if quic_plan.policy == TransportPolicy::QuicOnly {
        push("--quic-only");
    }
    if quic_plan.policy != TransportPolicy::Tcp {
        for ca in &quic_plan.ca_certs {
            out.push("--realm-ca-cert".into());
            out.push(ca.as_os_str().to_owned());
        }
        for pin in &quic_plan.spki_pins_hex {
            out.push("--realm-spki-pin".into());
            out.push(pin.into());
        }
    }
    // The file that won in this process wins again in the child, so a mod's sidecar cannot replace it.
    if let Some(path) = &ctx.preset_path {
        out.push("--realm-preset".into());
        out.push(path.as_os_str().to_owned());
    }
    match &ctx.mods {
        HandoffMods::Dir(dir) => {
            out.push("--mods-dir".into());
            out.push(dir.as_os_str().to_owned());
        }
        HandoffMods::Disabled => out.push("--no-mods".into()),
    }
    out.extend(["realm", "--server"].map(OsString::from));
    out.push(preset.server().into());
    out
}

/// The child process: the explicit argv, no intro, none of the parent's realm secrets or transport choices, and only
/// the resolved transport variable the launch asks for.
pub fn build_command(exe: &Path, launch: &HandoffLaunch) -> Command {
    let mut command = Command::new(exe);
    command.args(&launch.args).env("D2R_CLIENT_INTRO", "0");
    for key in HANDOFF_SCRUB_ENV {
        command.env_remove(key);
    }
    if let Some(transport) = launch.transport_env_override {
        command.env(TRANSPORT_ENV, transport);
    }
    command
}

/// Starts the armed child and waits for it; the exit code is the child's. `None` when nothing is armed.
pub fn run_if_armed() -> Option<i32> {
    let launch = take()?;
    d2r_assets::gamefiles::trim_mem_cache(0);
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("d2r-client: online hand-off: cannot find the client program: {e}");
            return Some(1);
        }
    };
    match build_command(&exe, &launch).spawn().and_then(|mut child| child.wait()) {
        Ok(status) => Some(status.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("d2r-client: online hand-off failed: {e}");
            Some(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn strs(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    fn pin(c: &str) -> String {
        c.repeat(32)
    }

    fn plan_for(preset: &RealmPreset) -> HandoffQuicPlan {
        HandoffQuicPlan {
            policy: if preset.quic_only { TransportPolicy::QuicOnly } else { TransportPolicy::Tcp },
            ca_certs: preset.ca_cert.clone().into_iter().collect(),
            spki_pins_hex: preset.spki_pins.clone(),
        }
    }

    fn preset_args(preset: &RealmPreset, ctx: &HandoffContext) -> Vec<OsString> {
        args(preset, ctx, &plan_for(preset))
    }

    fn preset() -> RealmPreset {
        RealmPreset {
            name: String::new(),
            host: "realm.example.invalid".into(),
            port: Some(6112),
            rust_gateway: true,
            d2r: true,
            quic_only: true,
            ca_cert: Some(PathBuf::from("/opt/example/data/realm/realm-ca-0123456789abcdef.pem")),
            spki_pins: vec![pin("11"), pin("22")],
        }
    }

    fn device() -> LoginDeviceArgs {
        LoginDeviceArgs {
            cookie_path: Some(PathBuf::from("/opt/example/cookie.bin")),
            machine_guid: Some("00112233-4455-6677-8899-aabbccddeeff".into()),
            volume_serial: Some("1234ABCD".into()),
        }
    }

    fn ctx() -> HandoffContext {
        HandoffContext {
            shared_stash: true,
            login_device_args: device(),
            proof_args: Vec::new(),
            mods: HandoffMods::Dir(PathBuf::from("/opt/example/client/mods")),
            preset_path: None,
        }
    }

    fn launch_of(argv: Vec<OsString>) -> HandoffLaunch {
        HandoffLaunch { args: argv, transport_env_override: None }
    }

    fn golden() -> Vec<String> {
        [
            "--rust-gateway", "--d2r", "--shared-stash",
            "--cookie-path", "/opt/example/cookie.bin",
            "--machine-guid", "00112233-4455-6677-8899-aabbccddeeff",
            "--volume-serial", "1234ABCD",
            "--quic-only", "--realm-ca-cert", "/opt/example/data/realm/realm-ca-0123456789abcdef.pem",
            "--realm-spki-pin", &pin("11"), "--realm-spki-pin", &pin("22"),
            "--mods-dir", "/opt/example/client/mods",
            "realm", "--server", "realm.example.invalid:6112",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn matches_the_launcher_golden_vector() {
        let argv = strs(&preset_args(&preset(), &ctx()));
        assert_eq!(argv.len(), 21);
        assert_eq!(argv, golden());
    }

    #[test]
    fn no_mods_replaces_the_mods_dir() {
        let ctx = HandoffContext { mods: HandoffMods::Disabled, ..ctx() };
        let mut want = golden();
        let at = want.iter().position(|t| t == "--mods-dir").unwrap();
        want.splice(at..at + 2, ["--no-mods".to_owned()]);
        assert_eq!(strs(&preset_args(&preset(), &ctx)), want);
    }

    #[test]
    fn classic_rules_omit_d2r_and_shared_stash() {
        let preset = RealmPreset { d2r: false, ..preset() };
        let argv = strs(&preset_args(&preset, &ctx()));
        assert!(argv.iter().all(|t| t != "--d2r" && t != "--shared-stash"), "{argv:?}");
        assert_eq!(argv[0], "--rust-gateway");
        assert_eq!(argv[1], "--cookie-path");
        let preset = RealmPreset { rust_gateway: false, d2r: true, ..preset };
        let ctx = HandoffContext { shared_stash: false, ..ctx() };
        let argv = strs(&preset_args(&preset, &ctx));
        assert_eq!(&argv[..2], ["--d2r", "--cookie-path"]);
    }

    #[test]
    fn tcp_only_preset_emits_no_quic_flags() {
        let preset = RealmPreset { quic_only: false, ..preset() };
        let argv = strs(&preset_args(&preset, &ctx()));
        for flag in ["--quic-only", "--realm-ca-cert", "--realm-spki-pin"] {
            assert!(!argv.iter().any(|t| t == flag), "{flag} in {argv:?}");
        }
        assert_eq!(argv[argv.len() - 5..], ["--mods-dir", "/opt/example/client/mods", "realm", "--server", "realm.example.invalid:6112"]);
    }

    #[test]
    fn quic_only_without_a_ca_or_pins_emits_the_bare_flag() {
        let preset = RealmPreset { ca_cert: None, spki_pins: Vec::new(), ..preset() };
        let argv = strs(&preset_args(&preset, &ctx()));
        let at = argv.iter().position(|t| t == "--quic-only").unwrap();
        assert_eq!(argv[at + 1], "--mods-dir");
    }

    #[test]
    fn proof_args_follow_the_device_flags_and_precede_quic() {
        let ctx = HandoffContext { proof_args: vec!["--realm-proof-profile".into(), "d2r".into()], ..ctx() };
        let argv = strs(&preset_args(&preset(), &ctx));
        let at = argv.iter().position(|t| t == "--realm-proof-profile").unwrap();
        assert_eq!(argv[at - 2..at], ["--volume-serial", "1234ABCD"]);
        assert_eq!(argv[at + 1], "d2r");
        assert_eq!(argv[at + 2], "--quic-only");
        let no_proof = strs(&preset_args(&preset(), &HandoffContext { proof_args: Vec::new(), ..ctx.clone() }));
        assert_eq!(no_proof, golden());
        let disabled = HandoffContext { proof_args: vec!["--no-realm-proof".into()], ..ctx };
        assert!(strs(&preset_args(&preset(), &disabled)).contains(&"--no-realm-proof".to_owned()));
    }

    #[test]
    fn default_port_is_omitted_from_the_server_token() {
        let preset = RealmPreset { port: None, ..preset() };
        assert_eq!(strs(&preset_args(&preset, &ctx())).last().unwrap(), "realm.example.invalid");
    }

    #[test]
    fn command_sets_the_intro_off_and_scrubs_the_realm_environment() {
        let argv = preset_args(&preset(), &ctx());
        let command = build_command(Path::new("/opt/example/d2r-client"), &launch_of(argv.clone()));
        assert_eq!(command.get_program(), OsStr::new("/opt/example/d2r-client"));
        assert_eq!(command.get_args().map(OsStr::to_owned).collect::<Vec<_>>(), argv);
        let envs: Vec<_> = command.get_envs().collect();
        assert_eq!(envs.iter().filter(|(_, v)| v.is_some()).count(), 1);
        assert!(envs.contains(&(OsStr::new("D2R_CLIENT_INTRO"), Some(OsStr::new("0")))));
        for key in HANDOFF_SCRUB_ENV {
            assert!(envs.contains(&(OsStr::new(key), None)), "{key} is not scrubbed");
        }
        assert_eq!(envs.len(), 1 + HANDOFF_SCRUB_ENV.len());
    }

    #[test]
    fn arm_then_take_returns_the_argv_once() {
        let launch = HandoffLaunch { args: vec!["realm".into()], transport_env_override: Some("dual") };
        arm(launch.clone());
        assert_eq!(take(), Some(launch));
        assert_eq!(take(), None);
        assert_eq!(run_if_armed(), None);
    }

    #[test]
    fn mods_start_up_flags_become_one_of_dir_or_no_mods() {
        use crate::mods::ModsStartupConfig;
        let dir = ModsStartupConfig { dir: Some(PathBuf::from("/opt/example/mods")), disabled: false };
        assert_eq!(HandoffMods::from_config(&dir), HandoffMods::Dir(PathBuf::from("/opt/example/mods")));
        let off = ModsStartupConfig { dir: Some(PathBuf::from("/opt/example/mods")), disabled: true };
        assert_eq!(HandoffMods::from_config(&off), HandoffMods::Disabled);
    }

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn launcher_realm_json_to_client_preset_to_handoff_argv() {
        let dir = TempDir(std::env::temp_dir().join(format!("d2r-online-handoff-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        let staged = dir.0.join("data/realm");
        std::fs::create_dir_all(&staged).unwrap();
        let cert = crate::realm_proof::EphemeralHostCertFiles::generate_in(&dir.0.join("gen")).expect("test cert");
        let ca = staged.join("realm-ca-0123456789abcdef.pem");
        std::fs::copy(cert.cert_path(), &ca).unwrap();
        let json = serde_json::json!({
            "name": "Example Realm",
            "host": "realm.example.invalid",
            "port": 6112,
            "rustGateway": true,
            "d2r": true,
            "quicOnly": true,
            "caCert": ca,
            "spkiPins": [pin("11"), pin("22")],
            "defaultMode": "offline",
        });
        let file = staged.join("realm.json");
        std::fs::write(&file, serde_json::to_vec_pretty(&json).unwrap()).unwrap();

        let preset = super::super::online_preset::load_preset_file(&file, true).expect("launcher realm.json parses");
        assert_eq!(preset.server(), "realm.example.invalid:6112");
        assert_eq!(preset.ca_cert.as_ref().unwrap().file_name(), ca.file_name());
        let ctx = HandoffContext { mods: HandoffMods::Dir(PathBuf::from("/opt/example/client/mods")), ..ctx() };
        let argv = preset_args(&preset, &ctx);
        let strs = strs(&argv);
        let mut want = golden();
        let ca_at = want.iter().position(|t| t == "--realm-ca-cert").unwrap() + 1;
        want[ca_at] = preset.ca_cert.as_ref().unwrap().to_string_lossy().into_owned();
        assert_eq!(strs, want);

        let command = build_command(Path::new("/opt/example/d2r-client"), &launch_of(argv));
        let envs: Vec<_> = command.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("D2R_CLIENT_INTRO"), Some(OsStr::new("0")))));
        for key in HANDOFF_SCRUB_ENV {
            assert!(envs.contains(&(OsStr::new(key), None)), "{key}");
        }
    }

    fn env_of(command: &Command) -> Vec<(String, Option<String>)> {
        let text = |s: &OsStr| s.to_string_lossy().into_owned();
        command.get_envs().map(|(k, v)| (text(k), v.map(text))).collect()
    }

    fn plan(policy: TransportPolicy, ca: &[&str], pins: &[String]) -> HandoffQuicPlan {
        HandoffQuicPlan { policy, ca_certs: ca.iter().map(PathBuf::from).collect(), spki_pins_hex: pins.to_vec() }
    }

    fn tcp_preset() -> RealmPreset {
        RealmPreset { quic_only: false, ca_cert: None, spki_pins: Vec::new(), ..preset() }
    }

    #[test]
    fn a_cli_quic_only_plan_keeps_quic_only_over_a_tcp_preset() {
        let quic_plan = plan(TransportPolicy::QuicOnly, &["/opt/example/cli-root.pem"], &[]);
        let launch = launch(&tcp_preset(), &ctx(), &quic_plan);
        let argv = strs(&launch.args);
        let at = argv.iter().position(|t| t == "--quic-only").expect("--quic-only is forwarded");
        assert_eq!(argv[at + 1..at + 3], ["--realm-ca-cert", "/opt/example/cli-root.pem"]);
        assert_eq!(argv[at + 3], "--mods-dir");
        assert_eq!(launch.transport_env_override, None);
    }

    #[test]
    fn explicit_ca_and_pins_replace_the_preset_ones_in_the_argv() {
        let quic_plan = plan(TransportPolicy::QuicOnly, &["/opt/example/other-root.pem"], &[pin("33")]);
        let argv = strs(&args(&preset(), &ctx(), &quic_plan));
        assert!(argv.windows(2).any(|w| w == ["--realm-ca-cert", "/opt/example/other-root.pem"]), "{argv:?}");
        assert!(argv.windows(2).any(|w| w == ["--realm-spki-pin", &pin("33")]), "{argv:?}");
        assert!(!argv.iter().any(|t| t.contains("realm-ca-0123456789abcdef") || *t == pin("11") || *t == pin("22")), "{argv:?}");
    }

    #[cfg(feature = "quic")]
    #[test]
    fn resolved_cli_layers_reach_the_argv_and_override_the_preset() {
        use crate::realm_proof::{PendingQuic, QuicCliOptions};
        let dir = TempDir(std::env::temp_dir().join(format!("d2r-handoff-plan-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        let cert = crate::realm_proof::EphemeralHostCertFiles::generate_in(&dir.0.join("cli")).expect("test cert");
        let cli_root = cert.cert_path().to_owned();
        let tcp = tcp_preset();
        let defaults = QuicPresetDefaults::new(tcp.quic_only, tcp.ca_cert.clone(), &tcp.spki_pins).unwrap();
        let cli = QuicCliOptions {
            transport: Some(TransportPolicy::QuicOnly),
            realm_ca_certs: vec![cli_root.clone()],
            spki_pins: vec![[0x33; 32]],
            ..Default::default()
        };
        let quic_plan = PendingQuic { cli, ..Default::default() }.plan_handoff(Some(&defaults)).unwrap();
        let launch = launch(&tcp, &ctx(), &quic_plan);
        let argv = strs(&launch.args);
        assert!(argv.contains(&"--quic-only".to_owned()));
        assert!(argv.windows(2).any(|w| w[0] == "--realm-ca-cert" && Path::new(&w[1]) == cli_root));
        assert!(argv.windows(2).any(|w| w == ["--realm-spki-pin", &pin("33")]));
        assert_eq!(launch.transport_env_override, None);
    }

    #[test]
    fn handoff_planning_errors_are_reported_instead_of_arming_a_broken_child() {
        use crate::realm_proof::{PendingQuic, QuicCliOptions};
        let defaults = QuicPresetDefaults::new(false, None, &[]).unwrap();
        let cli = QuicCliOptions { spki_pins: vec![[0x33; 32]], ..Default::default() };
        let err = PendingQuic { cli, ..Default::default() }.plan_handoff(Some(&defaults)).unwrap_err();
        assert!(err.contains("--realm-spki-pin requires"), "{err}");
        let cli = QuicCliOptions { transport: Some(TransportPolicy::QuicOnly), ..Default::default() };
        let err = PendingQuic { cli, ..Default::default() }.plan_handoff(Some(&defaults)).unwrap_err();
        assert!(err.contains("realm CA root") || err.contains("quic feature"), "{err}");
    }

    #[test]
    fn a_dual_transport_is_set_after_the_scrub_and_never_becomes_the_quic_only_flag() {
        let dual = plan(TransportPolicy::Dual, &["/opt/example/dual-root.pem"], &[pin("44")]);
        let launch = launch(&preset(), &ctx(), &dual);
        assert_eq!(launch.transport_env_override, Some("dual"));
        let argv = strs(&launch.args);
        assert!(!argv.contains(&"--quic-only".to_owned()), "{argv:?}");
        assert!(argv.windows(2).any(|w| w == ["--realm-ca-cert", "/opt/example/dual-root.pem"]));
        assert!(argv.windows(2).any(|w| w == ["--realm-spki-pin", &pin("44")]));
        let env = env_of(&build_command(Path::new("/opt/example/d2r-client"), &launch));
        assert!(env.contains(&("D2R_REALM_TRANSPORT".into(), Some("dual".into()))), "{env:?}");
        assert_eq!(env.iter().filter(|(k, v)| k != "D2R_REALM_TRANSPORT" && v.is_none()).count(), HANDOFF_SCRUB_ENV.len() - 1);
        assert_eq!(env.iter().filter(|(_, v)| v.is_some()).count(), 2);
    }

    #[test]
    fn a_tcp_transport_against_a_quic_only_preset_travels_as_the_variable_and_drops_the_quic_flags() {
        let tcp = plan(TransportPolicy::Tcp, &[], &[]);
        let file = PathBuf::from("/opt/example/data/realm/realm.json");
        let with_file = HandoffContext { preset_path: Some(file.clone()), ..ctx() };
        let launch = launch(&preset(), &with_file, &tcp);
        let argv = strs(&launch.args);
        for flag in ["--quic-only", "--realm-ca-cert", "--realm-spki-pin"] {
            assert!(!argv.contains(&flag.to_owned()), "{flag} in {argv:?}");
        }
        assert!(argv.windows(2).any(|w| w[0] == "--realm-preset" && Path::new(&w[1]) == file));
        assert_eq!(launch.transport_env_override, Some("tcp"));
        let env = env_of(&build_command(Path::new("/opt/example/d2r-client"), &launch));
        assert!(env.contains(&("D2R_REALM_TRANSPORT".into(), Some("tcp".into()))), "{env:?}");
        for key in HANDOFF_SCRUB_ENV.iter().filter(|k| **k != "D2R_REALM_TRANSPORT") {
            assert!(env.contains(&((*key).into(), None)), "{key}");
        }
        // A tcp preset has nothing to override; a sidecar preset (no file) is overridden because the child re-reads it.
        assert_eq!(super::launch(&tcp_preset(), &with_file, &tcp).transport_env_override, None);
        assert_eq!(super::launch(&preset(), &ctx(), &tcp).transport_env_override, Some("tcp"));
    }

    #[test]
    fn a_preset_file_is_passed_on_before_the_mods_setting_and_beats_a_conflicting_sidecar() {
        use super::super::online_preset::{PresetState, resolve, take_startup_flag};
        let dir = TempDir(std::env::temp_dir().join(format!("d2r-handoff-preset-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        let mod_dir = dir.0.join("mods/example-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(mod_dir.join("client.json"), r#"{"realm":{"host":"mod.example.invalid"}}"#).unwrap();
        let file = dir.0.join("realm.json");
        std::fs::write(&file, r#"{"name":"File Realm","host":"file.example.invalid"}"#).unwrap();
        let mods = [crate::mods::EnabledModDir { id: "example-mod".into(), load_order: 0, dir: mod_dir }];
        let valid = |state: Option<PresetState>| match state {
            Some(PresetState::Valid(p)) => p,
            other => panic!("unexpected {other:?}"),
        };

        let from_file = valid(resolve(Some(&file), None, &mods, true).unwrap());
        let with_file = HandoffContext { preset_path: Some(file.clone()), ..ctx() };
        let argv = strs(&preset_args(&from_file, &with_file));
        let at = argv.iter().position(|t| t == "--realm-preset").expect("--realm-preset is forwarded");
        assert_eq!(argv[at + 1], file.to_string_lossy());
        assert_eq!(argv[at + 2], "--mods-dir");

        // The child takes the flag first, so its preset is the file's, not the sidecar's.
        let mut child_args = argv.clone();
        let taken = take_startup_flag(&mut child_args).unwrap().expect("the child sees --realm-preset");
        let child = valid(resolve(Some(&taken), None, &mods, true).unwrap());
        assert_eq!(child.host, "file.example.invalid");
        assert_eq!(child.realm_label(), from_file.realm_label());
        assert!(!child_args.contains(&"--realm-preset".to_owned()));
        assert_eq!(valid(resolve(None, None, &mods, true).unwrap()).host, "mod.example.invalid");

        // A sidecar preset has no file, so nothing is forwarded.
        assert!(!strs(&preset_args(&preset(), &ctx())).contains(&"--realm-preset".to_owned()));
    }

    #[test]
    fn the_context_forwards_the_proof_profile_through_the_pending_helper() {
        use crate::realm_proof::{QuicSettings, RealmProofProfileMode, with_settings_for_test};
        let settings = QuicSettings { proof_profile: Some(RealmProofProfileMode::D2r), ..Default::default() };
        let from_process = with_settings_for_test(settings, HandoffContext::from_process);
        assert_eq!(from_process.proof_args, ["--realm-proof-profile", "d2r"]);
        let argv = strs(&preset_args(&preset(), &from_process));
        let at = argv.iter().position(|t| t == "--realm-proof-profile").expect("the profile is forwarded");
        assert_eq!(argv[at + 1], "d2r");
        assert_eq!(from_process.preset_path, None);
    }
}
