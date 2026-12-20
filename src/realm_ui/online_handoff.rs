//! The online hand-off: the offline window starts a fresh `d2r-client` with the realm preset's explicit online
//! argv, closes, waits for the child and exits with its code (rules, QUIC and realm-proof settings are process-wide).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use super::online_preset::RealmPreset;
use crate::realm_proof::LoginDeviceArgs;

/// Variables the child must not inherit: the parent's choices travel as explicit flags (Lane A `REALM_SCRUB_ENV` plus
/// the pin list and the preset path).
pub const HANDOFF_SCRUB_ENV: [&str; 6] = [
    "D2R_REALM_TRANSPORT",
    "D2R_REALM_CA_CERT",
    "D2R_REALM_PASSWORD",
    "D2R_REALM_GAME_PASSWORD",
    "D2R_REALM_SPKI_PINS",
    "D2R_REALM_PRESET",
];

static ARMED: Mutex<Option<Vec<OsString>>> = Mutex::new(None);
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

/// Everything the child needs from this process, besides the preset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffContext {
    pub shared_stash: bool,
    pub login_device_args: LoginDeviceArgs,
    pub proof_args: Vec<String>,
    pub mods: HandoffMods,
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
            proof_args: crate::realm_proof::child_proof_args(),
            mods,
        }
    }
}

/// Records this process's mods start-up flags once, for the argv of a later hand-off.
pub fn set_mods_startup(config: &crate::mods::ModsStartupConfig) {
    let _ = MODS_STARTUP.set(HandoffMods::from_config(config));
}

/// Queues the child's argv; the window's exit path starts it (see [`run_if_armed`]).
pub fn arm(args: Vec<OsString>) {
    *ARMED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(args);
}

/// The armed argv, once.
pub fn take() -> Option<Vec<OsString>> {
    ARMED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take()
}

/// The child's argv in Lane A's `client_args_online` order.
pub fn args(preset: &RealmPreset, ctx: &HandoffContext) -> Vec<OsString> {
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
    if preset.quic_only {
        push("--quic-only");
        if let Some(ca) = &preset.ca_cert {
            out.push("--realm-ca-cert".into());
            out.push(ca.as_os_str().to_owned());
        }
        for pin in &preset.spki_pins {
            out.push("--realm-spki-pin".into());
            out.push(pin.into());
        }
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

/// The child process: the explicit argv, no intro, and none of the parent's realm secrets or transport choices.
pub fn build_command(exe: &Path, args: &[OsString]) -> Command {
    let mut command = Command::new(exe);
    command.args(args).env("D2R_CLIENT_INTRO", "0");
    for key in HANDOFF_SCRUB_ENV {
        command.env_remove(key);
    }
    command
}

/// Starts the armed child and waits for it; the exit code is the child's. `None` when nothing is armed.
pub fn run_if_armed() -> Option<i32> {
    let args = take()?;
    d2r_assets::gamefiles::trim_mem_cache(0);
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("d2r-client: online hand-off: cannot find the client program: {e}");
            return Some(1);
        }
    };
    match build_command(&exe, &args).spawn().and_then(|mut child| child.wait()) {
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
        }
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
        let argv = strs(&args(&preset(), &ctx()));
        assert_eq!(argv.len(), 21);
        assert_eq!(argv, golden());
    }

    #[test]
    fn no_mods_replaces_the_mods_dir() {
        let ctx = HandoffContext { mods: HandoffMods::Disabled, ..ctx() };
        let mut want = golden();
        let at = want.iter().position(|t| t == "--mods-dir").unwrap();
        want.splice(at..at + 2, ["--no-mods".to_owned()]);
        assert_eq!(strs(&args(&preset(), &ctx)), want);
    }

    #[test]
    fn classic_rules_omit_d2r_and_shared_stash() {
        let preset = RealmPreset { d2r: false, ..preset() };
        let argv = strs(&args(&preset, &ctx()));
        assert!(argv.iter().all(|t| t != "--d2r" && t != "--shared-stash"), "{argv:?}");
        assert_eq!(argv[0], "--rust-gateway");
        assert_eq!(argv[1], "--cookie-path");
        let preset = RealmPreset { rust_gateway: false, d2r: true, ..preset };
        let ctx = HandoffContext { shared_stash: false, ..ctx() };
        let argv = strs(&args(&preset, &ctx));
        assert_eq!(&argv[..2], ["--d2r", "--cookie-path"]);
    }

    #[test]
    fn tcp_only_preset_emits_no_quic_flags() {
        let preset = RealmPreset { quic_only: false, ..preset() };
        let argv = strs(&args(&preset, &ctx()));
        for flag in ["--quic-only", "--realm-ca-cert", "--realm-spki-pin"] {
            assert!(!argv.iter().any(|t| t == flag), "{flag} in {argv:?}");
        }
        assert_eq!(argv[argv.len() - 5..], ["--mods-dir", "/opt/example/client/mods", "realm", "--server", "realm.example.invalid:6112"]);
    }

    #[test]
    fn quic_only_without_a_ca_or_pins_emits_the_bare_flag() {
        let preset = RealmPreset { ca_cert: None, spki_pins: Vec::new(), ..preset() };
        let argv = strs(&args(&preset, &ctx()));
        let at = argv.iter().position(|t| t == "--quic-only").unwrap();
        assert_eq!(argv[at + 1], "--mods-dir");
    }

    #[test]
    fn proof_args_follow_the_device_flags_and_precede_quic() {
        let ctx = HandoffContext { proof_args: vec!["--realm-proof-profile".into(), "d2r".into()], ..ctx() };
        let argv = strs(&args(&preset(), &ctx));
        let at = argv.iter().position(|t| t == "--realm-proof-profile").unwrap();
        assert_eq!(argv[at - 2..at], ["--volume-serial", "1234ABCD"]);
        assert_eq!(argv[at + 1], "d2r");
        assert_eq!(argv[at + 2], "--quic-only");
        let no_proof = strs(&args(&preset(), &HandoffContext { proof_args: Vec::new(), ..ctx.clone() }));
        assert_eq!(no_proof, golden());
        let disabled = HandoffContext { proof_args: vec!["--no-realm-proof".into()], ..ctx };
        assert!(strs(&args(&preset(), &disabled)).contains(&"--no-realm-proof".to_owned()));
    }

    #[test]
    fn default_port_is_omitted_from_the_server_token() {
        let preset = RealmPreset { port: None, ..preset() };
        assert_eq!(strs(&args(&preset, &ctx())).last().unwrap(), "realm.example.invalid");
    }

    #[test]
    fn command_sets_the_intro_off_and_scrubs_the_realm_environment() {
        let argv = args(&preset(), &ctx());
        let command = build_command(Path::new("/opt/example/d2r-client"), &argv);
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
        arm(vec!["realm".into()]);
        assert_eq!(take(), Some(vec![OsString::from("realm")]));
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
        let argv = args(&preset, &ctx);
        let strs = strs(&argv);
        let mut want = golden();
        let ca_at = want.iter().position(|t| t == "--realm-ca-cert").unwrap() + 1;
        want[ca_at] = preset.ca_cert.as_ref().unwrap().to_string_lossy().into_owned();
        assert_eq!(strs, want);

        let command = build_command(Path::new("/opt/example/d2r-client"), &argv);
        let envs: Vec<_> = command.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("D2R_CLIENT_INTRO"), Some(OsStr::new("0")))));
        for key in HANDOFF_SCRUB_ENV {
            assert!(envs.contains(&(OsStr::new(key), None)), "{key}");
        }
    }
}
