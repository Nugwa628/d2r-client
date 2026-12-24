//! Local Diablo II: Resurrected Battle.net login check: validate the Battle.net ClientSdk offline
//! cookie once at startup through the embedded `bnet-crypt-vm` program (`prepare_cookie`), keep
//! the resulting [`bnet_crypt_vm::PreparedLogin`] alive for subsequent game joins, and apply
//! account entitlements (such as `ROTW_DLC`) to [`crate::ruleset`].
//!
//! # Privacy and security boundary
//!
//! - The cookie file buffer is wiped immediately after `prepare_cookie` returns.
//! - The cookie signature stays inside the prepared VM session and is only ever used to generate
//!   per-connection zero-knowledge proofs; it never leaves the client.
//! - `MachineGuid` and the drive volume serial are passed only into `prepare_cookie` on the local
//!   machine (the VM hashes them into the 20-byte `machine_hash`). Neither the token, `MachineGuid`,
//!   nor the volume serial is ever logged.
//! - This module never contacts Blizzard or modifies `cookie.bin`.

use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bnet_crypt_vm::{
    ROTW_DLC, STATUS_BUSY, STATUS_DECRYPT_FAILED, STATUS_EXPIRED, STATUS_INVALID,
    STATUS_INVALID_SIGNATURE, STATUS_NO_ENTRY, STATUS_WRONG_GAME_ID,
};
use d2_gs::d2r::SESSION_EXPIRED_MESSAGE;

use crate::ownership_check::CookiePathPlatform;
use crate::realm_proof::{
    embedded_vm, parse_volume_serial, set_prepared_login, validate_machine_guid,
};

/// The largest cookie file this reader will load. Genuine cookies are a few hundred bytes; this cap
/// only rejects pathological inputs before handing them to the VM (whose own cap is 1 MiB).
const MAX_COOKIE_BYTES: u64 = 64 * 1024;

// ---------------------------------------------------------------------------
// Path resolution, device inputs, file read and status mapping
// ---------------------------------------------------------------------------

/// Build the conventional Windows cookie path
/// (`%LOCALAPPDATA%\Blizzard Entertainment\ClientSdk\cookie.bin`) from a local-appdata root.
fn default_windows_cookie_path(local_app_data: Option<&Path>) -> Result<PathBuf, String> {
    let base = local_app_data
        .filter(|p| !p.as_os_str().is_empty())
        .filter(|p| p.to_str().is_none_or(|s| !s.trim().is_empty()))
        .ok_or_else(|| {
            "Could not resolve %LOCALAPPDATA% to find the Battle.net ClientSdk cookie. Pass \
             --cookie-path <PATH> to your cookie.bin."
                .to_owned()
        })?;
    Ok(base
        .join("Blizzard Entertainment")
        .join("ClientSdk")
        .join("cookie.bin"))
}

/// Resolve the cookie path: an explicit `--cookie-path` if given, else the Windows default; on
/// Linux and macOS an explicit path is required (there is no ClientSdk default location).
fn resolve_cookie_path(
    explicit: Option<&Path>,
    platform: CookiePathPlatform,
    local_app_data: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        if path.as_os_str().is_empty() || path.to_str().is_some_and(|s| s.trim().is_empty()) {
            return Err("--cookie-path requires a non-empty file path.".to_owned());
        }
        return Ok(path.to_path_buf());
    }
    match platform {
        CookiePathPlatform::Windows => default_windows_cookie_path(local_app_data),
        CookiePathPlatform::NonWindows => Err(
            "On Linux and macOS, pass --cookie-path <PATH>, --machine-guid <GUID>, and \
             --volume-serial <HEX> from the Windows machine that owns your Battle.net \
             Diablo II: Resurrected install."
                .to_owned(),
        ),
    }
}

/// Extract a normalized Windows drive root (`"X:\\"`) from an install path or drive prefix
/// (accepts `"C:\\..."`, `"D:/..."`, `"\\\\?\\E:\\..."`, `"C:"`). Returns `None` for relative
/// paths or UNC shares.
pub(crate) fn windows_drive_root(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() == 2 || bytes[2] == b'\\' || bytes[2] == b'/' {
            let letter = (bytes[0] as char).to_ascii_uppercase();
            return Some(format!("{letter}:\\"));
        }
    }
    None
}

/// Origin of the drive root used to query the Windows volume serial.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VolumeRootSource {
    GameInstall(String),
    SystemDriveFallback(String),
}

impl VolumeRootSource {
    pub(crate) fn root(&self) -> &str {
        match self {
            Self::GameInstall(r) | Self::SystemDriveFallback(r) => r,
        }
    }
}

/// Choose the Windows drive root holding the installed D2R game exe, falling back to the system
/// drive only when no install path is known.
pub(crate) fn resolve_windows_volume_root(
    install_candidates: &[Option<PathBuf>],
    system_drive: Option<&str>,
) -> VolumeRootSource {
    for candidate in install_candidates.iter().flatten() {
        if let Some(root) = windows_drive_root(candidate) {
            return VolumeRootSource::GameInstall(root);
        }
    }
    if let Some(sys) = system_drive
        && let Some(root) = windows_drive_root(Path::new(sys.trim()))
    {
        return VolumeRootSource::SystemDriveFallback(root);
    }
    VolumeRootSource::SystemDriveFallback("C:\\".to_owned())
}

/// Resolve `MachineGuid` (explicit override on any platform; Windows registry 64-bit view on
/// Windows; required on Linux/macOS).
fn resolve_machine_guid(
    explicit: Option<&str>,
    platform: CookiePathPlatform,
    read_windows: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    if let Some(guid) = explicit {
        validate_machine_guid(guid)?;
        return Ok(guid.to_owned());
    }
    match platform {
        CookiePathPlatform::Windows => {
            let guid = read_windows()?;
            validate_machine_guid(&guid).map_err(|_| {
                "The Windows MachineGuid in HKLM\\SOFTWARE\\Microsoft\\Cryptography is not in the \
                 expected 36-character hyphenated GUID format. Pass --machine-guid <GUID> to \
                 override it."
                    .to_owned()
            })?;
            Ok(guid)
        }
        CookiePathPlatform::NonWindows => Err(
            "On Linux and macOS, pass --machine-guid <GUID> (from HKLM\\SOFTWARE\\Microsoft\\\
             Cryptography on the Windows machine that owns your Battle.net install)."
                .to_owned(),
        ),
    }
}

/// Resolve the drive volume serial as a `u32` (explicit hex CLI override on any platform;
/// `GetVolumeInformationW` on the D2R install drive root on Windows; required on Linux/macOS).
fn resolve_volume_serial(
    explicit: Option<&str>,
    platform: CookiePathPlatform,
    read_windows: impl FnOnce() -> Result<(u32, VolumeRootSource), String>,
) -> Result<(u32, Option<VolumeRootSource>), String> {
    if let Some(serial) = explicit {
        return Ok((parse_volume_serial(serial)?, None));
    }
    match platform {
        CookiePathPlatform::Windows => {
            let (serial, root) = read_windows()?;
            Ok((serial, Some(root)))
        }
        CookiePathPlatform::NonWindows => Err(
            "On Linux and macOS, pass --volume-serial <HEX> (8-digit hex volume serial of the \
             drive holding your Battle.net Diablo II: Resurrected install, as shown by `vol` or \
             Win32_LogicalDisk, with an optional 0x prefix)."
                .to_owned(),
        ),
    }
}

/// Convert the resolved `u32` volume serial to the canonical decimal string required by
/// `bnet-crypt-vm::Vm::prepare_cookie` immediately before handing it to the VM.
fn prepare_cookie_with_serial<T>(
    bytes: &[u8],
    machine_guid: &str,
    volume_serial: u32,
    prepare: impl FnOnce(&[u8], &str, &str) -> Result<T, u32>,
) -> Result<T, u32> {
    let volume_serial_decimal = volume_serial.to_string();
    prepare(bytes, machine_guid, &volume_serial_decimal)
}

/// Read the cookie file, enforcing the regular-file and size constraints.
fn read_cookie_file(path: &Path) -> Result<Vec<u8>, CookieFileError> {
    let meta = fs::metadata(path).map_err(|err| CookieFileError::Missing(err.to_string()))?;
    if !meta.is_file() {
        return Err(CookieFileError::NotAFile);
    }
    if meta.len() > MAX_COOKIE_BYTES {
        return Err(CookieFileError::TooLarge(meta.len()));
    }
    fs::read(path).map_err(|err| CookieFileError::Io(err.to_string()))
}

/// Failure reading the cookie file (distinct from a VM status error).
enum CookieFileError {
    Missing(String),
    NotAFile,
    TooLarge(u64),
    Io(String),
}

/// Compose the player-facing refusal text for a missing or unreadable cookie file.
fn file_refusal(path: &Path, err: &CookieFileError) -> String {
    let reason = match err {
        CookieFileError::Missing(detail) => format!(
            "No Battle.net cookie was found at `{}` ({detail}).",
            path.display()
        ),
        CookieFileError::NotAFile => {
            format!("The cookie path `{}` is not a regular file.", path.display())
        }
        CookieFileError::TooLarge(len) => format!(
            "The cookie file `{}` is {len} bytes, which is too large to be a Battle.net cookie.",
            path.display()
        ),
        CookieFileError::Io(detail) => {
            format!("The cookie file `{}` could not be read ({detail}).", path.display())
        }
    };
    with_startup_hint(&reason)
}

/// Map every `bnet-crypt-vm` status code from `prepare_cookie` to a clear player-facing refusal.
pub(crate) fn status_refusal(path: &Path, code: u32) -> String {
    match code {
        STATUS_EXPIRED => SESSION_EXPIRED_MESSAGE.to_owned(),
        STATUS_NO_ENTRY => with_startup_hint(&format!(
            "The Battle.net cookie at `{}` contains no Diablo II: Resurrected session.",
            path.display()
        )),
        STATUS_INVALID_SIGNATURE => with_startup_hint(&format!(
            "The Battle.net cookie at `{}` does not have a valid Blizzard signature.",
            path.display()
        )),
        STATUS_WRONG_GAME_ID => with_startup_hint(&format!(
            "The Battle.net cookie at `{}` is for a different Battle.net game, not Diablo II: \
             Resurrected.",
            path.display()
        )),
        STATUS_DECRYPT_FAILED => with_startup_hint(&format!(
            "The Battle.net cookie at `{}` could not be unlocked for this machine and drive. \
             Ensure the drive holding your installed Diablo II: Resurrected matches your \
             Battle.net login, or pass --machine-guid and --volume-serial.",
            path.display()
        )),
        STATUS_INVALID => with_startup_hint(&format!(
            "The Battle.net cookie at `{}` or the supplied machine inputs could not be validated.",
            path.display()
        )),
        STATUS_BUSY => {
            "The Battle.net login verifier is busy. Please start the client again.".to_owned()
        }
        other => with_startup_hint(&format!(
            "The Battle.net login check for `{}` failed with an unexpected error (code {other}).",
            path.display()
        )),
    }
}

fn with_startup_hint(reason: &str) -> String {
    format!(
        "{reason}\n\n\
         Start Diablo II: Resurrected once through the Battle.net app and sign in, then start this \
         client again.\n\n\
         This client needs your own licensed copy of Diablo II: Resurrected."
    )
}

/// Compute whether the VM-verified entitlement mask grants Reign of the Warlock (`ROTW_DLC`) and
/// pass it to `set_rotw`.
pub(crate) fn apply_entitlements_with(entitlements: u32, set_rotw: impl FnOnce(bool)) -> bool {
    let rotw = (entitlements & ROTW_DLC) != 0;
    set_rotw(rotw);
    rotw
}

/// Apply VM-verified entitlements to [`crate::ruleset`] and return whether Reign of the Warlock
/// (`ROTW_DLC`) is enabled.
pub(crate) fn apply_entitlements(entitlements: u32) -> bool {
    apply_entitlements_with(entitlements, crate::ruleset::set_rotw_available)
}

/// Run the startup Battle.net cookie login check for a player entry (or proof-enabled child).
///
/// Resolves the cookie path, `MachineGuid`, and drive volume serial (explicit CLI overrides on any
/// platform; automatic Windows registry + `GetVolumeInformationW` on Windows; required CLI flags on
/// Linux/macOS), runs `vm.prepare_cookie`, wipes the file buffer, applies `ROTW_DLC` to
/// [`crate::ruleset::set_rotw_available`], logs the verified entitlement mask (never the token, GUID, or
/// serial), and stores [`bnet_crypt_vm::PreparedLogin`] for the whole run.
pub(crate) fn require(
    explicit_cookie_path: Option<&Path>,
    explicit_machine_guid: Option<&str>,
    explicit_volume_serial: Option<&str>,
) -> Result<(), String> {
    let platform = CookiePathPlatform::current();
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let path = resolve_cookie_path(explicit_cookie_path, platform, local_app_data.as_deref())
        .inspect_err(|_| queue_box(SIGN_IN_BOX))?;

    let machine_guid = resolve_machine_guid(explicit_machine_guid, platform, read_windows_guid)
        .inspect_err(|_| queue_box(SIGN_IN_BOX))?;
    let (volume_serial, volume_root) =
        resolve_volume_serial(explicit_volume_serial, platform, read_windows_volume_serial)
            .inspect_err(|_| queue_box(SIGN_IN_BOX))?;
    if let Some(root) = volume_root {
        match root {
            VolumeRootSource::GameInstall(r) => eprintln!(
                "d2r-client: using volume serial from installed Diablo II: Resurrected drive root `{r}`."
            ),
            VolumeRootSource::SystemDriveFallback(r) => eprintln!(
                "d2r-client: no installed Diablo II: Resurrected path found; falling back to system drive root `{r}` for volume serial."
            ),
        }
    }

    // Fail closed if the bundled VM image cannot be loaded (corrupt binary).
    let Some(vm) = embedded_vm() else {
        let text = with_startup_hint(
            "The login verifier could not be initialized (the embedded verification image is \
             missing or corrupt). This client binary is damaged.",
        );
        queue_box(&text);
        return Err(text);
    };

    let mut bytes = match read_cookie_file(&path) {
        Ok(bytes) => bytes,
        Err(err) => {
            let text = file_refusal(&path, &err);
            queue_box(SIGN_IN_BOX);
            return Err(text);
        }
    };

    let prepared = prepare_cookie_with_serial(&bytes, &machine_guid, volume_serial, |b, g, s| {
        vm.prepare_cookie(b, g, s)
    });
    // Wipe our heap copy of the credential file immediately on both success and failure.
    bytes.iter_mut().for_each(|b| *b = 0);
    black_box(&bytes);
    drop(bytes);

    match prepared {
        Ok(ready) => {
            let entitlements = ready.entitlements();
            let rotw = apply_entitlements(entitlements);
            eprintln!(
                "d2r-client: verified Battle.net login cookie at `{}`; entitlements: 0x{entitlements:x} (RotW: {}).",
                path.display(),
                if rotw { "enabled" } else { "unavailable" }
            );
            set_prepared_login(ready);
            Ok(())
        }
        Err(code) => {
            let text = status_refusal(&path, code);
            queue_box(status_box(code, &text));
            Err(text)
        }
    }
}

#[cfg(windows)]
fn read_windows_guid() -> Result<String, String> {
    win::read_machine_guid().ok_or_else(|| {
        "Could not read MachineGuid from HKLM\\SOFTWARE\\Microsoft\\Cryptography (64-bit registry \
         view). Pass --machine-guid <GUID> to supply it explicitly."
            .to_owned()
    })
}

#[cfg(not(windows))]
fn read_windows_guid() -> Result<String, String> {
    Err("Automatic MachineGuid lookup is only available on Windows.".to_owned())
}

#[cfg(windows)]
fn read_windows_volume_serial() -> Result<(u32, VolumeRootSource), String> {
    let mut candidates: Vec<Option<PathBuf>> = Vec::new();
    if let Some(env_game) = std::env::var_os("D2R_GAME").filter(|v| !v.is_empty()) {
        candidates.push(Some(PathBuf::from(env_game)));
    }
    let default_game = PathBuf::from(d2r_assets::casc::DEFAULT_GAME);
    if default_game.join("D2R.exe").is_file() || default_game.is_dir() {
        candidates.push(Some(default_game));
    }
    if let Some(reg_install) = win::read_d2r_install_location()
        && (reg_install.join("D2R.exe").is_file() || reg_install.is_dir())
    {
        candidates.push(Some(reg_install));
    }
    let sys_drive = std::env::var("SystemDrive").ok();
    let root = resolve_windows_volume_root(&candidates, sys_drive.as_deref());
    let serial = win::read_volume_serial(root.root()).ok_or_else(|| {
        format!(
            "Could not read the volume serial for drive root `{}`. Pass --volume-serial <HEX> \
             to supply it explicitly.",
            root.root()
        )
    })?;
    Ok((serial, root))
}

#[cfg(not(windows))]
fn read_windows_volume_serial() -> Result<(u32, VolumeRootSource), String> {
    Err("Automatic volume serial lookup is only available on Windows.".to_owned())
}

#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RRF_RT_REG_SZ, RegCloseKey,
        RegGetValueW, RegOpenKeyExW,
    };

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn read_reg_string(root: HKEY, subkey: &str, value: &str, sam: u32, max_chars: usize) -> Option<String> {
        let subkey_w = wide(subkey);
        let mut hkey: HKEY = 0;
        // SAFETY: `subkey_w` is NUL-terminated; `hkey` receives the opened handle on ERROR_SUCCESS.
        let open_status = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, sam, &mut hkey) };
        if open_status != ERROR_SUCCESS {
            return None;
        }
        let value_w = wide(value);
        let mut buf = vec![0u16; max_chars];
        let mut bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
        // SAFETY: `hkey` is a valid opened key, `value_w` is NUL-terminated, and `buf` holds
        // `bytes` bytes. `RRF_RT_REG_SZ` guarantees NUL termination.
        let get_status = unsafe {
            RegGetValueW(
                hkey,
                std::ptr::null(),
                value_w.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        // SAFETY: `hkey` was opened by `RegOpenKeyExW` above and is closed exactly once.
        unsafe {
            RegCloseKey(hkey);
        }
        if get_status != ERROR_SUCCESS {
            return None;
        }
        let len = (bytes as usize / 2).min(buf.len());
        let text = &buf[..len];
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        Some(
            std::ffi::OsString::from_wide(&text[..end])
                .to_string_lossy()
                .into_owned(),
        )
    }

    /// Read `HKLM\SOFTWARE\Microsoft\Cryptography` `MachineGuid` from the 64-bit registry view.
    pub(super) fn read_machine_guid() -> Option<String> {
        read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Cryptography",
            "MachineGuid",
            KEY_READ | KEY_WOW64_64KEY,
            128,
        )
    }

    /// Best-effort lookup of the Battle.net Diablo II: Resurrected install path from Uninstall keys.
    pub(super) fn read_d2r_install_location() -> Option<PathBuf> {
        for subkey in [
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\Diablo II Resurrected",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Diablo II Resurrected",
        ] {
            if let Some(path) = read_reg_string(
                HKEY_LOCAL_MACHINE,
                subkey,
                "InstallLocation",
                KEY_READ | KEY_WOW64_64KEY,
                1024,
            ) {
                let trimmed = path.trim();
                if !trimmed.is_empty() {
                    return Some(PathBuf::from(trimmed));
                }
            }
        }
        None
    }

    /// Read the volume serial number (`u32`) for a Windows drive root such as `"C:\\"`.
    pub(super) fn read_volume_serial(root: &str) -> Option<u32> {
        let root_w = wide(root);
        let mut serial: u32 = 0;
        // SAFETY: `root_w` is NUL-terminated; all optional output buffers are null with zero size.
        let ok = unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                std::ptr::null_mut(),
                0,
                &mut serial,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        (ok != 0).then_some(serial)
    }
}

/// What the player reads in the box; the exact reason stays in the log.
const SIGN_IN_BOX: &str = "Diablo II: Resurrected could not confirm your Battle.net sign-in.\n\n\
     Start Diablo II: Resurrected once from Battle.net, sign in, then start this game again.\n\n\
     This client needs your own licensed copy of Diablo II: Resurrected.";

fn status_box(code: u32, reason: &str) -> &str {
    if code == STATUS_BUSY { reason } else { SIGN_IN_BOX }
}

/// The box of the refusal that ends this run, shown by [`report_exit`].
static BOX: Mutex<Option<String>> = Mutex::new(None);

fn queue_box(text: &str) {
    *BOX.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.to_owned());
}

/// Log the error that ends the client, then show the queued box. The launcher reads the reason from the log, and the
/// box blocks until the player closes it.
pub(crate) fn report_exit(error: &str) {
    let text = BOX.lock().unwrap_or_else(|e| e.into_inner()).take();
    log_then_show(error, text.as_deref(), |line| eprintln!("{line}"), show_dialog);
}

fn log_then_show(error: &str, text: Option<&str>, log: impl FnOnce(&str), show: impl FnOnce(&str)) {
    log(&format!("d2r-client: {error}"));
    if let Some(text) = text {
        show(text);
    }
}

fn show_dialog(text: &str) {
    #[cfg(windows)]
    crate::ownership_check::show_licence_dialog(text);
    #[cfg(not(windows))]
    let _ = text;
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_GUID: &str = "01234567-89ab-cdef-0123-456789abcdef";
    const SAMPLE_SERIAL: &str = "9A2EC938";
    const SAMPLE_SERIAL_U32: u32 = 0x9A2E_C938;
    const SAMPLE_SERIAL_DEC: &str = "2586757432";

    #[test]
    fn windows_default_path_is_the_clientsdk_cookie() {
        let base = PathBuf::from("C:\\Users\\tester\\AppData\\Local");
        let path = default_windows_cookie_path(Some(&base)).unwrap();
        assert_eq!(path, base.join("Blizzard Entertainment/ClientSdk/cookie.bin"));
    }

    #[test]
    fn windows_default_path_requires_local_app_data() {
        assert!(default_windows_cookie_path(None).is_err());
        assert!(default_windows_cookie_path(Some(Path::new(""))).is_err());
        assert!(default_windows_cookie_path(Some(Path::new("   "))).is_err());
    }

    #[test]
    fn explicit_path_wins_on_every_platform() {
        let explicit = PathBuf::from("/tmp/my/cookie.bin");
        for platform in [CookiePathPlatform::Windows, CookiePathPlatform::NonWindows] {
            let got = resolve_cookie_path(Some(&explicit), platform, None).unwrap();
            assert_eq!(got, explicit);
        }
    }

    #[test]
    fn explicit_empty_path_is_rejected() {
        assert!(resolve_cookie_path(Some(Path::new("")), CookiePathPlatform::Windows, None).is_err());
        assert!(
            resolve_cookie_path(Some(Path::new("  ")), CookiePathPlatform::NonWindows, None).is_err()
        );
    }

    #[test]
    fn non_windows_requires_explicit_cookie_guid_and_serial() {
        assert!(resolve_cookie_path(None, CookiePathPlatform::NonWindows, None).is_err());
        assert!(
            resolve_machine_guid(None, CookiePathPlatform::NonWindows, || {
                unreachable!("must not call Windows reader on non-Windows")
            })
            .is_err()
        );
        assert!(
            resolve_volume_serial(None, CookiePathPlatform::NonWindows, || {
                unreachable!("must not call Windows reader on non-Windows")
            })
            .is_err()
        );
    }

    #[test]
    fn explicit_device_inputs_override_on_every_platform_and_validate() {
        for platform in [CookiePathPlatform::Windows, CookiePathPlatform::NonWindows] {
            let guid = resolve_machine_guid(Some(SAMPLE_GUID), platform, || {
                unreachable!("override must skip OS lookup")
            })
            .unwrap();
            assert_eq!(guid, SAMPLE_GUID);

            let (serial, root) = resolve_volume_serial(Some(SAMPLE_SERIAL), platform, || {
                unreachable!("override must skip OS lookup")
            })
            .unwrap();
            assert_eq!(serial, SAMPLE_SERIAL_U32);
            assert!(root.is_none());

            // Bad formats fail closed even with explicit flags.
            assert!(
                resolve_machine_guid(Some("{01234567-89ab-cdef-0123-456789abcdef}"), platform, || unreachable!())
                    .is_err()
            );
            for bad in ["", "0123", "2586721080", "9A2-EC938", "9A2EC93G"] {
                assert!(
                    resolve_volume_serial(Some(bad), platform, || unreachable!()).is_err(),
                    "expected rejection for {bad:?}"
                );
            }
        }
    }

    #[test]
    fn volume_serial_hex_and_windows_u32_convert_to_canonical_decimal_for_vm() {
        for (input, expected_dec) in [
            ("9A2EC938", SAMPLE_SERIAL_DEC),
            ("9a2ec938", SAMPLE_SERIAL_DEC),
            ("9A2E-C938", SAMPLE_SERIAL_DEC),
            ("0x9A2EC938", SAMPLE_SERIAL_DEC),
            ("0x9A2E-C938", SAMPLE_SERIAL_DEC),
            ("00000000", "0"),
            ("FFFFFFFF", "4294967295"),
        ] {
            let (serial, root) =
                resolve_volume_serial(Some(input), CookiePathPlatform::NonWindows, || {
                    unreachable!("explicit serial must skip OS lookup")
                })
                .unwrap();
            assert!(root.is_none());

            let mut vm_seen = String::new();
            let res: Result<(), u32> =
                prepare_cookie_with_serial(b"synthetic", SAMPLE_GUID, serial, |_b, guid, dec| {
                    assert_eq!(guid, SAMPLE_GUID);
                    vm_seen = dec.to_owned();
                    Ok(())
                });
            assert!(res.is_ok());
            assert_eq!(vm_seen, expected_dec, "VM decimal mismatch for {input:?}");
        }

        // Windows automatic path reads u32 directly and passes the exact same canonical decimal.
        let expected_root = VolumeRootSource::GameInstall("D:\\".to_owned());
        let (win_serial, root) = resolve_volume_serial(None, CookiePathPlatform::Windows, || {
            Ok((SAMPLE_SERIAL_U32, expected_root.clone()))
        })
        .unwrap();
        assert_eq!(win_serial, SAMPLE_SERIAL_U32);
        assert_eq!(root, Some(expected_root));
        let mut vm_seen = String::new();
        let _ = prepare_cookie_with_serial(b"synthetic", SAMPLE_GUID, win_serial, |_b, _g, dec| {
            vm_seen = dec.to_owned();
            Ok::<(), u32>(())
        });
        assert_eq!(vm_seen, SAMPLE_SERIAL_DEC);
    }

    #[test]
    fn windows_drive_root_extraction_and_install_fallback() {
        assert_eq!(
            windows_drive_root(Path::new(r"d:\Games\Diablo II Resurrected")),
            Some("D:\\".to_owned())
        );
        assert_eq!(
            windows_drive_root(Path::new("E:/Games/D2R/D2R.exe")),
            Some("E:\\".to_owned())
        );
        assert_eq!(
            windows_drive_root(Path::new(r"\\?\F:\D2R")),
            Some("F:\\".to_owned())
        );
        assert_eq!(windows_drive_root(Path::new("C:")), Some("C:\\".to_owned()));
        assert_eq!(windows_drive_root(Path::new(r"\\server\share\D2R")), None);
        assert_eq!(windows_drive_root(Path::new("relative/path")), None);

        // Install candidate wins over system drive fallback.
        assert_eq!(
            resolve_windows_volume_root(
                &[Some(PathBuf::from(r"D:\Games\Diablo II Resurrected"))],
                Some("C:")
            ),
            VolumeRootSource::GameInstall("D:\\".to_owned())
        );
        // Unknown install falls back to SystemDrive, then C:\.
        assert_eq!(
            resolve_windows_volume_root(&[None], Some("E:")),
            VolumeRootSource::SystemDriveFallback("E:\\".to_owned())
        );
        assert_eq!(
            resolve_windows_volume_root(&[], None),
            VolumeRootSource::SystemDriveFallback("C:\\".to_owned())
        );
    }

    #[test]
    fn the_reason_is_logged_before_the_box_opens() {
        let steps = std::cell::RefCell::new(Vec::new());
        let step = |kind: &'static str| {
            let steps = &steps;
            move |text: &str| steps.borrow_mut().push((kind, text.to_owned()))
        };
        let reason = file_refusal(Path::new("/x/cookie.bin"), &CookieFileError::Missing("gone".into()));
        log_then_show(&reason, Some(SIGN_IN_BOX), step("log"), step("box"));
        log_then_show("other error", None, step("log"), step("box"));
        let steps = steps.into_inner();
        assert_eq!(steps.iter().map(|s| s.0).collect::<Vec<_>>(), ["log", "box", "log"]);
        assert!(steps[0].1.starts_with("d2r-client: No Battle.net cookie was found at `"));
        assert_eq!(steps[1].1, SIGN_IN_BOX);
    }

    #[test]
    fn the_box_speaks_to_players() {
        for code in [STATUS_EXPIRED, STATUS_NO_ENTRY, STATUS_INVALID_SIGNATURE, STATUS_WRONG_GAME_ID, STATUS_DECRYPT_FAILED, STATUS_INVALID, STATUS_BUSY, 99] {
            let reason = status_refusal(Path::new("/x/cookie.bin"), code);
            let text = status_box(code, &reason);
            for word in ["cookie", "--", "/x/", "code"] {
                assert!(!text.contains(word), "{word} in {text}");
            }
            assert_eq!(text == SIGN_IN_BOX, code != STATUS_BUSY);
        }
        assert!(SIGN_IN_BOX.contains("Start Diablo II: Resurrected once from Battle.net, sign in, then start this game again."));
        assert!(SIGN_IN_BOX.contains("your own licensed copy of Diablo II: Resurrected."));
        assert!(!SIGN_IN_BOX.contains("  "));
    }

    /// The launcher recognises a sign-in problem by these first words.
    #[test]
    fn refusals_keep_the_first_words_the_launcher_matches() {
        let p = Path::new("/x/cookie.bin");
        for (err, start) in [
            (CookieFileError::Missing(String::new()), "No Battle.net cookie was found"),
            (CookieFileError::NotAFile, "The cookie path `"),
            (CookieFileError::TooLarge(1), "The cookie file `"),
            (CookieFileError::Io(String::new()), "The cookie file `"),
        ] {
            assert!(file_refusal(p, &err).starts_with(start), "{start}");
        }
        for code in [STATUS_NO_ENTRY, STATUS_INVALID_SIGNATURE, STATUS_WRONG_GAME_ID, STATUS_DECRYPT_FAILED, STATUS_INVALID] {
            assert!(status_refusal(p, code).starts_with("The Battle.net cookie at `"), "{code}");
        }
        assert!(status_refusal(p, STATUS_EXPIRED).starts_with("Your Battle.net session has expired."));
        assert!(status_refusal(p, 99).starts_with("The Battle.net login check for `"));
    }

    #[test]
    fn status_code_mapping_covers_every_vm_status_and_exact_expiry_text() {
        let p = Path::new("/synthetic/cookie.bin");
        assert_eq!(status_refusal(p, STATUS_EXPIRED), SESSION_EXPIRED_MESSAGE);
        assert!(status_refusal(p, STATUS_NO_ENTRY).contains("no Diablo II: Resurrected session"));
        assert!(status_refusal(p, STATUS_INVALID_SIGNATURE).contains("valid Blizzard signature"));
        assert!(status_refusal(p, STATUS_WRONG_GAME_ID).contains("different Battle.net game"));
        assert!(status_refusal(p, STATUS_DECRYPT_FAILED).contains("--machine-guid"));
        assert!(status_refusal(p, STATUS_INVALID).contains("could not be validated"));
        assert!(status_refusal(p, STATUS_BUSY).contains("busy"));
        assert!(status_refusal(p, 99).contains("code 99"));
    }

    #[test]
    fn apply_entitlements_maps_rotw_dlc_bit_without_racing_global_flag() {
        let mut recorded = Vec::new();
        assert!(!apply_entitlements_with(0, |v| recorded.push(v)));
        assert!(!apply_entitlements_with(bnet_crypt_vm::HD, |v| recorded.push(v)));
        assert!(!apply_entitlements_with(bnet_crypt_vm::HD | bnet_crypt_vm::BETA, |v| recorded.push(v)));
        assert!(apply_entitlements_with(ROTW_DLC, |v| recorded.push(v)));
        assert!(apply_entitlements_with(bnet_crypt_vm::HD | ROTW_DLC, |v| recorded.push(v)));
        assert_eq!(recorded, vec![false, false, false, true, true]);
        // Also exercise the live `apply_entitlements` wiring with ROTW_DLC (keeps default true).
        assert!(apply_entitlements(bnet_crypt_vm::HD | ROTW_DLC));
        assert!(crate::ruleset::rotw_available());
    }

    #[test]
    fn embedded_vm_prepare_cookie_rejects_garbage_without_panicking() {
        let vm = embedded_vm().expect("bundled bnet-crypt-vm image must load");
        let serial_u32 = parse_volume_serial(SAMPLE_SERIAL).unwrap();
        assert!(
            prepare_cookie_with_serial(&[], SAMPLE_GUID, serial_u32, |b, g, s| {
                vm.prepare_cookie(b, g, s)
            })
            .is_err()
        );
        assert!(
            prepare_cookie_with_serial(b"not a cookie", SAMPLE_GUID, serial_u32, |b, g, s| {
                vm.prepare_cookie(b, g, s)
            })
            .is_err()
        );
        assert!(
            prepare_cookie_with_serial(&[0u8; 512], SAMPLE_GUID, serial_u32, |b, g, s| {
                vm.prepare_cookie(b, g, s)
            })
            .is_err()
        );
    }
}
