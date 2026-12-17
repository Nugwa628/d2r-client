//! Local Diablo II: Resurrected ownership gate: validate the Battle.net ClientSdk offline cookie
//! through the embedded `bnet-crypt-vm` program.
//!
//! D2R's Battle.net ClientSdk caches a server-signed connection token at
//! `%LOCALAPPDATA%\Blizzard Entertainment\ClientSdk\cookie.bin`. The file is one Protocol Buffers
//! `OfflineCookies` message: a repeated field 5 of nested `OfflineCookie` records, each carrying a
//! type-name string, the session token (opaque; a live Battle.net credential), a 256-byte RSA-2048
//! signature over the token, and a product code (`OSI` = 5_198_665 for D2R).
//!
//! The signature check is performed inside the embedded `bnet-crypt-vm` image: `gate_cookie` parses
//! the raw file, selects the D2R (`OSI`) record, and verifies its signature against the issuer key.
//! That key lives **only inside the opaque VM image**, never in this source tree — unlike a plain
//! embedded modulus, there is no key material to read out of the client binary. A valid cookie is a
//! strong local ownership signal: only the holder of Blizzard's private signing key can mint a
//! cookie that verifies.
//!
//! # Privacy and security boundary
//!
//! - The session token is a live Battle.net credential. It is read into memory ONLY so the VM can
//!   compute over it internally; the VM never returns, logs, or exposes the token. The byte buffer
//!   we hand the VM is wiped as soon as the gate returns.
//! - This module never contacts Blizzard or any network, and never writes or modifies the cookie.
//! - The cookie contains no key material: only the opaque token, the issuer signature over it, and
//!   product metadata. The verification key is inside the VM image, not the file.
//! - A valid cookie proves the file carries a genuine Blizzard-signed D2R connection cookie. It does
//!   NOT prove the running user owns that account, and a cookie copied from any owner would pass.
//!   This is a local ownership signal, not an authentication of the player (see the realm proof for
//!   the channel-bound, non-transferable check).

use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};

use bnet_crypt_vm::Vm;

use crate::ownership_check::CookiePathPlatform;

/// The largest cookie file this reader will load. Genuine cookies are a few hundred bytes; this cap
/// only rejects pathological inputs before handing them to the VM (whose own cap is 1 MiB).
const MAX_COOKIE_BYTES: u64 = 64 * 1024;

// ---------------------------------------------------------------------------
// Path resolution, file read and the startup gate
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
            "On Linux and macOS, pass --cookie-path <PATH> pointing to your Diablo II: Resurrected \
             Battle.net ClientSdk cookie.bin (there is no default location)."
                .to_owned(),
        ),
    }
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

/// Failure reading the cookie file (distinct from a failed signature check).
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

/// Compose the player-facing refusal text for a cookie that did not pass the VM gate.
fn gate_refusal(path: &Path) -> String {
    let reason = format!(
        "The Battle.net cookie at `{}` is not a valid Diablo II: Resurrected ownership cookie \
         (no genuine Blizzard-signed D2R record).",
        path.display()
    );
    with_startup_hint(&reason)
}

fn with_startup_hint(reason: &str) -> String {
    format!(
        "{reason}\n\n\
         Start Diablo II: Resurrected once through the Battle.net app and sign in, then start this \
         client again.\n\n\
         This client needs your own licensed copy of Diablo II: Resurrected."
    )
}

/// Run the startup cookie ownership gate for a player entry.
///
/// Resolves the cookie path (explicit `--cookie-path`, or the Windows default), reads it, and runs
/// the embedded `bnet-crypt-vm` gate. On success the client may start. On any failure the client
/// must not start: this returns an actionable refusal string (and shows a message box on Windows),
/// fail-closed.
///
/// The session token is handed to the VM only for the internal check and is never surfaced; the
/// file buffer is wiped before returning.
pub(crate) fn require(explicit_cookie_path: Option<&Path>) -> Result<(), String> {
    let platform = CookiePathPlatform::current();
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let path = resolve_cookie_path(explicit_cookie_path, platform, local_app_data.as_deref())
        .inspect_err(|text| show_dialog(text))?;

    // Fail closed if the bundled VM image cannot be loaded (corrupt binary).
    let Some(vm) = Vm::embedded() else {
        let text = with_startup_hint(
            "The ownership verifier could not be initialized (the embedded verification image is \
             missing or corrupt). This client binary is damaged.",
        );
        show_dialog(&text);
        return Err(text);
    };

    let mut bytes = match read_cookie_file(&path) {
        Ok(bytes) => bytes,
        Err(err) => {
            let text = file_refusal(&path, &err);
            show_dialog(&text);
            return Err(text);
        }
    };

    let ok = vm.gate_cookie(&bytes);
    // Best-effort wipe of our heap copy of the credential file; `black_box` keeps the clearing
    // from being optimized away. The VM handled the token internally and surfaced nothing.
    bytes.iter_mut().for_each(|b| *b = 0);
    black_box(&bytes);
    drop(bytes);

    if ok {
        eprintln!(
            "d2r-client: verified genuine Blizzard-signed Diablo II: Resurrected ownership cookie \
             at `{}`. Token not surfaced beyond the in-image check.",
            path.display()
        );
        // Record the accepted path in the library so the realm proof join reads the same credential.
        d2r_client_core::realm_proof::set_verified_cookie_path(path.clone());
        Ok(())
    } else {
        let text = gate_refusal(&path);
        show_dialog(&text);
        Err(text)
    }
}

/// Show the refusal in a message box on Windows; elsewhere the returned string is printed by `run`.
fn show_dialog(text: &str) {
    #[cfg(windows)]
    crate::ownership_check::show_licence_dialog(text);
    #[cfg(not(windows))]
    let _ = text;
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn non_windows_requires_explicit_path() {
        assert!(resolve_cookie_path(None, CookiePathPlatform::NonWindows, None).is_err());
    }

    #[test]
    fn embedded_vm_loads_and_rejects_garbage() {
        let vm = Vm::embedded().expect("bundled bnet-crypt-vm image must load");
        // Not a cookie: the gate must fail closed, never panic.
        assert!(!vm.gate_cookie(&[]));
        assert!(!vm.gate_cookie(b"not a cookie"));
        assert!(!vm.gate_cookie(&[0u8; 512]));
    }
}
