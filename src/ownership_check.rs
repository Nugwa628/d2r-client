//! Local licence signal before the player screens open (Windows, Linux and macOS).
//!
//! Deprecated as the startup gate (user, 2026-12-16): the default player-entry gate is now the real
//! Battle.net cookie signature check in [`crate::cookie_check`], which verifies a Blizzard-signed
//! Diablo II: Resurrected ownership cookie instead of the spoofable `ACCOUNT_TS` timestamp. This
//! module is retained (not removed) and still runs only for the explicit isolated opt-in test
//! profile (`--realm-proof-test-profile`); `ACCOUNT_TS` / Wine `user.reg` / Steam manifest code is
//! kept for reference but is no longer consulted on a normal start.
//!
//! The client ships no game data and reads the player's installed Diablo II: Resurrected. This check adds a local
//! sign that the installed copy belongs to an account that owns the game, using non-credential local metadata only:
//! - On Windows, the Battle.net app writes `HKCU\Software\Blizzard Entertainment\Battle.net\Launch Options\OSI`
//!   (`OSI` is D2R's product code) when it starts the game, and its `ACCOUNT_TS` string holds the Unix time of that
//!   sign-in. Retail offline play needs an online sign-in at least every 30 days, so the client asks for one within
//!   the same window.
//! - On Linux and macOS (and when supplied via `--ownership-path` or `D2R_OWNERSHIP_PATH`), Wine, Proton, CrossOver
//!   and Whisky store the same `ACCOUNT_TS` string in the prefix's `user.reg` under
//!   `[Software\\Blizzard Entertainment\\Battle.net\\Launch Options\\OSI]`.
//! - For Steam installations on any platform, Steam writes `steamapps/appmanifest_2536520.acf` (Diablo II:
//!   Resurrected AppID `2536520`) describing the installed depots, build ID, on-disk size, state flags and owner ID.
//!
//! Privacy and security boundary: this module reads ONLY `ACCOUNT_TS` (from the Windows registry or Wine `user.reg`)
//! and Steam install metadata (`appmanifest_2536520.acf` and `libraryfolders.vdf`). It NEVER reads, opens, parses,
//! decrypts, validates, transmits, or repurposes Battle.net authentication tokens or session cookies (`cookie.bin`,
//! `WEB_TOKEN`, `ACCOUNT`, `ACCOUNT_STATE`, `UnifiedAuth`, `EncryptionKey`), never contacts Blizzard or Valve, and
//! never touches the game process.
//!
//! Isolated opt-in test profile (`--realm-proof-test-profile` / `D2R_REALM_PROOF_TEST_PROFILE=1`):
//! - Retires `ACCOUNT_TS` inside the isolated test profile ONLY while leaving default production ownership
//!   enforcement (`ACCOUNT_TS` / Wine `user.reg` / Steam `appmanifest_2536520.acf`) 100% intact.
//! - Uses filesystem metadata ONLY (`std::fs::metadata` / `is_file()`) on the configured path (`--cookie-path` /
//!   `D2R_COOKIE_PATH`, or the conventional `%LOCALAPPDATA%\Blizzard Entertainment\ClientSdk\cookie.bin` default on
//!   Windows). It NEVER opens or reads file bytes.
//! - Verifies path plumbing and fail-closed missing-file startup ONLY. Presence at the configured path is NOT
//!   validation of game ownership, licenses, entitlements, or Battle.net credentials.
//! - Remaining limitations: no real Battle.net credentials are read or verified; production ownership enforcement
//!   remains intact by default until a supported independent signed entitlement and reviewed deployment exist.
//!
//! This local check cannot prove ownership. A modified build, registry entry or manifest file can pass it.
//!
//! Only the player entries run it (`realm` without `--check`, `cinema` without `--check`, `--ui-preview`); the
//! headless checks and test drivers do not.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The longest time since the last Battle.net sign-in for D2R (retail's offline sign-in interval).
pub(crate) const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A sign-in time this far ahead of the local clock still counts (clock drift); later ones are refused.
const CLOCK_SLACK: Duration = Duration::from_secs(24 * 60 * 60);
/// The Battle.net app's launch options for D2R (product code `OSI`), under `HKEY_CURRENT_USER`.
pub(crate) const KEY: &str = r"Software\Blizzard Entertainment\Battle.net\Launch Options\OSI";
/// The sign-in time, a decimal Unix time in seconds stored as a registry string.
pub(crate) const VALUE: &str = "ACCOUNT_TS";
/// Environment variable overriding or supplying the ownership file or directory path.
pub(crate) const OWNERSHIP_PATH_ENV: &str = "D2R_OWNERSHIP_PATH";
/// Environment variable enabling the isolated opt-in metadata-only presence test profile.
///
/// Retires `ACCOUNT_TS` inside the isolated test profile only; default production enforcement
/// stays intact whenever this test profile is not opted into.
pub(crate) const REALM_PROOF_TEST_PROFILE_ENV: &str = "D2R_REALM_PROOF_TEST_PROFILE";
/// Environment variable supplying an explicit file path for the isolated opt-in test profile.
pub(crate) const COOKIE_PATH_ENV: &str = "D2R_COOKIE_PATH";
/// Steam AppID for Diablo II: Resurrected.
pub(crate) const STEAM_APP_ID: &str = "2536520";
/// Steam app manifest filename for Diablo II: Resurrected.
pub(crate) const STEAM_MANIFEST_NAME: &str = "appmanifest_2536520.acf";

/// Steam `StateFlags` bit 2 (`0x4`): application is fully installed.
const STEAM_STATE_FULLY_INSTALLED: u64 = 0x4;
/// Minimum plausible on-disk size (1 GB) to reject empty or stub app manifests.
const STEAM_MIN_SIZE_ON_DISK: u64 = 1_000_000_000;
/// Base 64-bit public individual SteamID (`0x0110000100000000`).
const STEAM_MIN_ID64: u64 = 76_561_197_960_265_728;
/// Maximum VDF nesting depth accepted by the parser.
const MAX_VDF_DEPTH: usize = 32;
/// Maximum number of discovered Wine/Steam directories shown in a refusal suggestion.
const MAX_SUGGESTED_DIRS: usize = 8;

/// Startup configuration parsed from `--ownership-path`, `--realm-proof-test-profile`,
/// `--cookie-path`, and their environment variable counterparts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StartupConfig {
    pub path: Option<PathBuf>,
    pub realm_proof_test_profile: bool,
    pub cookie_path: Option<PathBuf>,
}

/// Target platform selector for deterministic isolated test-profile path resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CookiePathPlatform {
    Windows,
    NonWindows,
}

impl CookiePathPlatform {
    pub(crate) const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::NonWindows
        }
    }
}

/// Resolved startup enforcement mode.
///
/// Production startup keeps `ACCOUNT_TS` / Wine `user.reg` / Steam manifest enforcement intact
/// (`retire_account_ts: false`). Only the explicit isolated opt-in test profile retires
/// `ACCOUNT_TS` (`retire_account_ts: true`) to exercise metadata-only cookie path plumbing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartupMode {
    Production {
        explicit_ownership_path: Option<PathBuf>,
        retire_account_ts: bool,
    },
    IsolatedTestProfile {
        explicit_cookie_path: Option<PathBuf>,
        retire_account_ts: bool,
    },
}

impl StartupMode {
    /// Returns `true` only inside the isolated opt-in test profile where `ACCOUNT_TS` is retired.
    pub(crate) const fn retires_account_ts(&self) -> bool {
        match self {
            Self::Production { retire_account_ts, .. }
            | Self::IsolatedTestProfile { retire_account_ts, .. } => *retire_account_ts,
        }
    }
}

/// Outcome of the startup ownership or isolated test-profile check.
///
/// Explicitly distinguishes production enforcement from the isolated metadata-only presence check
/// so filesystem presence is never confused with ownership or credential validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartupCheckOutcome {
    /// Default production ownership enforcement passed (`ACCOUNT_TS` / Wine / Steam).
    ProductionOwnershipEnforced,
    /// Isolated opt-in test profile (`--realm-proof-test-profile`) verified filesystem metadata
    /// presence (`fs::metadata().is_file()`) at `path` with `ACCOUNT_TS` retired inside the test
    /// profile only.
    ///
    /// Verifies path plumbing and fail-closed missing-file startup ONLY — NEVER reads file bytes
    /// and does NOT validate ownership, licenses, entitlements, or Battle.net credentials.
    TestProfilePresenceOnly {
        path: PathBuf,
        account_ts_retired: bool,
        diagnostic: String,
    },
}

impl StartupConfig {
    fn effective_path_with(&self, env_val: Option<&str>) -> Option<PathBuf> {
        if let Some(path) = &self.path {
            return Some(path.clone());
        }
        env_val
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    pub(crate) fn is_test_profile_with(&self, env_val: Option<&str>) -> bool {
        if self.realm_proof_test_profile {
            return true;
        }
        env_val.is_some_and(|raw| {
            let trimmed = raw.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
    }

    /// Whether the isolated opt-in metadata-only test profile is selected (flag or environment).
    ///
    /// The default startup gate is the real cookie signature check in [`crate::cookie_check`]; this
    /// legacy metadata-only presence profile runs only when explicitly opted into.
    pub(crate) fn is_test_profile(&self) -> bool {
        self.is_test_profile_with(std::env::var(REALM_PROOF_TEST_PROFILE_ENV).ok().as_deref())
    }

    pub(crate) fn effective_cookie_path_with(&self, env_val: Option<&str>) -> Option<PathBuf> {
        if let Some(path) = &self.cookie_path {
            return Some(path.clone());
        }
        env_val
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    /// Validates startup flags and resolves whether default production enforcement or the isolated
    /// opt-in test profile applies.
    ///
    /// Fails closed whenever `--cookie-path` (or `D2R_COOKIE_PATH`) is set without explicitly
    /// opting into `--realm-proof-test-profile` (or `D2R_REALM_PROOF_TEST_PROFILE=1`).
    pub(crate) fn resolve_mode(&self) -> Result<StartupMode, String> {
        let ownership_env = std::env::var(OWNERSHIP_PATH_ENV).ok();
        let test_profile_env = std::env::var(REALM_PROOF_TEST_PROFILE_ENV).ok();
        let cookie_env = std::env::var(COOKIE_PATH_ENV).ok();
        self.resolve_mode_with(
            ownership_env.as_deref(),
            test_profile_env.as_deref(),
            cookie_env.as_deref(),
        )
    }

    pub(crate) fn resolve_mode_with(
        &self,
        ownership_env: Option<&str>,
        test_profile_env: Option<&str>,
        cookie_env: Option<&str>,
    ) -> Result<StartupMode, String> {
        let test_profile = self.is_test_profile_with(test_profile_env);
        let explicit_cookie_path = self.effective_cookie_path_with(cookie_env);

        if !test_profile {
            if self.cookie_path.is_some() || explicit_cookie_path.is_some() {
                return Err(format!(
                    "`--cookie-path` / `{COOKIE_PATH_ENV}` is restricted to the isolated opt-in test \
                     profile (`--realm-proof-test-profile` / `{REALM_PROOF_TEST_PROFILE_ENV}=1`). \
                     Refusing startup (fail-closed): production ownership enforcement (`ACCOUNT_TS` / \
                     Wine `user.reg` / Steam `{STEAM_MANIFEST_NAME}`) remains active until a supported \
                     independent signed entitlement and reviewed deployment are available. File \
                     presence in the isolated test profile verifies path plumbing only and does NOT \
                     validate ownership, entitlements, or Battle.net credentials."
                ));
            }
            return Ok(StartupMode::Production {
                explicit_ownership_path: self.effective_path_with(ownership_env),
                retire_account_ts: false,
            });
        }

        Ok(StartupMode::IsolatedTestProfile {
            explicit_cookie_path,
            retire_account_ts: true,
        })
    }
}

/// Extracts `--ownership-path`, `--realm-proof-test-profile`, and `--cookie-path` from startup
/// arguments without altering any other command-line switches.
pub(crate) fn take_startup_flags(args: &mut Vec<String>) -> Result<StartupConfig, String> {
    let mut cfg = StartupConfig::default();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--ownership-path" {
            if i + 1 >= args.len() {
                return Err("--ownership-path requires a file or directory path".to_owned());
            }
            if crate::realm_proof::is_recognized_cli_flag(&args[i + 1]) {
                return Err(format!("--ownership-path requires a file or directory path, got flag '{}'", args[i + 1]));
            }
            let path = args.remove(i + 1);
            args.remove(i);
            if path.trim().is_empty() {
                return Err("--ownership-path requires a non-empty file or directory path".to_owned());
            }
            cfg.path = Some(PathBuf::from(path));
            continue;
        }
        if let Some(rest) = args[i].strip_prefix("--ownership-path=") {
            if rest.trim().is_empty() {
                return Err("--ownership-path= requires a non-empty file or directory path".to_owned());
            }
            cfg.path = Some(PathBuf::from(rest));
            args.remove(i);
            continue;
        }
        if args[i] == "--realm-proof-test-profile" {
            cfg.realm_proof_test_profile = true;
            args.remove(i);
            continue;
        }
        if args[i] == "--cookie-path" {
            if i + 1 >= args.len() {
                return Err("--cookie-path requires a file path".to_owned());
            }
            if crate::realm_proof::is_recognized_cli_flag(&args[i + 1]) {
                return Err(format!("--cookie-path requires a file path, got flag '{}'", args[i + 1]));
            }
            let path = args.remove(i + 1);
            args.remove(i);
            if path.trim().is_empty() {
                return Err("--cookie-path requires a non-empty file path".to_owned());
            }
            cfg.cookie_path = Some(PathBuf::from(path));
            continue;
        }
        if let Some(rest) = args[i].strip_prefix("--cookie-path=") {
            if rest.trim().is_empty() {
                return Err("--cookie-path= requires a non-empty file path".to_owned());
            }
            cfg.cookie_path = Some(PathBuf::from(rest));
            args.remove(i);
            continue;
        }
        i += 1;
    }
    Ok(cfg)
}

/// The outcome of the check for one reading of [`VALUE`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Signed in through Battle.net this long ago, within [`MAX_AGE`].
    Recent(Duration),
    /// No launch of D2R through the Battle.net app for this user (no key or no value).
    Missing,
    /// The value is not a Unix time.
    Malformed,
    /// The last sign-in is older than [`MAX_AGE`].
    Stale(Duration),
    /// The sign-in time lies more than [`CLOCK_SLACK`] after the local clock.
    Future,
}

impl Verdict {
    pub(crate) fn passes(&self) -> bool {
        matches!(self, Verdict::Recent(_))
    }

    fn short_reason(&self) -> String {
        match self {
            Verdict::Recent(age) => format!("valid sign-in {} days ago", age.as_secs() / 86_400),
            Verdict::Missing => format!("missing {VALUE} in Battle.net Launch Options\\OSI"),
            Verdict::Malformed => format!("malformed {VALUE} (not a Unix timestamp)"),
            Verdict::Stale(age) => format!(
                "stale Battle.net sign-in ({} days ago; must be within {} days)",
                age.as_secs() / 86_400,
                MAX_AGE.as_secs() / 86_400
            ),
            Verdict::Future => format!("{VALUE} timestamp lies in the future"),
        }
    }
}

/// Judges one reading of [`VALUE`] (`None`: key or value absent) at Unix time `now`.
pub(crate) fn judge(value: Option<&str>, now: u64) -> Verdict {
    let Some(value) = value else { return Verdict::Missing };
    let Ok(at) = value.trim().parse::<u64>() else { return Verdict::Malformed };
    if at > now.saturating_add(CLOCK_SLACK.as_secs()) {
        return Verdict::Future;
    }
    let age = Duration::from_secs(now.saturating_sub(at));
    if age > MAX_AGE {
        Verdict::Stale(age)
    } else {
        Verdict::Recent(age)
    }
}

/// The player-facing text for a refused Battle.net timestamp verdict.
pub(crate) fn refusal(verdict: &Verdict) -> String {
    const START: &str = "Start Diablo II: Resurrected once through the Battle.net app and sign in, then start this \
                         client again.";
    let reason = match verdict {
        Verdict::Recent(_) => return String::new(),
        Verdict::Missing => "No Diablo II: Resurrected launch through the Battle.net app was found for this Windows \
                             user."
            .to_string(),
        Verdict::Malformed => "The Battle.net launch record of Diablo II: Resurrected could not be read.".to_string(),
        Verdict::Stale(age) => format!(
            "The last Battle.net sign-in for Diablo II: Resurrected was {} days ago. Like the game's own offline \
             mode, this client needs a sign-in within the last {} days.",
            age.as_secs() / 86_400,
            MAX_AGE.as_secs() / 86_400
        ),
        Verdict::Future => "The Battle.net launch record of Diablo II: Resurrected lies in the future. Check the \
                            system clock."
            .to_string(),
    };
    format!("{reason}\n\n{START}\n\nThis client needs your own licensed copy of Diablo II: Resurrected.")
}

// ---------------------------------------------------------------------------
// Wine / Proton / CrossOver / Whisky `user.reg` parser
// ---------------------------------------------------------------------------

/// Parses a Wine / Proton / CrossOver / Whisky `user.reg` file and returns the string value of
/// `"ACCOUNT_TS"` inside `[Software\\Blizzard Entertainment\\Battle.net\\Launch Options\\OSI]`.
///
/// Only `"ACCOUNT_TS"` is read; credential values (`WEB_TOKEN`, `ACCOUNT`, `ACCOUNT_STATE`, etc.)
/// are never parsed or retained.
pub(crate) fn parse_wine_user_reg(content: &str) -> Option<String> {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut in_osi_section = false;
    let mut in_continuation = false;
    let mut account_ts: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_continuation = false;
            in_osi_section = line
                .find(']')
                .is_some_and(|close| is_osi_section_header(&line[1..close]));
            continue;
        }
        if !in_osi_section {
            continue;
        }
        if in_continuation {
            in_continuation = line.ends_with('\\');
            continue;
        }
        let Some((name, after_name)) = parse_reg_quoted_str(line) else {
            in_continuation = line.ends_with('\\');
            continue;
        };
        if !name.eq_ignore_ascii_case(VALUE) {
            // Skip every other value (including credentials) without parsing its payload.
            in_continuation = line.ends_with('\\');
            continue;
        }
        let Some(rhs) = after_name.trim_start().strip_prefix('=') else {
            continue;
        };
        let rhs = rhs.trim_start();
        if let Some((val, trailing)) = parse_reg_quoted_str(rhs)
            && trailing.trim().is_empty()
        {
            account_ts = Some(val);
        }
    }
    account_ts
}

fn is_osi_section_header(raw_header: &str) -> bool {
    let normalized = unescape_reg_backslashes(raw_header);
    let trimmed = normalized.trim();
    let without_root = strip_ascii_prefix_ci(trimmed, r"HKEY_CURRENT_USER\")
        .or_else(|| strip_ascii_prefix_ci(trimmed, r"HKCU\"))
        .unwrap_or(trimmed);
    without_root.eq_ignore_ascii_case(KEY)
}

fn strip_ascii_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    if text.len() >= prefix.len() && text.is_char_boundary(prefix.len()) {
        let (head, tail) = text.split_at(prefix.len());
        if head.eq_ignore_ascii_case(prefix) {
            return Some(tail);
        }
    }
    None
}

fn unescape_reg_backslashes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'\\') {
            chars.next();
            out.push('\\');
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_reg_quoted_str(input: &str) -> Option<(String, &str)> {
    let rest = input.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((idx, c)) = chars.next() {
        match c {
            '"' => return Some((out, &rest[idx + 1..])),
            '\\' => {
                let (_, escaped) = chars.next()?;
                match escaped {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

fn read_wine_user_reg_file(path: &Path) -> Result<Option<String>, String> {
    // Read raw bytes and decode lossily: unrelated Wine registry sections often contain legacy
    // non-UTF-8 bytes, while the Battle.net OSI section and ACCOUNT_TS are pure ASCII.
    let bytes = fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(parse_wine_user_reg(&text))
}

// ---------------------------------------------------------------------------
// Valve KeyValues (VDF) text parser & Steam `appmanifest_2536520.acf` validator
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum VdfValue {
    Str(String),
    Object(Vec<(String, VdfValue)>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum VdfToken {
    Str(String),
    LBrace,
    RBrace,
}

fn tokenize_vdf(input: &str) -> Result<Vec<VdfToken>, String> {
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'{' {
            tokens.push(VdfToken::LBrace);
            i += 1;
            continue;
        }
        if b == b'}' {
            tokens.push(VdfToken::RBrace);
            i += 1;
            continue;
        }
        if b == b'"' {
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < bytes.len() {
                let ch = input[i..].chars().next().unwrap();
                i += ch.len_utf8();
                match ch {
                    '"' => {
                        closed = true;
                        break;
                    }
                    '\\' => {
                        if i >= bytes.len() {
                            return Err("unterminated escape sequence in quoted VDF string".to_owned());
                        }
                        let esc = input[i..].chars().next().unwrap();
                        i += esc.len_utf8();
                        match esc {
                            '\\' => s.push('\\'),
                            '"' => s.push('"'),
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            other => s.push(other),
                        }
                    }
                    other => s.push(other),
                }
            }
            if !closed {
                return Err("unterminated quoted VDF string".to_owned());
            }
            tokens.push(VdfToken::Str(s));
            continue;
        }
        // Unquoted VDF atom.
        let start = i;
        while i < bytes.len() {
            let c = bytes[i];
            if c.is_ascii_whitespace() || c == b'{' || c == b'}' || c == b'"' {
                break;
            }
            if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                break;
            }
            i += 1;
        }
        tokens.push(VdfToken::Str(input[start..i].to_owned()));
    }
    Ok(tokens)
}

fn parse_vdf(input: &str) -> Result<Vec<(String, VdfValue)>, String> {
    let tokens = tokenize_vdf(input)?;
    if tokens.is_empty() {
        return Err("empty VDF document".to_owned());
    }
    let mut pos = 0;
    let entries = parse_vdf_entries(&tokens, &mut pos, 0, false)?;
    if entries.is_empty() {
        return Err("empty VDF document".to_owned());
    }
    Ok(entries)
}

fn parse_vdf_entries(
    tokens: &[VdfToken],
    pos: &mut usize,
    depth: usize,
    expect_rbrace: bool,
) -> Result<Vec<(String, VdfValue)>, String> {
    if depth > MAX_VDF_DEPTH {
        return Err("VDF nesting depth exceeded".to_owned());
    }
    let mut entries = Vec::new();
    while *pos < tokens.len() {
        match &tokens[*pos] {
            VdfToken::RBrace => {
                if expect_rbrace {
                    *pos += 1;
                    return Ok(entries);
                }
                return Err("unexpected closing brace '}' at top level".to_owned());
            }
            VdfToken::LBrace => {
                return Err("unexpected opening brace '{' without key".to_owned());
            }
            VdfToken::Str(key) => {
                let key = key.clone();
                *pos += 1;
                let Some(next) = tokens.get(*pos) else {
                    return Err(format!("missing value for VDF key \"{key}\""));
                };
                match next {
                    VdfToken::Str(val) => {
                        let val = val.clone();
                        *pos += 1;
                        entries.push((key, VdfValue::Str(val)));
                    }
                    VdfToken::LBrace => {
                        *pos += 1;
                        let children = parse_vdf_entries(tokens, pos, depth + 1, true)?;
                        entries.push((key, VdfValue::Object(children)));
                    }
                    VdfToken::RBrace => {
                        return Err(format!("missing value for VDF key \"{key}\" before '}}'"));
                    }
                }
            }
        }
    }
    if expect_rbrace {
        return Err("unclosed VDF block (missing '}')".to_owned());
    }
    Ok(entries)
}

fn vdf_get_ci<'a>(entries: &'a [(String, VdfValue)], key: &str) -> Option<&'a VdfValue> {
    entries
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

fn vdf_get_str_ci<'a>(entries: &'a [(String, VdfValue)], key: &str) -> Option<&'a str> {
    match vdf_get_ci(entries, key) {
        Some(VdfValue::Str(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn vdf_get_obj_ci<'a>(entries: &'a [(String, VdfValue)], key: &str) -> Option<&'a [(String, VdfValue)]> {
    match vdf_get_ci(entries, key) {
        Some(VdfValue::Object(children)) => Some(children.as_slice()),
        _ => None,
    }
}

/// Validated metadata extracted from a Steam `appmanifest_2536520.acf` file.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SteamManifestInfo {
    pub install_dir: String,
    pub build_id: u64,
    pub size_on_disk: u64,
    pub last_owner: u64,
    pub valid_depots: usize,
}

/// Specific validation failure for a Steam `appmanifest_2536520.acf` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SteamManifestError {
    Io(String),
    InvalidVdf(String),
    MissingAppState,
    WrongAppId(Option<String>),
    MissingInstallDir,
    IncompleteStateFlags(Option<String>),
    InvalidBuildId(Option<String>),
    SizeTooSmall { raw: Option<String>, parsed: Option<u64> },
    InvalidLastOwner(Option<String>),
    InvalidInstalledDepots(String),
}

impl SteamManifestError {
    pub(crate) fn description(&self) -> String {
        match self {
            Self::Io(err) => format!("could not read Steam manifest: {err}"),
            Self::InvalidVdf(err) => format!("invalid Steam VDF/ACF syntax ({err})"),
            Self::MissingAppState => "missing top-level \"AppState\" block".to_owned(),
            Self::WrongAppId(Some(got)) => format!(
                "wrong Steam appid \"{got}\" (expected \"{STEAM_APP_ID}\" for Diablo II: Resurrected)"
            ),
            Self::WrongAppId(None) => format!(
                "missing \"appid\" field (expected \"{STEAM_APP_ID}\" for Diablo II: Resurrected)"
            ),
            Self::MissingInstallDir => "missing or blank \"installdir\" field".to_owned(),
            Self::IncompleteStateFlags(Some(raw)) => format!(
                "incomplete Steam \"StateFlags\" \"{raw}\" (bit 0x4 / Fully Installed is not set)"
            ),
            Self::IncompleteStateFlags(None) => {
                "missing \"StateFlags\" field (must have bit 0x4 / Fully Installed set)".to_owned()
            }
            Self::InvalidBuildId(Some(raw)) => {
                format!("invalid \"buildid\" \"{raw}\" (must be a positive integer)")
            }
            Self::InvalidBuildId(None) => "missing \"buildid\" field".to_owned(),
            Self::SizeTooSmall { parsed: Some(bytes), .. } => format!(
                "\"SizeOnDisk\" is {bytes} bytes (must be at least {STEAM_MIN_SIZE_ON_DISK} bytes / 1 GB)"
            ),
            Self::SizeTooSmall { raw: Some(raw), parsed: None } => format!(
                "invalid \"SizeOnDisk\" \"{raw}\" (must be at least {STEAM_MIN_SIZE_ON_DISK} bytes / 1 GB)"
            ),
            Self::SizeTooSmall { raw: None, parsed: None } => format!(
                "missing \"SizeOnDisk\" field (must be at least {STEAM_MIN_SIZE_ON_DISK} bytes / 1 GB)"
            ),
            Self::InvalidLastOwner(Some(raw)) => format!(
                "invalid \"LastOwner\" \"{raw}\" (must be a valid 64-bit SteamID >= {STEAM_MIN_ID64})"
            ),
            Self::InvalidLastOwner(None) => {
                format!("missing \"LastOwner\" field (must be a valid 64-bit SteamID >= {STEAM_MIN_ID64})")
            }
            Self::InvalidInstalledDepots(detail) => format!("invalid \"InstalledDepots\": {detail}"),
        }
    }
}

/// Strictly validates the contents of a Steam `appmanifest_2536520.acf` manifest.
pub(crate) fn validate_steam_manifest(content: &str) -> Result<SteamManifestInfo, SteamManifestError> {
    let root = parse_vdf(content).map_err(SteamManifestError::InvalidVdf)?;
    let app_state = vdf_get_obj_ci(&root, "AppState").ok_or(SteamManifestError::MissingAppState)?;

    let app_id = vdf_get_str_ci(app_state, "appid");
    if app_id != Some(STEAM_APP_ID) {
        return Err(SteamManifestError::WrongAppId(app_id.map(str::to_owned)));
    }

    let install_dir = vdf_get_str_ci(app_state, "installdir")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(SteamManifestError::MissingInstallDir)?
        .to_owned();

    let state_flags_raw = vdf_get_str_ci(app_state, "StateFlags");
    let state_flags = state_flags_raw
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&flags| (flags & STEAM_STATE_FULLY_INSTALLED) != 0);
    if state_flags.is_none() {
        return Err(SteamManifestError::IncompleteStateFlags(
            state_flags_raw.map(str::to_owned),
        ));
    }

    let build_id_raw = vdf_get_str_ci(app_state, "buildid");
    let Some(build_id) = build_id_raw
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&id| id > 0)
    else {
        return Err(SteamManifestError::InvalidBuildId(build_id_raw.map(str::to_owned)));
    };

    let size_raw = vdf_get_str_ci(app_state, "SizeOnDisk");
    let parsed_size = size_raw.and_then(|s| s.trim().parse::<u64>().ok());
    let Some(size_on_disk) = parsed_size.filter(|&size| size >= STEAM_MIN_SIZE_ON_DISK) else {
        return Err(SteamManifestError::SizeTooSmall {
            raw: size_raw.map(str::to_owned),
            parsed: parsed_size,
        });
    };

    let owner_raw = vdf_get_str_ci(app_state, "LastOwner");
    let Some(last_owner) = owner_raw
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&id| id >= STEAM_MIN_ID64)
    else {
        return Err(SteamManifestError::InvalidLastOwner(owner_raw.map(str::to_owned)));
    };

    let depots = vdf_get_obj_ci(app_state, "InstalledDepots").ok_or_else(|| {
        SteamManifestError::InvalidInstalledDepots("missing \"InstalledDepots\" sub-block".to_owned())
    })?;
    if depots.is_empty() {
        return Err(SteamManifestError::InvalidInstalledDepots(
            "\"InstalledDepots\" sub-block is empty".to_owned(),
        ));
    }

    let mut valid_depots = 0usize;
    for (depot_id, value) in depots {
        if !depot_id.trim().parse::<u64>().is_ok_and(|id| id > 0) {
            continue;
        }
        let VdfValue::Object(fields) = value else {
            continue;
        };
        let manifest_ok = vdf_get_str_ci(fields, "manifest")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .is_some_and(|m| m > 0);
        let size_ok = vdf_get_str_ci(fields, "size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .is_some_and(|sz| sz > 0);
        if manifest_ok && size_ok {
            valid_depots += 1;
        }
    }
    if valid_depots == 0 {
        return Err(SteamManifestError::InvalidInstalledDepots(
            "no depot entry has both a non-zero numeric \"manifest\" and non-zero numeric \"size\"".to_owned(),
        ));
    }

    Ok(SteamManifestInfo {
        install_dir,
        build_id,
        size_on_disk,
        last_owner,
        valid_depots,
    })
}

pub(crate) fn validate_steam_manifest_file(path: &Path) -> Result<SteamManifestInfo, SteamManifestError> {
    let bytes = fs::read(path).map_err(|e| SteamManifestError::Io(format!("{}: {e}", path.display())))?;
    let text = String::from_utf8_lossy(&bytes);
    validate_steam_manifest(&text)
}

/// Parses Steam's `libraryfolders.vdf` (both modern object format and legacy string format) and
/// returns all discovered library root paths.
pub(crate) fn parse_steam_library_folders(content: &str) -> Vec<PathBuf> {
    let Ok(root) = parse_vdf(content) else {
        return Vec::new();
    };
    let Some(folders) = vdf_get_obj_ci(&root, "libraryfolders") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in folders {
        let maybe_path = match value {
            VdfValue::Object(fields) => vdf_get_str_ci(fields, "path"),
            VdfValue::Str(path) if !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()) => {
                Some(path.as_str())
            }
            _ => None,
        };
        if let Some(raw) = maybe_path {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                push_unique_path(&mut out, PathBuf::from(trimmed));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Path discovery & evaluation
// ---------------------------------------------------------------------------

/// Environment inputs for automatic ownership path discovery.
#[derive(Clone, Debug, Default)]
pub(crate) struct DiscoveryEnv {
    pub home: Option<PathBuf>,
    pub wine_prefix: Option<PathBuf>,
    pub extra_steam_roots: Vec<PathBuf>,
    pub include_unix_defaults: bool,
    pub include_macos_defaults: bool,
}

/// Paths discovered on disk while searching for Wine / Proton / CrossOver / Whisky / Steam records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiscoveredPaths {
    pub user_reg_files: Vec<PathBuf>,
    pub steam_manifests: Vec<PathBuf>,
    pub candidate_dirs: Vec<PathBuf>,
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.iter().any(|existing| existing == &path) {
        list.push(path);
    }
}

fn sorted_child_dirs(parent: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn expand_steam_libraries(initial_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut libraries = Vec::new();
    for root in initial_roots {
        if root.is_dir() {
            push_unique_path(&mut libraries, root.clone());
        }
    }
    let mut idx = 0;
    while idx < libraries.len() {
        let root = libraries[idx].clone();
        idx += 1;
        for vdf in [
            root.join("steamapps").join("libraryfolders.vdf"),
            root.join("config").join("libraryfolders.vdf"),
        ] {
            if let Ok(bytes) = fs::read(&vdf) {
                let text = String::from_utf8_lossy(&bytes);
                for lib in parse_steam_library_folders(&text) {
                    if lib.is_dir() {
                        push_unique_path(&mut libraries, lib);
                    }
                }
            }
        }
    }
    libraries
}

/// Probes standard Wine, Proton, CrossOver, Whisky and Steam locations described by `env`.
pub(crate) fn discover_paths(env: &DiscoveryEnv) -> DiscoveredPaths {
    let mut out = DiscoveredPaths::default();

    // 1. Explicit $WINEPREFIX (Linux / macOS).
    if let Some(pfx) = &env.wine_prefix
        && pfx.is_dir()
    {
        push_unique_path(&mut out.candidate_dirs, pfx.clone());
        let direct = pfx.join("user.reg");
        if direct.is_file() {
            push_unique_path(&mut out.user_reg_files, direct);
        } else {
            let nested = pfx.join("pfx").join("user.reg");
            if nested.is_file() {
                push_unique_path(&mut out.user_reg_files, nested);
            }
        }
    }

    // 2. Steam roots + secondary libraries from libraryfolders.vdf.
    let mut steam_roots = env.extra_steam_roots.clone();
    if let Some(home) = &env.home {
        if env.include_unix_defaults {
            for rel in [
                ".local/share/Steam",
                ".steam/steam",
                ".steam/root",
                ".var/app/com.valvesoftware.Steam/.local/share/Steam",
                ".var/app/com.valvesoftware.Steam/.steam/steam",
            ] {
                push_unique_path(&mut steam_roots, home.join(rel));
            }
        }
        if env.include_macos_defaults {
            push_unique_path(&mut steam_roots, home.join("Library/Application Support/Steam"));
        }
    }

    let libraries = expand_steam_libraries(&steam_roots);
    for lib in libraries {
        let steamapps = lib.join("steamapps");
        if steamapps.is_dir() {
            push_unique_path(&mut out.candidate_dirs, steamapps.clone());
        }
        let manifest = steamapps.join(STEAM_MANIFEST_NAME);
        if manifest.is_file() {
            push_unique_path(&mut out.steam_manifests, manifest);
        }
        if env.include_unix_defaults || env.include_macos_defaults {
            let proton_pfx = steamapps.join("compatdata").join(STEAM_APP_ID).join("pfx");
            if proton_pfx.is_dir() {
                push_unique_path(&mut out.candidate_dirs, proton_pfx.clone());
                let reg = proton_pfx.join("user.reg");
                if reg.is_file() {
                    push_unique_path(&mut out.user_reg_files, reg);
                }
            }
        }
    }

    // 3. Standard Wine, Lutris/Games, CrossOver and Whisky prefixes.
    if let Some(home) = &env.home {
        if env.include_unix_defaults {
            let default_wine = home.join(".wine");
            if default_wine.is_dir() {
                push_unique_path(&mut out.candidate_dirs, default_wine.clone());
                let reg = default_wine.join("user.reg");
                if reg.is_file() {
                    push_unique_path(&mut out.user_reg_files, reg);
                }
            }
            let games_dir = home.join("Games");
            for child in sorted_child_dirs(&games_dir) {
                let reg = child.join("user.reg");
                if reg.is_file() {
                    push_unique_path(&mut out.candidate_dirs, child);
                    push_unique_path(&mut out.user_reg_files, reg);
                } else {
                    let nested_pfx = child.join("pfx");
                    let nested_reg = nested_pfx.join("user.reg");
                    if nested_reg.is_file() {
                        push_unique_path(&mut out.candidate_dirs, nested_pfx);
                        push_unique_path(&mut out.user_reg_files, nested_reg);
                    }
                }
            }
        }
        if env.include_macos_defaults {
            let bottles_roots = [
                home.join("Library/Application Support/CrossOver/Bottles"),
                home.join("Library/Containers/com.isaacmarovitz.Whisky/Bottles"),
            ];
            for bottles_root in bottles_roots {
                for bottle in sorted_child_dirs(&bottles_root) {
                    push_unique_path(&mut out.candidate_dirs, bottle.clone());
                    let reg = bottle.join("user.reg");
                    if reg.is_file() {
                        push_unique_path(&mut out.user_reg_files, reg);
                    }
                }
            }
        }
    }

    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnershipFileKind {
    WineUserReg,
    SteamManifest,
}

fn classify_ownership_file(path: &Path) -> Result<OwnershipFileKind, String> {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if ext.eq_ignore_ascii_case("reg") {
            return Ok(OwnershipFileKind::WineUserReg);
        }
        if ext.eq_ignore_ascii_case("acf") {
            return Ok(OwnershipFileKind::SteamManifest);
        }
    }
    let bytes = fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.strip_prefix('\u{FEFF}').unwrap_or(&text).trim_start();
    if trimmed.starts_with("WINE REGISTRY") || trimmed.contains("[Software\\") {
        return Ok(OwnershipFileKind::WineUserReg);
    }
    if trimmed.contains("\"AppState\"") || trimmed.contains("\"appstate\"") {
        return Ok(OwnershipFileKind::SteamManifest);
    }
    Err(format!(
        "unrecognized ownership file `{}`: expected a Wine/Proton/CrossOver/Whisky user.reg or Steam {STEAM_MANIFEST_NAME}",
        path.display()
    ))
}

fn check_single_file(path: &Path, kind: OwnershipFileKind, now: u64) -> Result<(), String> {
    match kind {
        OwnershipFileKind::WineUserReg => {
            let ts = read_wine_user_reg_file(path)?;
            let verdict = judge(ts.as_deref(), now);
            if verdict.passes() {
                Ok(())
            } else {
                Err(verdict.short_reason())
            }
        }
        OwnershipFileKind::SteamManifest => {
            validate_steam_manifest_file(path)
                .map(|_| ())
                .map_err(|e| e.description())
        }
    }
}

/// Checks an explicitly provided `--ownership-path` (or `D2R_OWNERSHIP_PATH`).
///
/// Accepts a Wine/Proton/CrossOver/Whisky `user.reg` file (or prefix directory containing it)
/// or a Steam `appmanifest_2536520.acf` file (or `steamapps/` / Steam root directory containing it).
pub(crate) fn check_explicit_path(path: &Path, now: u64) -> Result<(), String> {
    const HINT: &str = "Pass --ownership-path <PATH> pointing to a Wine/Proton/CrossOver/Whisky user.reg \
                        (or prefix directory) or a Steam appmanifest_2536520.acf (or steamapps directory).";

    if !path.exists() {
        return Err(format!(
            "The supplied ownership path `{}` does not exist.\n\n{HINT}\n\n\
             This client needs your own licensed copy of Diablo II: Resurrected.",
            path.display()
        ));
    }

    if path.is_dir() {
        let candidates = [
            (path.join("user.reg"), OwnershipFileKind::WineUserReg),
            (path.join("pfx").join("user.reg"), OwnershipFileKind::WineUserReg),
            (path.join(STEAM_MANIFEST_NAME), OwnershipFileKind::SteamManifest),
            (
                path.join("steamapps").join(STEAM_MANIFEST_NAME),
                OwnershipFileKind::SteamManifest,
            ),
        ];
        let mut found_any = false;
        let mut failures = Vec::new();
        for (candidate, kind) in candidates {
            if !candidate.is_file() {
                continue;
            }
            found_any = true;
            match check_single_file(&candidate, kind, now) {
                Ok(()) => return Ok(()),
                Err(reason) => failures.push(format!("  - {}: {reason}", candidate.display())),
            }
        }
        if !found_any {
            return Err(format!(
                "No Wine `user.reg` or Steam `{STEAM_MANIFEST_NAME}` was found inside `{}`.\n\n{HINT}\n\n\
                 This client needs your own licensed copy of Diablo II: Resurrected.",
                path.display()
            ));
        }
        return Err(format!(
            "No valid Diablo II: Resurrected ownership record passed in `{}`:\n{}\n\n\
             Start Diablo II: Resurrected once through the Battle.net app (or verify the Steam installation), \
             then start this client again.\n\n\
             This client needs your own licensed copy of Diablo II: Resurrected.",
            path.display(),
            failures.join("\n")
        ));
    }

    let kind = match classify_ownership_file(path) {
        Ok(k) => k,
        Err(reason) => {
            return Err(format!(
                "{reason}\n\n{HINT}\n\nThis client needs your own licensed copy of Diablo II: Resurrected."
            ));
        }
    };
    match check_single_file(path, kind, now) {
        Ok(()) => Ok(()),
        Err(reason) => Err(format!(
            "Ownership check failed for `{}`: {reason}.\n\n\
             Start Diablo II: Resurrected once through the Battle.net app (or verify the Steam installation), \
             then start this client again.\n\n\
             This client needs your own licensed copy of Diablo II: Resurrected.",
            path.display()
        )),
    }
}

/// Evaluates an optional native Windows Battle.net verdict together with auto-discovered Wine /
/// Proton / CrossOver / Whisky / Steam files, returning an actionable refusal if none pass.
pub(crate) fn check_auto_discovered(
    native_verdict: Option<Verdict>,
    paths: &DiscoveredPaths,
    now: u64,
) -> Result<(), String> {
    if native_verdict.as_ref().is_some_and(Verdict::passes) {
        return Ok(());
    }

    let mut failures = Vec::new();
    for reg_path in &paths.user_reg_files {
        match check_single_file(reg_path, OwnershipFileKind::WineUserReg, now) {
            Ok(()) => return Ok(()),
            Err(reason) => failures.push(format!("  - {}: {reason}", reg_path.display())),
        }
    }
    for acf_path in &paths.steam_manifests {
        match check_single_file(acf_path, OwnershipFileKind::SteamManifest, now) {
            Ok(()) => return Ok(()),
            Err(reason) => failures.push(format!("  - {}: {reason}", acf_path.display())),
        }
    }

    let mut sections = Vec::new();
    if let Some(ref verdict) = native_verdict {
        sections.push(refusal(verdict));
    } else {
        sections.push(
            "No valid Diablo II: Resurrected Battle.net sign-in (Wine/Proton/CrossOver/Whisky user.reg) or \
             Steam installation manifest (appmanifest_2536520.acf) was found.\n\n\
             Start Diablo II: Resurrected once through the Battle.net app and sign in (or ensure it is fully \
             installed via Steam), then start this client again.\n\n\
             This client needs your own licensed copy of Diablo II: Resurrected."
                .to_owned(),
        );
    }

    if !failures.is_empty() {
        sections.push(format!("Checked ownership files that did not pass:\n{}", failures.join("\n")));
    }

    if !paths.candidate_dirs.is_empty() {
        let mut lines: Vec<String> = paths
            .candidate_dirs
            .iter()
            .take(MAX_SUGGESTED_DIRS)
            .map(|d| format!("  - {}", d.display()))
            .collect();
        if paths.candidate_dirs.len() > MAX_SUGGESTED_DIRS {
            lines.push(format!("  - ... ({} more)", paths.candidate_dirs.len() - MAX_SUGGESTED_DIRS));
        }
        sections.push(format!("Detected Wine/Steam directories:\n{}", lines.join("\n")));
    }

    sections.push(format!(
        "If your installation is in another location, pass `--ownership-path <PATH>` (or set `{OWNERSHIP_PATH_ENV}`) \
         pointing to a Wine/Proton/CrossOver/Whisky `user.reg`, a Wine prefix directory, a Steam `{STEAM_MANIFEST_NAME}`, \
         or a Steam `steamapps` directory."
    ));

    Err(sections.join("\n\n"))
}

#[cfg(windows)]
fn platform_discovery_env() -> DiscoveryEnv {
    let mut steam_roots = win::steam_install_paths();
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Ok(dir) = std::env::var(var)
            && !dir.trim().is_empty()
        {
            push_unique_path(&mut steam_roots, PathBuf::from(dir).join("Steam"));
        }
    }
    for fallback in [r"C:\Program Files (x86)\Steam", r"C:\Program Files\Steam"] {
        push_unique_path(&mut steam_roots, PathBuf::from(fallback));
    }
    DiscoveryEnv {
        home: None,
        wine_prefix: None,
        extra_steam_roots: steam_roots,
        include_unix_defaults: false,
        include_macos_defaults: false,
    }
}

#[cfg(not(windows))]
fn platform_discovery_env() -> DiscoveryEnv {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let wine_prefix = std::env::var_os("WINEPREFIX")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    DiscoveryEnv {
        home,
        wine_prefix,
        extra_steam_roots: Vec::new(),
        include_unix_defaults: true,
        include_macos_defaults: cfg!(target_os = "macos"),
    }
}

// ---------------------------------------------------------------------------
// Isolated opt-in test profile: cookie path plumbing & metadata-only presence
// ---------------------------------------------------------------------------

/// Resolves the conventional Windows local appdata path
/// (`%LOCALAPPDATA%\Blizzard Entertainment\ClientSdk\cookie.bin`) inside the isolated opt-in test
/// profile from an injectable `local_app_data` root.
///
/// Path assembly ONLY: the isolated test profile never opens, reads, parses, decrypts, or
/// validates file bytes, and presence at this path is NOT ownership or credential validation.
pub(crate) fn default_windows_test_profile_cookie_path(
    local_app_data: Option<&Path>,
) -> Result<PathBuf, String> {
    let base = local_app_data
        .filter(|p| !p.as_os_str().is_empty())
        .filter(|p| p.to_str().is_none_or(|s| !s.trim().is_empty()))
        .ok_or_else(|| {
            format!(
                "Isolated test profile (--realm-proof-test-profile) could not resolve the default \
                 Windows local appdata path because LOCALAPPDATA is unset or empty. Pass \
                 --cookie-path <PATH> (or set {COOKIE_PATH_ENV}) to test path plumbing. Note: this \
                 isolated test profile checks filesystem metadata presence only and does NOT \
                 validate ownership, entitlements, or Battle.net credentials."
            )
        })?;
    Ok(base
        .join("Blizzard Entertainment")
        .join("ClientSdk")
        .join("cookie.bin"))
}

/// Resolves the target file path for the isolated opt-in test profile (`--realm-proof-test-profile`).
///
/// - Windows: uses explicit `--cookie-path` / `D2R_COOKIE_PATH` if supplied, else falls back to
///   [`default_windows_test_profile_cookie_path`].
/// - Linux / non-Windows: requires an explicit `--cookie-path <PATH>` (or `D2R_COOKIE_PATH`) and
///   fails closed when omitted.
pub(crate) fn resolve_test_profile_cookie_path(
    explicit_cookie_path: Option<&Path>,
    platform: CookiePathPlatform,
    local_app_data: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(path) = explicit_cookie_path {
        if path.as_os_str().is_empty() || path.to_str().is_some_and(|s| s.trim().is_empty()) {
            return Err(format!(
                "Isolated test profile (--realm-proof-test-profile) rejected an empty \
                 --cookie-path / {COOKIE_PATH_ENV} value. Pass a non-empty file path. Note: this \
                 isolated test profile checks filesystem metadata presence only and does NOT \
                 validate ownership, entitlements, or Battle.net credentials."
            ));
        }
        return Ok(path.to_path_buf());
    }

    match platform {
        CookiePathPlatform::Windows => default_windows_test_profile_cookie_path(local_app_data),
        CookiePathPlatform::NonWindows => Err(format!(
            "Isolated test profile (--realm-proof-test-profile) on Linux/non-Windows requires an \
             explicit --cookie-path <PATH> (or {COOKIE_PATH_ENV}); refusing startup (fail-closed) \
             without a configured path. Note: this isolated test profile checks filesystem metadata \
             presence only and does NOT validate ownership, entitlements, or Battle.net credentials."
        )),
    }
}

/// Checks regular-file presence at `path` using filesystem metadata ONLY (`fs::metadata` / `is_file()`).
///
/// Security and integrity boundary:
/// - NEVER opens, reads, parses, decrypts, validates, transmits, or repurposes file bytes.
/// - Verifies path plumbing and fail-closed missing-file startup ONLY inside the explicit isolated
///   opt-in test profile (`--realm-proof-test-profile`).
/// - Does NOT validate ownership, licenses, entitlements, or Battle.net credentials.
/// - Remaining limitations: no real Battle.net credentials are read or verified; production
///   ownership enforcement (`ACCOUNT_TS` / Wine `user.reg` / Steam manifest) stays intact outside
///   the isolated test profile until a supported independent signed entitlement and reviewed
///   deployment are available.
pub(crate) fn check_test_profile_cookie_presence(path: &Path) -> Result<StartupCheckOutcome, String> {
    if path.as_os_str().is_empty() || path.to_str().is_some_and(|s| s.trim().is_empty()) {
        return Err(
            "Isolated test profile (--realm-proof-test-profile) metadata-only presence check failed: \
             path is empty. Startup refused (fail-closed). Note: this isolated test profile checks \
             filesystem metadata presence only and does NOT validate ownership, entitlements, or \
             Battle.net credentials."
                .to_owned(),
        );
    }

    let meta = fs::metadata(path).map_err(|err| {
        format!(
            "Isolated test profile (--realm-proof-test-profile) metadata-only presence check failed \
             for `{}`: {err}. Startup refused (fail-closed). Note: this isolated test profile verifies \
             path plumbing and missing-file refusal via filesystem metadata only; no file bytes were \
             read, and this does NOT validate ownership, entitlements, or Battle.net credentials.",
            path.display()
        )
    })?;

    if meta.is_dir() {
        return Err(format!(
            "Isolated test profile (--realm-proof-test-profile) metadata-only presence check failed \
             for `{}`: path is a directory, expected a regular file. Startup refused (fail-closed). \
             Note: this isolated test profile verifies path plumbing only via filesystem metadata \
             and does NOT validate ownership, entitlements, or Battle.net credentials.",
            path.display()
        ));
    }

    if !meta.is_file() {
        return Err(format!(
            "Isolated test profile (--realm-proof-test-profile) metadata-only presence check failed \
             for `{}`: path is not a regular file. Startup refused (fail-closed). Note: this isolated \
             test profile verifies path plumbing only via filesystem metadata and does NOT validate \
             ownership, entitlements, or Battle.net credentials.",
            path.display()
        ));
    }

    let diagnostic = format!(
        "Isolated test profile (--realm-proof-test-profile): metadata-only file presence verified at \
         `{}` (ACCOUNT_TS retired in isolated test profile only). Path plumbing check only — NO file \
         bytes were read, and this does NOT validate ownership, licenses, entitlements, or Battle.net \
         credentials. Remaining limitations: no real Battle.net credentials are read or verified; \
         production ownership enforcement remains intact by default until a supported independent \
         signed entitlement and reviewed deployment are available.",
        path.display()
    );

    Ok(StartupCheckOutcome::TestProfilePresenceOnly {
        path: path.to_path_buf(),
        account_ts_retired: true,
        diagnostic,
    })
}

/// Evaluates either default production ownership enforcement (`ACCOUNT_TS` / Wine / Steam) or the
/// isolated opt-in metadata-only presence test profile using injectable inputs for deterministic
/// unit testing without touching host files or registry state.
pub(crate) fn evaluate_startup_check<F>(
    mode: &StartupMode,
    platform: CookiePathPlatform,
    local_app_data: Option<&Path>,
    now: u64,
    read_native_account_ts: F,
    discovered: &DiscoveredPaths,
) -> Result<StartupCheckOutcome, String>
where
    F: FnOnce() -> Option<String>,
{
    match mode {
        StartupMode::IsolatedTestProfile {
            explicit_cookie_path,
            retire_account_ts: true,
        } => {
            // `ACCOUNT_TS` is intentionally retired inside the isolated opt-in test profile only;
            // neither `read_native_account_ts` nor Wine/Steam records are consulted here.
            let target = resolve_test_profile_cookie_path(
                explicit_cookie_path.as_deref(),
                platform,
                local_app_data,
            )?;
            check_test_profile_cookie_presence(&target)
        }
        StartupMode::IsolatedTestProfile {
            retire_account_ts: false,
            ..
        } => Err(
            "Refusing startup: invalid isolated test-profile configuration (retire_account_ts must \
             be enabled inside --realm-proof-test-profile)."
                .to_owned(),
        ),
        StartupMode::Production {
            explicit_ownership_path,
            retire_account_ts: false,
        } => {
            if let Some(path) = explicit_ownership_path.as_deref() {
                check_explicit_path(path, now)?;
            } else {
                let native_verdict = match platform {
                    CookiePathPlatform::Windows => Some(judge(read_native_account_ts().as_deref(), now)),
                    CookiePathPlatform::NonWindows => None,
                };
                check_auto_discovered(native_verdict, discovered, now)?;
            }
            Ok(StartupCheckOutcome::ProductionOwnershipEnforced)
        }
        StartupMode::Production {
            retire_account_ts: true,
            ..
        } => Err(
            "Refusing startup: ACCOUNT_TS cannot be retired outside the isolated opt-in test \
             profile (--realm-proof-test-profile). Production ownership enforcement remains intact \
             until a supported independent signed entitlement and reviewed deployment are available."
                .to_owned(),
        ),
    }
}

/// Runs the startup check for a player entry according to `config`.
///
/// - Default (production): runs `ACCOUNT_TS` (Windows registry / Wine `user.reg`) and Steam
///   `appmanifest_2536520.acf` enforcement unchanged.
/// - Isolated opt-in test profile (`--realm-proof-test-profile` / `D2R_REALM_PROOF_TEST_PROFILE=1`):
///   retires `ACCOUNT_TS` inside that test profile only and runs metadata-only cookie path
///   plumbing (`fs::metadata().is_file()`). Never reads file bytes and does NOT validate ownership
///   or Battle.net credentials.
pub(crate) fn require_with_config(config: &StartupConfig) -> Result<StartupCheckOutcome, String> {
    let mode = config.resolve_mode()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let platform = CookiePathPlatform::current();
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let suppress_dialog = mode.retires_account_ts();

    let result = match &mode {
        StartupMode::IsolatedTestProfile { .. } => evaluate_startup_check(
            &mode,
            platform,
            local_app_data.as_deref(),
            now,
            || None,
            &DiscoveredPaths::default(),
        ),
        StartupMode::Production {
            explicit_ownership_path,
            ..
        } => {
            let discovered = if explicit_ownership_path.is_some() {
                DiscoveredPaths::default()
            } else {
                discover_paths(&platform_discovery_env())
            };
            evaluate_startup_check(
                &mode,
                platform,
                local_app_data.as_deref(),
                now,
                || {
                    #[cfg(windows)]
                    {
                        win::account_ts()
                    }
                    #[cfg(not(windows))]
                    {
                        None
                    }
                },
                &discovered,
            )
        }
    };

    match &result {
        Ok(StartupCheckOutcome::TestProfilePresenceOnly {
            path,
            account_ts_retired,
            diagnostic,
        }) => {
            eprintln!(
                "d2r-client: {diagnostic} [path={}, account_ts_retired={account_ts_retired}]",
                path.display()
            );
        }
        Ok(StartupCheckOutcome::ProductionOwnershipEnforced) => {}
        Err(text) => {
            #[cfg(windows)]
            if !suppress_dialog {
                win::message_box("Diablo II: Resurrected licence", text);
            }
            let _ = (suppress_dialog, text);
        }
    }
    result
}

/// Show a Diablo II: Resurrected licence/ownership refusal to the player in a message box.
///
/// Shared with [`crate::cookie_check`] so both the (default) cookie signature gate and this legacy
/// `ACCOUNT_TS`/Steam profile surface refusals through one Win32 `MessageBox` site.
#[cfg(windows)]
pub(crate) fn show_licence_dialog(text: &str) {
    win::message_box("Diablo II: Resurrected licence", text);
}

#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn reg_string(root: HKEY, subkey: &str, value: &str, max_chars: usize) -> Option<String> {
        let (key, value) = (wide(subkey), wide(value));
        let mut buf = vec![0u16; max_chars];
        let mut bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
        // SAFETY: both names are NUL-terminated; `buf` holds `bytes` bytes and outlives the call. RRF_RT_REG_SZ
        // refuses other value types, and RegGetValueW terminates the string it writes.
        let status = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let len = (bytes as usize / 2).min(buf.len());
        let text = &buf[..len];
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        Some(std::ffi::OsString::from_wide(&text[..end]).to_string_lossy().into_owned())
    }

    /// The [`super::VALUE`] string, `None` when the key or the value is absent or not a string.
    pub(super) fn account_ts() -> Option<String> {
        reg_string(HKEY_CURRENT_USER, super::KEY, super::VALUE, 64)
    }

    /// Non-credential Steam installation root paths from the Windows registry.
    pub(super) fn steam_install_paths() -> Vec<PathBuf> {
        let mut roots = Vec::new();
        for (hive, subkey, value) in [
            (HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"),
        ] {
            if let Some(path) = reg_string(hive, subkey, value, 1024) {
                let trimmed = path.trim();
                if !trimmed.is_empty() {
                    super::push_unique_path(&mut roots, PathBuf::from(trimmed));
                }
            }
        }
        roots
    }

    pub(super) fn message_box(caption: &str, text: &str) {
        let (text, caption) = (wide(text), wide(caption));
        // SAFETY: both strings are NUL-terminated and outlive the call; no owner window.
        unsafe { MessageBoxW(0, text.as_ptr(), caption.as_ptr(), MB_OK | MB_ICONWARNING) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const DAY: u64 = 86_400;
    const NOW: u64 = 1_797_024_322;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "d2r-ownership-test-{}-{}-{seq}",
                std::process::id(),
                label
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn write_file(&self, rel: &str, content: &[u8]) -> PathBuf {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&full, content).unwrap();
            full
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn valid_steam_manifest() -> String {
        r#""AppState"
{
	"appid"		"2536520"
	"Universe"		"1"
	"LauncherPath"		"C:\\Program Files (x86)\\Steam\\steam.exe"
	"name"		"Diablo II: Resurrected"
	"StateFlags"		"4"
	"installdir"		"Diablo II Resurrected"
	"LastUpdated"		"1796000000"
	"SizeOnDisk"		"42949672960"
	"buildid"		"16543210"
	"LastOwner"		"76561198012345678"
	"InstalledDepots"
	{
		"2536521"
		{
			"manifest"		"1234567890123456789"
			"size"		"42949672960"
		}
		"2536522"
		{
			"manifest"		"9876543210987654321"
			"size"		"104857600"
		}
	}
}
"#
        .to_owned()
    }

    fn valid_wine_reg(ts: &str) -> String {
        format!(
            "WINE REGISTRY Version 2\n\
             ;; All keys relative to \\\\User\\\\S-1-5-21-0-0-0-1000\n\n\
             #arch=win64\n\n\
             [Software\\\\Blizzard Entertainment\\\\Battle.net\\\\Launch Options\\\\OSI] 1797024322\n\
             #time=1db501234567890\n\
             \"ACCOUNT\"=\"never-read\"\n\
             \"ACCOUNT_STATE\"=hex:01,02,\\\n\
               03,04\n\
             \"ACCOUNT_TS\"=\"{ts}\"\n\
             \"WEB_TOKEN\"=\"never-read\"\n"
        )
    }

    #[test]
    fn recent_sign_in_passes() {
        assert_eq!(judge(Some("1797024322"), NOW), Verdict::Recent(Duration::ZERO));
        assert!(judge(Some(&(NOW - 29 * DAY).to_string()), NOW).passes());
        assert!(judge(Some(&(NOW - 30 * DAY).to_string()), NOW).passes(), "the 30th day still counts");
        assert!(judge(Some(" 1797024000 "), NOW).passes(), "surrounding blanks");
    }

    #[test]
    fn refusals() {
        assert_eq!(judge(None, NOW), Verdict::Missing);
        assert_eq!(judge(Some(""), NOW), Verdict::Malformed);
        assert_eq!(judge(Some("-5"), NOW), Verdict::Malformed);
        assert_eq!(judge(Some("2026-10-29"), NOW), Verdict::Malformed);
        let stale = NOW - 30 * DAY - 1;
        assert_eq!(judge(Some(&stale.to_string()), NOW), Verdict::Stale(Duration::from_secs(30 * DAY + 1)));
        assert!(judge(Some(&(NOW + DAY).to_string()), NOW).passes(), "a day of clock drift");
        assert_eq!(judge(Some(&(NOW + DAY + 1).to_string()), NOW), Verdict::Future);
    }

    #[test]
    fn refusal_texts_name_the_remedy() {
        assert!(refusal(&Verdict::Recent(Duration::ZERO)).is_empty());
        for verdict in [Verdict::Missing, Verdict::Malformed, Verdict::Stale(Duration::from_secs(42 * DAY)), Verdict::Future]
        {
            let text = refusal(&verdict);
            assert!(text.contains("through the Battle.net app"), "{verdict:?}: {text}");
            assert!(text.contains("licensed copy"), "{verdict:?}: {text}");
        }
        assert!(refusal(&Verdict::Stale(Duration::from_secs(42 * DAY))).contains("42 days ago"));
    }

    #[test]
    fn wine_user_reg_parses_recent_stale_future_malformed_and_missing() {
        let recent = valid_wine_reg(&NOW.to_string());
        assert_eq!(parse_wine_user_reg(&recent).as_deref(), Some("1797024322"));
        assert!(judge(parse_wine_user_reg(&recent).as_deref(), NOW).passes());

        let stale_ts = (NOW - 31 * DAY).to_string();
        let stale = valid_wine_reg(&stale_ts);
        assert_eq!(
            judge(parse_wine_user_reg(&stale).as_deref(), NOW),
            Verdict::Stale(Duration::from_secs(31 * DAY))
        );

        let future_ts = (NOW + 2 * DAY).to_string();
        let future = valid_wine_reg(&future_ts);
        assert_eq!(judge(parse_wine_user_reg(&future).as_deref(), NOW), Verdict::Future);

        let malformed = valid_wine_reg("not-a-timestamp");
        assert_eq!(judge(parse_wine_user_reg(&malformed).as_deref(), NOW), Verdict::Malformed);

        let missing_key = "\
            WINE REGISTRY Version 2\n\
            [Software\\\\Blizzard Entertainment\\\\Battle.net\\\\Launch Options\\\\OSI] 1797024322\n\
            \"OTHER_KEY\"=\"123\"\n";
        assert_eq!(parse_wine_user_reg(missing_key), None);
        assert_eq!(judge(parse_wine_user_reg(missing_key).as_deref(), NOW), Verdict::Missing);

        // Non-string registry values (dword/hex) are ignored, matching RRF_RT_REG_SZ on Windows.
        let non_string = "\
            [Software\\\\Blizzard Entertainment\\\\Battle.net\\\\Launch Options\\\\OSI] 1797024322\n\
            \"ACCOUNT_TS\"=dword:6b1ca8f2\n";
        assert_eq!(parse_wine_user_reg(non_string), None);
    }

    #[test]
    fn wine_user_reg_handles_multiple_sections_case_bom_and_non_utf8_bytes() {
        let reg = format!(
            "\u{FEFF}WINE REGISTRY Version 2\r\n\
             [Software\\\\Blizzard Entertainment\\\\Battle.net\\\\Launch Options\\\\D3] 1700000000\r\n\
             \"ACCOUNT_TS\"=\"9999999999\"\r\n\
             [software\\\\blizzard entertainment\\\\battle.net\\\\launch options\\\\osi]\r\n\
             \"account_ts\" = \"{NOW}\"\r\n\
             [Software\\\\Other] 1797024325\r\n\
             \"ACCOUNT_TS\"=\"1\"\r\n"
        );
        assert_eq!(parse_wine_user_reg(&reg).as_deref(), Some("1797024322"));

        // Non-UTF-8 bytes in an unrelated section must not break file reading.
        let tmp = TempDir::new("wine-nonutf8");
        let mut raw = b"WINE REGISTRY Version 2\n[Software\\\\Legacy]\n\"Bad\"=\"\xFF\xFE\"\n".to_vec();
        raw.extend_from_slice(valid_wine_reg(&NOW.to_string()).as_bytes());
        let reg_path = tmp.write_file("pfx/user.reg", &raw);
        assert_eq!(read_wine_user_reg_file(&reg_path).unwrap().as_deref(), Some("1797024322"));

        // Prefix directory and Proton compatdata parent directory both resolve automatically.
        assert!(check_explicit_path(&tmp.path.join("pfx"), NOW).is_ok());
        assert!(check_explicit_path(&tmp.path, NOW).is_ok());
        assert!(check_explicit_path(&reg_path, NOW).is_ok());
    }

    #[test]
    fn steam_manifest_accepts_realistic_valid_d2r_install() {
        let info = validate_steam_manifest(&valid_steam_manifest()).unwrap();
        assert_eq!(info.install_dir, "Diablo II Resurrected");
        assert_eq!(info.build_id, 16_543_210);
        assert_eq!(info.size_on_disk, 42_949_672_960);
        assert_eq!(info.last_owner, 76_561_198_012_345_678);
        assert_eq!(info.valid_depots, 2);

        // StateFlags with additional bits set (e.g. 4 | 2 = 6, update queued while fully installed).
        let with_extra_flag = valid_steam_manifest().replace("\"StateFlags\"\t\t\"4\"", "\"StateFlags\"\t\t\"6\"");
        assert!(validate_steam_manifest(&with_extra_flag).is_ok());
    }

    #[test]
    fn steam_manifest_rejects_invalid_and_stub_manifests_with_specific_reasons() {
        // Empty file.
        let err = validate_steam_manifest("").unwrap_err();
        assert!(matches!(err, SteamManifestError::InvalidVdf(_)), "{err:?}");
        assert!(err.description().contains("empty"), "{}", err.description());

        // Truncated VDF.
        let err = validate_steam_manifest("\"AppState\" { \"appid\" \"2536520\"").unwrap_err();
        assert!(matches!(err, SteamManifestError::InvalidVdf(_)), "{err:?}");
        assert!(err.description().contains("unclosed"), "{}", err.description());

        // Missing AppState block.
        let err = validate_steam_manifest("\"OtherRoot\" { \"appid\" \"2536520\" }").unwrap_err();
        assert_eq!(err, SteamManifestError::MissingAppState);
        assert!(err.description().contains("AppState"));

        // Wrong appid.
        let wrong_app = valid_steam_manifest().replace("\"2536520\"", "\"570\"");
        let err = validate_steam_manifest(&wrong_app).unwrap_err();
        assert_eq!(err, SteamManifestError::WrongAppId(Some("570".to_owned())));
        assert!(err.description().contains("570") && err.description().contains("2536520"));

        // Blank installdir.
        let blank_dir = valid_steam_manifest().replace("\"Diablo II Resurrected\"", "\"   \"");
        let err = validate_steam_manifest(&blank_dir).unwrap_err();
        assert_eq!(err, SteamManifestError::MissingInstallDir);
        assert!(err.description().contains("installdir"));

        // Missing StateFlags bit 4.
        for bad_flags in ["0", "2", "1024", "not-a-num"] {
            let bad = valid_steam_manifest().replace("\"StateFlags\"\t\t\"4\"", &format!("\"StateFlags\" \"{bad_flags}\""));
            let err = validate_steam_manifest(&bad).unwrap_err();
            assert!(matches!(err, SteamManifestError::IncompleteStateFlags(_)), "{bad_flags}: {err:?}");
            assert!(err.description().contains("StateFlags"));
        }

        // Zero / tiny SizeOnDisk.
        for small in ["0", "999999999", "tiny"] {
            let bad = valid_steam_manifest().replace(
                "\"SizeOnDisk\"\t\t\"42949672960\"",
                &format!("\"SizeOnDisk\"\t\t\"{small}\""),
            );
            let err = validate_steam_manifest(&bad).unwrap_err();
            assert!(matches!(err, SteamManifestError::SizeTooSmall { .. }), "{small}: {err:?}");
            assert!(err.description().contains("SizeOnDisk"));
        }

        // Zero / invalid buildid.
        for bad_build in ["0", "-5", "abc"] {
            let bad = valid_steam_manifest().replace("\"16543210\"", &format!("\"{bad_build}\""));
            let err = validate_steam_manifest(&bad).unwrap_err();
            assert!(matches!(err, SteamManifestError::InvalidBuildId(_)), "{bad_build}: {err:?}");
            assert!(err.description().contains("buildid"));
        }

        // Invalid LastOwner (below 64-bit SteamID base).
        for bad_owner in ["0", "12345", "76561197960265727", "steam"] {
            let bad = valid_steam_manifest().replace("\"76561198012345678\"", &format!("\"{bad_owner}\""));
            let err = validate_steam_manifest(&bad).unwrap_err();
            assert!(matches!(err, SteamManifestError::InvalidLastOwner(_)), "{bad_owner}: {err:?}");
            assert!(err.description().contains("LastOwner"));
        }

        // Empty InstalledDepots.
        let empty_depots = r#""AppState" {
            "appid" "2536520"
            "installdir" "Diablo II Resurrected"
            "StateFlags" "4"
            "buildid" "16543210"
            "SizeOnDisk" "42949672960"
            "LastOwner" "76561198012345678"
            "InstalledDepots" { }
        }"#;
        let err = validate_steam_manifest(empty_depots).unwrap_err();
        assert!(matches!(err, SteamManifestError::InvalidInstalledDepots(_)), "{err:?}");
        assert!(err.description().contains("InstalledDepots"));

        // Zero manifest / zero size in InstalledDepots.
        let zero_depot = r#""AppState" {
            "appid" "2536520"
            "installdir" "Diablo II Resurrected"
            "StateFlags" "4"
            "buildid" "16543210"
            "SizeOnDisk" "42949672960"
            "LastOwner" "76561198012345678"
            "InstalledDepots" {
                "2536521" { "manifest" "0" "size" "42949672960" }
                "2536522" { "manifest" "12345" "size" "0" }
            }
        }"#;
        let err = validate_steam_manifest(zero_depot).unwrap_err();
        assert!(matches!(err, SteamManifestError::InvalidInstalledDepots(_)), "{err:?}");
    }

    #[test]
    fn libraryfolders_vdf_parses_modern_and_legacy_formats() {
        let modern = r#""libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"apps"
		{
			"2536520"		"42949672960"
		}
	}
	"1"
	{
		"path"		"/mnt/games/SteamLibrary"
	}
}"#;
        let paths = parse_steam_library_folders(modern);
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from("/mnt/games/SteamLibrary"),
            ]
        );

        let legacy = r#""LibraryFolders"
{
	"TimeNextStatsReport"		"1700000000"
	"ContentStatsID"		"-123456"
	"1"		"D:\\SteamLibrary"
	"2"		"/data/steam"
}"#;
        let legacy_paths = parse_steam_library_folders(legacy);
        assert_eq!(
            legacy_paths,
            vec![PathBuf::from(r"D:\SteamLibrary"), PathBuf::from("/data/steam")]
        );
    }

    #[test]
    fn auto_discovery_finds_wine_proton_crossover_whisky_and_secondary_steam_libraries() {
        let tmp = TempDir::new("discover");
        let home = tmp.path.join("home");
        let secondary_lib = tmp.path.join("secondary_steam");
        let secondary_escaped = secondary_lib.to_string_lossy().replace('\\', "\\\\");

        // Primary Steam root points to secondary library via libraryfolders.vdf.
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\" {{ \"path\" \"{secondary_escaped}\" }}\n}}\n"
        );
        tmp.write_file("home/.local/share/Steam/steamapps/libraryfolders.vdf", vdf.as_bytes());
        let acf = tmp.write_file(
            "secondary_steam/steamapps/appmanifest_2536520.acf",
            valid_steam_manifest().as_bytes(),
        );
        let proton_reg = tmp.write_file(
            "secondary_steam/steamapps/compatdata/2536520/pfx/user.reg",
            valid_wine_reg(&NOW.to_string()).as_bytes(),
        );
        let crossover_reg = tmp.write_file(
            "home/Library/Application Support/CrossOver/Bottles/D2R/user.reg",
            valid_wine_reg(&(NOW - 5 * DAY).to_string()).as_bytes(),
        );
        let whisky_reg = tmp.write_file(
            "home/Library/Containers/com.isaacmarovitz.Whisky/Bottles/BattleNet/user.reg",
            valid_wine_reg(&(NOW - 2 * DAY).to_string()).as_bytes(),
        );
        let games_reg = tmp.write_file(
            "home/Games/battle-net/user.reg",
            valid_wine_reg(&(NOW - DAY).to_string()).as_bytes(),
        );
        let custom_pfx_reg = tmp.write_file(
            "custom_wineprefix/user.reg",
            valid_wine_reg(&(NOW - 3 * DAY).to_string()).as_bytes(),
        );

        let discovered = discover_paths(&DiscoveryEnv {
            home: Some(home),
            wine_prefix: Some(tmp.path.join("custom_wineprefix")),
            extra_steam_roots: Vec::new(),
            include_unix_defaults: true,
            include_macos_defaults: true,
        });
        assert!(discovered.steam_manifests.contains(&acf), "{discovered:?}");
        assert!(discovered.user_reg_files.contains(&custom_pfx_reg), "{discovered:?}");
        assert!(discovered.user_reg_files.contains(&proton_reg), "{discovered:?}");
        assert!(discovered.user_reg_files.contains(&crossover_reg), "{discovered:?}");
        assert!(discovered.user_reg_files.contains(&whisky_reg), "{discovered:?}");
        assert!(discovered.user_reg_files.contains(&games_reg), "{discovered:?}");
        assert!(check_auto_discovered(None, &discovered, NOW).is_ok());

        // Explicit steamapps dir and Steam root dir both validate cleanly.
        assert!(check_explicit_path(&secondary_lib.join("steamapps"), NOW).is_ok());
        assert!(check_explicit_path(&secondary_lib, NOW).is_ok());
        assert!(check_explicit_path(&acf, NOW).is_ok());

        // Windows Steam fallback passes even when native Battle.net registry verdict is Missing.
        let win_discovered = discover_paths(&DiscoveryEnv {
            home: None,
            wine_prefix: None,
            extra_steam_roots: vec![tmp.path.join("home/.local/share/Steam")],
            include_unix_defaults: false,
            include_macos_defaults: false,
        });
        assert!(win_discovered.steam_manifests.contains(&acf));
        assert!(check_auto_discovered(Some(Verdict::Missing), &win_discovered, NOW).is_ok());
    }

    #[test]
    fn failed_auto_discovery_includes_candidate_dirs_reasons_and_cli_hint() {
        let tmp = TempDir::new("refusal-hints");
        let home = tmp.path.join("home");
        let stale_ts = (NOW - 45 * DAY).to_string();
        tmp.write_file("home/.wine/user.reg", valid_wine_reg(&stale_ts).as_bytes());
        let bad_acf = valid_steam_manifest().replace("\"42949672960\"", "\"123\"");
        tmp.write_file("home/.local/share/Steam/steamapps/appmanifest_2536520.acf", bad_acf.as_bytes());

        let discovered = discover_paths(&DiscoveryEnv {
            home: Some(home.clone()),
            wine_prefix: None,
            extra_steam_roots: Vec::new(),
            include_unix_defaults: true,
            include_macos_defaults: false,
        });
        let err = check_auto_discovered(None, &discovered, NOW).unwrap_err();
        assert!(err.contains("45 days ago"), "{err}");
        assert!(err.contains("SizeOnDisk"), "{err}");
        assert!(err.contains("--ownership-path <PATH>"), "{err}");
        assert!(err.contains("D2R_OWNERSHIP_PATH"), "{err}");
        assert!(err.contains(&home.join(".wine").display().to_string()), "{err}");

        // Explicit non-existent path returns a clear refusal.
        let missing_err = check_explicit_path(&tmp.path.join("does-not-exist"), NOW).unwrap_err();
        assert!(missing_err.contains("does not exist"), "{missing_err}");
        assert!(missing_err.contains("--ownership-path"), "{missing_err}");
    }

    #[test]
    fn cli_ownership_path_flag_extracts_before_and_after_commands_and_respects_env() {
        fn args(words: &[&str]) -> Vec<String> {
            words.iter().map(|s| (*s).to_owned()).collect()
        }

        let mut before = args(&["--ownership-path", "/path/to/user.reg", "realm", "--server", "127.0.0.1"]);
        let cfg = take_startup_flags(&mut before).unwrap();
        assert_eq!(cfg.path, Some(PathBuf::from("/path/to/user.reg")));
        assert_eq!(before, args(&["realm", "--server", "127.0.0.1"]));

        let mut after_eq = args(&["realm", "--ownership-path=/path/to/appmanifest_2536520.acf"]);
        let cfg = take_startup_flags(&mut after_eq).unwrap();
        assert_eq!(cfg.path, Some(PathBuf::from("/path/to/appmanifest_2536520.acf")));
        assert_eq!(after_eq, args(&["realm"]));

        let mut preview = args(&["--ui-preview", "--ownership-path", "/wine/pfx"]);
        let cfg = take_startup_flags(&mut preview).unwrap();
        assert_eq!(cfg.path, Some(PathBuf::from("/wine/pfx")));
        assert_eq!(preview, args(&["--ui-preview"]));

        let mut cinema = args(&["--ownership-path=/steam/steamapps", "cinema", "--credits"]);
        let cfg = take_startup_flags(&mut cinema).unwrap();
        assert_eq!(cfg.path, Some(PathBuf::from("/steam/steamapps")));
        assert_eq!(cinema, args(&["cinema", "--credits"]));

        // Missing or blank values are rejected cleanly.
        assert!(take_startup_flags(&mut args(&["--ownership-path"])).is_err());
        assert!(take_startup_flags(&mut args(&["--ownership-path", "   "])).is_err());
        assert!(take_startup_flags(&mut args(&["--ownership-path=   "])).is_err());

        // Env fallback works when CLI flag is absent; CLI flag wins when present.
        let empty_cfg = StartupConfig::default();
        assert_eq!(
            empty_cfg.effective_path_with(Some("  /env/user.reg  ")),
            Some(PathBuf::from("/env/user.reg"))
        );
        assert_eq!(empty_cfg.effective_path_with(Some("   ")), None);
        assert_eq!(
            cfg.effective_path_with(Some("/env/user.reg")),
            Some(PathBuf::from("/steam/steamapps"))
        );

        // Combined startup pipeline (mods + ownership_check before ruleset): rejects `--d2r --ownership-path foo play`.
        let mut combined = args(&["--d2r", "--ownership-path", "foo", "play"]);
        let _ = crate::mods::take_startup_flags(&mut combined).unwrap();
        let own = take_startup_flags(&mut combined).unwrap();
        assert_eq!(own.path, Some(PathBuf::from("foo")));
        assert_eq!(combined, args(&["--d2r", "play"]));
        assert!(crate::ruleset::apply_startup_args(&mut combined).is_err());
    }

    #[test]
    fn test_profile_cli_and_env_flags_parse_and_fail_closed_without_opt_in() {
        fn args(words: &[&str]) -> Vec<String> {
            words.iter().map(|s| (*s).to_owned()).collect()
        }

        // Explicit opt-in flag + --cookie-path before and after subcommands.
        let mut before = args(&[
            "--realm-proof-test-profile",
            "--cookie-path",
            "/synthetic/cookie.bin",
            "realm",
            "--server",
            "127.0.0.1",
        ]);
        let cfg = take_startup_flags(&mut before).unwrap();
        assert!(cfg.realm_proof_test_profile);
        assert_eq!(cfg.cookie_path, Some(PathBuf::from("/synthetic/cookie.bin")));
        assert_eq!(before, args(&["realm", "--server", "127.0.0.1"]));
        assert_eq!(
            cfg.resolve_mode_with(None, None, None).unwrap(),
            StartupMode::IsolatedTestProfile {
                explicit_cookie_path: Some(PathBuf::from("/synthetic/cookie.bin")),
                retire_account_ts: true,
            }
        );

        // Order-independent: --cookie-path=<PATH> before --realm-proof-test-profile.
        let mut eq_order = args(&[
            "cinema",
            "--cookie-path=/synthetic/other.bin",
            "--realm-proof-test-profile",
        ]);
        let cfg_eq = take_startup_flags(&mut eq_order).unwrap();
        assert!(cfg_eq.realm_proof_test_profile);
        assert_eq!(cfg_eq.cookie_path, Some(PathBuf::from("/synthetic/other.bin")));
        assert_eq!(eq_order, args(&["cinema"]));

        // Missing or blank --cookie-path values fail closed during flag parsing.
        assert!(take_startup_flags(&mut args(&["--realm-proof-test-profile", "--cookie-path"])).is_err());
        assert!(take_startup_flags(&mut args(&["--realm-proof-test-profile", "--cookie-path", "   "])).is_err());
        assert!(take_startup_flags(&mut args(&["--realm-proof-test-profile", "--cookie-path=   "])).is_err());

        // Env opt-in and env cookie path fallback.
        let empty = StartupConfig::default();
        assert!(!empty.is_test_profile_with(None));
        assert!(!empty.is_test_profile_with(Some("")));
        assert!(!empty.is_test_profile_with(Some("0")));
        assert!(!empty.is_test_profile_with(Some("false")));
        assert!(empty.is_test_profile_with(Some("1")));
        assert!(empty.is_test_profile_with(Some("true")));
        assert_eq!(
            empty.resolve_mode_with(None, Some("1"), Some("  /env/synthetic.bin  ")).unwrap(),
            StartupMode::IsolatedTestProfile {
                explicit_cookie_path: Some(PathBuf::from("/env/synthetic.bin")),
                retire_account_ts: true,
            }
        );
        // CLI --cookie-path takes precedence over D2R_COOKIE_PATH.
        assert_eq!(
            cfg.resolve_mode_with(None, None, Some("/env/ignored.bin")).unwrap(),
            StartupMode::IsolatedTestProfile {
                explicit_cookie_path: Some(PathBuf::from("/synthetic/cookie.bin")),
                retire_account_ts: true,
            }
        );

        // --cookie-path WITHOUT --realm-proof-test-profile MUST fail closed and never weaken production.
        let mut no_opt_in = args(&["--cookie-path", "/synthetic/cookie.bin", "realm"]);
        let no_opt_in_cfg = take_startup_flags(&mut no_opt_in).unwrap();
        let err = no_opt_in_cfg.resolve_mode_with(None, None, None).unwrap_err();
        assert!(err.contains("--realm-proof-test-profile"), "{err}");
        assert!(err.contains("production ownership enforcement"), "{err}");
        assert!(err.contains("does NOT validate ownership"), "{err}");

        // D2R_COOKIE_PATH WITHOUT test profile opt-in also fails closed.
        let env_err = empty
            .resolve_mode_with(None, Some("0"), Some("/synthetic/cookie.bin"))
            .unwrap_err();
        assert!(env_err.contains("--realm-proof-test-profile"), "{env_err}");

        // Default startup (no test profile, no cookie path) keeps production mode with ACCOUNT_TS active.
        let prod_mode = empty.resolve_mode_with(Some("/wine/user.reg"), None, None).unwrap();
        assert_eq!(
            prod_mode,
            StartupMode::Production {
                explicit_ownership_path: Some(PathBuf::from("/wine/user.reg")),
                retire_account_ts: false,
            }
        );
        assert!(!prod_mode.retires_account_ts());

        // Combined startup pipeline strips test-profile flags before ruleset validation.
        let mut combined = args(&[
            "--realm-proof-test-profile",
            "--cookie-path=/synthetic/cookie.bin",
            "--d2r",
            "play",
        ]);
        let _ = crate::mods::take_startup_flags(&mut combined).unwrap();
        let own = take_startup_flags(&mut combined).unwrap();
        assert!(own.realm_proof_test_profile);
        assert_eq!(own.cookie_path, Some(PathBuf::from("/synthetic/cookie.bin")));
        assert_eq!(combined, args(&["--d2r", "play"]));
        assert!(crate::ruleset::apply_startup_args(&mut combined).is_err());
    }

    #[test]
    fn test_profile_windows_default_path_resolves_and_checks_metadata_only() {
        let tmp = TempDir::new("win-cookie-default");
        let expected = tmp
            .path
            .join("Blizzard Entertainment")
            .join("ClientSdk")
            .join("cookie.bin");

        // Pure default path resolution from synthetic LOCALAPPDATA (never touches real user files).
        assert_eq!(
            default_windows_test_profile_cookie_path(Some(&tmp.path)).unwrap(),
            expected
        );
        assert!(default_windows_test_profile_cookie_path(None).is_err());
        assert!(default_windows_test_profile_cookie_path(Some(Path::new(""))).is_err());
        assert!(default_windows_test_profile_cookie_path(Some(Path::new("   "))).is_err());

        let mode = StartupMode::IsolatedTestProfile {
            explicit_cookie_path: None,
            retire_account_ts: true,
        };

        // Missing file at Windows default path fails closed.
        let missing_err = evaluate_startup_check(
            &mode,
            CookiePathPlatform::Windows,
            Some(&tmp.path),
            NOW,
            || panic!("ACCOUNT_TS must not be consulted in isolated test profile"),
            &DiscoveredPaths::default(),
        )
        .unwrap_err();
        assert!(missing_err.contains("fail-closed"), "{missing_err}");
        assert!(missing_err.contains("does NOT validate ownership"), "{missing_err}");

        // Directory at Windows default path fails closed.
        fs::create_dir_all(&expected).unwrap();
        let dir_err = evaluate_startup_check(
            &mode,
            CookiePathPlatform::Windows,
            Some(&tmp.path),
            NOW,
            || panic!("ACCOUNT_TS must not be consulted in isolated test profile"),
            &DiscoveredPaths::default(),
        )
        .unwrap_err();
        assert!(dir_err.contains("directory"), "{dir_err}");
        assert!(dir_err.contains("does NOT validate ownership"), "{dir_err}");
        fs::remove_dir(&expected).unwrap();

        // Synthetic 0-byte regular file passes metadata-only presence check with explicit non-validation verdict.
        tmp.write_file("Blizzard Entertainment/ClientSdk/cookie.bin", b"");
        let outcome = evaluate_startup_check(
            &mode,
            CookiePathPlatform::Windows,
            Some(&tmp.path),
            NOW,
            || panic!("ACCOUNT_TS must not be consulted in isolated test profile"),
            &DiscoveredPaths::default(),
        )
        .unwrap();
        match outcome {
            StartupCheckOutcome::TestProfilePresenceOnly {
                path,
                account_ts_retired,
                diagnostic,
            } => {
                assert_eq!(path, expected);
                assert!(account_ts_retired);
                assert!(diagnostic.contains("metadata-only"), "{diagnostic}");
                assert!(diagnostic.contains("NO file bytes were read"), "{diagnostic}");
                assert!(diagnostic.contains("does NOT validate ownership"), "{diagnostic}");
                assert!(diagnostic.contains("Remaining limitations"), "{diagnostic}");
            }
            other => panic!("expected TestProfilePresenceOnly, got {other:?}"),
        }
    }

    #[test]
    fn test_profile_linux_requires_explicit_cookie_path_and_fails_closed_on_invalid_paths() {
        let tmp = TempDir::new("linux-cookie-plumbing");

        // Omitting --cookie-path / D2R_COOKIE_PATH on Linux/non-Windows fails closed.
        let omitted_mode = StartupMode::IsolatedTestProfile {
            explicit_cookie_path: None,
            retire_account_ts: true,
        };
        let omitted_err = evaluate_startup_check(
            &omitted_mode,
            CookiePathPlatform::NonWindows,
            Some(&tmp.path),
            NOW,
            || panic!("ACCOUNT_TS must not be consulted in isolated test profile"),
            &DiscoveredPaths::default(),
        )
        .unwrap_err();
        assert!(omitted_err.contains("--cookie-path"), "{omitted_err}");
        assert!(omitted_err.contains(COOKIE_PATH_ENV), "{omitted_err}");
        assert!(omitted_err.contains("fail-closed"), "{omitted_err}");
        assert!(omitted_err.contains("does NOT validate ownership"), "{omitted_err}");

        // Empty path fails closed.
        let empty_mode = StartupMode::IsolatedTestProfile {
            explicit_cookie_path: Some(PathBuf::from("   ")),
            retire_account_ts: true,
        };
        let empty_err = evaluate_startup_check(
            &empty_mode,
            CookiePathPlatform::NonWindows,
            None,
            NOW,
            || None,
            &DiscoveredPaths::default(),
        )
        .unwrap_err();
        assert!(empty_err.contains("empty"), "{empty_err}");

        // Missing synthetic file fails closed.
        let missing_mode = StartupMode::IsolatedTestProfile {
            explicit_cookie_path: Some(tmp.path.join("missing-cookie.bin")),
            retire_account_ts: true,
        };
        let missing_err = evaluate_startup_check(
            &missing_mode,
            CookiePathPlatform::NonWindows,
            None,
            NOW,
            || None,
            &DiscoveredPaths::default(),
        )
        .unwrap_err();
        assert!(missing_err.contains("fail-closed"), "{missing_err}");

        // Directory path fails closed.
        let dir_path = tmp.path.join("not-a-file");
        fs::create_dir_all(&dir_path).unwrap();
        let dir_mode = StartupMode::IsolatedTestProfile {
            explicit_cookie_path: Some(dir_path),
            retire_account_ts: true,
        };
        let dir_err = evaluate_startup_check(
            &dir_mode,
            CookiePathPlatform::NonWindows,
            None,
            NOW,
            || None,
            &DiscoveredPaths::default(),
        )
        .unwrap_err();
        assert!(dir_err.contains("directory"), "{dir_err}");

        // Existing synthetic regular file passes metadata-only presence check.
        let synthetic_cookie = tmp.write_file("synthetic/cookie.bin", b"");
        let ok_mode = StartupMode::IsolatedTestProfile {
            explicit_cookie_path: Some(synthetic_cookie.clone()),
            retire_account_ts: true,
        };
        let outcome = evaluate_startup_check(
            &ok_mode,
            CookiePathPlatform::NonWindows,
            None,
            NOW,
            || panic!("ACCOUNT_TS must not be consulted in isolated test profile"),
            &DiscoveredPaths::default(),
        )
        .unwrap();
        assert!(matches!(
            outcome,
            StartupCheckOutcome::TestProfilePresenceOnly {
                ref path,
                account_ts_retired: true,
                ..
            } if path == &synthetic_cookie
        ));
    }

    #[test]
    fn test_profile_retires_account_ts_while_production_keeps_account_ts_and_wine_steam_active() {
        use std::sync::atomic::AtomicBool;

        let tmp = TempDir::new("retire-account-ts-boundary");
        let synthetic_cookie = tmp.write_file("cookie.bin", b"");
        let wine_reg = tmp.write_file("wine/user.reg", valid_wine_reg(&NOW.to_string()).as_bytes());
        let discovered_with_wine = DiscoveredPaths {
            user_reg_files: vec![wine_reg],
            steam_manifests: Vec::new(),
            candidate_dirs: Vec::new(),
        };

        // 1. Inside --realm-proof-test-profile, ACCOUNT_TS callback is NEVER invoked.
        let called_in_test_profile = AtomicBool::new(false);
        let test_mode = StartupMode::IsolatedTestProfile {
            explicit_cookie_path: Some(synthetic_cookie),
            retire_account_ts: true,
        };
        assert!(test_mode.retires_account_ts());
        let outcome = evaluate_startup_check(
            &test_mode,
            CookiePathPlatform::Windows,
            None,
            NOW,
            || {
                called_in_test_profile.store(true, Ordering::SeqCst);
                None
            },
            &DiscoveredPaths::default(),
        )
        .unwrap();
        assert!(!called_in_test_profile.load(Ordering::SeqCst));
        assert!(matches!(
            outcome,
            StartupCheckOutcome::TestProfilePresenceOnly {
                account_ts_retired: true,
                ..
            }
        ));

        // Missing cookie file still fails closed in isolated test profile even if valid Wine user.reg exists.
        let missing_test_mode = StartupMode::IsolatedTestProfile {
            explicit_cookie_path: Some(tmp.path.join("absent.bin")),
            retire_account_ts: true,
        };
        assert!(
            evaluate_startup_check(
                &missing_test_mode,
                CookiePathPlatform::Windows,
                None,
                NOW,
                || Some(NOW.to_string()),
                &discovered_with_wine,
            )
            .is_err()
        );

        // 2. Default production mode keeps ACCOUNT_TS active on Windows.
        let prod_mode = StartupConfig::default().resolve_mode_with(None, None, None).unwrap();
        assert!(!prod_mode.retires_account_ts());
        let called_in_prod = AtomicBool::new(false);
        let prod_ok = evaluate_startup_check(
            &prod_mode,
            CookiePathPlatform::Windows,
            None,
            NOW,
            || {
                called_in_prod.store(true, Ordering::SeqCst);
                Some(NOW.to_string())
            },
            &DiscoveredPaths::default(),
        )
        .unwrap();
        assert!(called_in_prod.load(Ordering::SeqCst));
        assert_eq!(prod_ok, StartupCheckOutcome::ProductionOwnershipEnforced);

        // Production mode on Windows refuses when ACCOUNT_TS is missing and no Steam manifest exists.
        assert!(
            evaluate_startup_check(
                &prod_mode,
                CookiePathPlatform::Windows,
                None,
                NOW,
                || None,
                &DiscoveredPaths::default(),
            )
            .is_err()
        );

        // Production mode on Linux/non-Windows still accepts valid Wine user.reg.
        assert_eq!(
            evaluate_startup_check(
                &prod_mode,
                CookiePathPlatform::NonWindows,
                None,
                NOW,
                || None,
                &discovered_with_wine,
            )
            .unwrap(),
            StartupCheckOutcome::ProductionOwnershipEnforced
        );

        // Defense in depth: retiring ACCOUNT_TS under Production mode is refused fail-closed.
        let invalid_prod = StartupMode::Production {
            explicit_ownership_path: None,
            retire_account_ts: true,
        };
        assert!(
            evaluate_startup_check(
                &invalid_prod,
                CookiePathPlatform::Windows,
                None,
                NOW,
                || Some(NOW.to_string()),
                &discovered_with_wine,
            )
            .is_err()
        );
    }

    #[test]
    fn metadata_only_presence_check_accepts_zero_byte_and_opaque_synthetic_files_without_reading() {
        let tmp = TempDir::new("metadata-only-presence");
        let zero_byte = tmp.write_file("zero.bin", b"");
        let opaque_bytes = tmp.write_file("opaque.bin", &[0x00, 0xFF, 0xFE, 0x7F, 0x01]);

        for synthetic in [&zero_byte, &opaque_bytes] {
            let outcome = check_test_profile_cookie_presence(synthetic).unwrap();
            match outcome {
                StartupCheckOutcome::TestProfilePresenceOnly {
                    path,
                    account_ts_retired,
                    diagnostic,
                } => {
                    assert_eq!(&path, synthetic);
                    assert!(account_ts_retired);
                    assert!(diagnostic.contains("metadata-only"), "{diagnostic}");
                    assert!(diagnostic.contains("does NOT validate ownership"), "{diagnostic}");
                }
                other => panic!("expected TestProfilePresenceOnly, got {other:?}"),
            }
        }

        assert!(check_test_profile_cookie_presence(Path::new("")).is_err());
        assert!(check_test_profile_cookie_presence(Path::new("   ")).is_err());
        assert!(check_test_profile_cookie_presence(&tmp.path.join("missing.bin")).is_err());
        assert!(check_test_profile_cookie_presence(&tmp.path).is_err());
    }
}
