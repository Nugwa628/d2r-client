//! Process rules are selected once from the command line. The data source,
//! installed build, save files and peers cannot opt the client into D2R.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use d2_gs::d2r::Profile;

/// Required private realm build and reference build for fixtures. Startup reads the installed marker.
pub const D2R_BUILD: u32 = 95032;
pub const D2R_SAVE_VERSION: u32 = d2_gs::d2r::SAVE_VERSION;

/// Called when GameFiles is open, before spawning any host or connection worker.
/// Classic gameplay (including --rust-gateway alone) skips detection.
pub fn bind_installed_profile() -> Result<(), String> {
    current().bind_profile(crate::native_profile::installed_profile)
}

/// The save version of the characters the active data profile reads and writes.
pub fn native_save_version() -> u32 {
    save_version_for(crate::native_profile::data_profile())
}

/// The save version of the characters of `profile`.
pub fn save_version_for(profile: d2_tables::DataProfile) -> u32 {
    if profile.is_extended() { d2_save::d2r::EXTENDED_VERSION } else { D2R_SAVE_VERSION }
}

/// Installed asset profile. Game-only extensions never change this profile.
/// Only valid in a native worker after successful startup.
pub fn d2r_profile() -> Profile {
    current()
        .profile()
        .expect("native worker started without an installed profile")
}

/// Requested at startup, independent of the current session's negotiated capabilities.
pub fn shared_stash() -> bool {
    current().shared_stash()
}

/// Exact offer for native probes and game connections after installation validation.
pub fn game_profile() -> Profile {
    current().game_profile()
}

enum Ruleset {
    Classic,
    RustGateway,
    D2r {
        gateway: bool,
        shared_stash: bool,
        realm_terror_zones: bool,
        profile: OnceLock<Result<Profile, String>>,
        caps: AtomicU32,
    },
}

static RULES: OnceLock<Ruleset> = OnceLock::new();

fn current() -> &'static Ruleset {
    RULES.get_or_init(|| Ruleset::Classic)
}

/// Classic rules also apply to library callers that never run client startup.
pub fn d2r() -> bool {
    matches!(current(), Ruleset::D2r { .. })
}

/// Both gateway modes opt into the saved-act roster extension.
pub fn rust_gateway() -> bool {
    matches!(current(), Ruleset::RustGateway) || native_realm()
}

/// Native realm tickets have server-owned saves, even with native save capability.
pub fn native_realm() -> bool {
    matches!(current(), Ruleset::D2r { gateway: true, .. })
}

/// Explicit gateway extension, independent of negotiated game capabilities.
pub fn realm_terror_zones() -> bool {
    current().realm_terror_zones()
}

/// Consume just the rules switches. The binary validates the remaining realm
/// options before doing any early setup or launching a child.
pub fn startup_args() -> Result<Vec<String>, &'static str> {
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    apply_startup_args(&mut args)?;
    Ok(args)
}

/// Consume the rules switches from an already-collected startup argument list.
pub fn apply_startup_args(args: &mut Vec<String>) -> Result<(), &'static str> {
    let rules = select(args)?;
    RULES
        .set(rules)
        .map_err(|_| "client rules already selected")?;
    set_negotiated_caps(0);
    Ok(())
}

fn first_command(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--no-mods"
            || arg.starts_with("--mods-dir=")
            || arg.starts_with("--ownership-path=")
        {
            i += 1;
        } else if arg == "--mods-dir" || arg == "--ownership-path" {
            i += 2;
        } else {
            return Some(arg);
        }
    }
    None
}

fn select(args: &mut Vec<String>) -> Result<Ruleset, &'static str> {
    let mut take = |flag: &str| {
        let Some(index) = args.iter().position(|a| a == flag) else {
            return Ok(false);
        };
        args.remove(index);
        if args.iter().any(|a| a == flag) {
            return Err("specify each rules switch only once");
        }
        Ok(true)
    };
    let gateway = take("--rust-gateway")?;
    let native = take("--d2r")?;
    let shared_stash = take("--shared-stash")?;
    if shared_stash && !native {
        return Err("--shared-stash requires --d2r");
    }
    let realm_terror_zones = take("--realm-terror-zones")?;
    if realm_terror_zones && !(native && gateway) {
        return Err("--realm-terror-zones requires --rust-gateway and --d2r");
    }
    if (native || gateway) && first_command(args) != Some("realm") {
        return Err("--rust-gateway and --d2r are available only with realm");
    }
    if !native {
        return Ok(if gateway {
            Ruleset::RustGateway
        } else {
            Ruleset::Classic
        });
    }
    Ok(Ruleset::D2r {
        gateway,
        shared_stash,
        realm_terror_zones,
        profile: OnceLock::new(),
        caps: AtomicU32::new(0),
    })
}

impl Ruleset {
    fn shared_stash(&self) -> bool {
        matches!(self, Self::D2r { shared_stash: true, .. })
    }

    fn game_profile(&self) -> Profile {
        let installed = self.profile().expect("native game started without an installed profile");
        if self.shared_stash() {
            Profile::new(D2R_BUILD, d2_gs::d2r::STASH_CAPABILITIES).with_data_profile(crate::native_profile::data_profile())
        } else {
            installed
        }
    }

    fn realm_terror_zones(&self) -> bool {
        matches!(
            self,
            Self::D2r {
                gateway: true,
                realm_terror_zones: true,
                ..
            }
        )
    }

    fn bind_profile(&self, detect: impl FnOnce() -> Result<Profile, String>) -> Result<(), String> {
        if let Self::D2r {
            gateway, profile, ..
        } = self
        {
            // Cache failures too. A second call cannot switch data stores or pick a default.
            profile.get_or_init(|| {
                let installed = detect()?;
                let expected = Profile::new(D2R_BUILD, d2_gs::d2r::ALL_CAPABILITIES).with_data_profile(crate::native_profile::data_profile());
                if self.shared_stash() && installed != expected {
                    return Err(format!("--shared-stash requires build {D2R_BUILD} with capabilities {:#x}. Installed profile: {installed:?}", expected.capabilities));
                }
                if *gateway && installed != expected {
                    return Err(format!("The 3.4 private realm requires build {D2R_BUILD} with capabilities {:#x}. Installed profile: {installed:?}", expected.capabilities));
                }
                Ok(installed)
            }).as_ref().map_err(Clone::clone)?;
        }
        Ok(())
    }

    fn profile(&self) -> Option<Profile> {
        match self {
            Self::D2r { profile, .. } => profile.get()?.as_ref().ok().copied(),
            Self::Classic | Self::RustGateway => None,
        }
    }

    fn set_caps(&self, value: u32, reset_zones: impl FnOnce()) {
        let effective = if self.profile().is_some() { value } else { 0 };
        if let Self::D2r { caps, .. } = self {
            caps.store(effective, Ordering::Release);
        }
        // Revoke permission before clearing the snapshot, including on repeated
        // resets when a session exits without a final zone event.
        if effective == 0 {
            reset_zones();
        }
    }

    fn caps(&self) -> u32 {
        match self {
            Self::Classic | Self::RustGateway => 0,
            Self::D2r { caps, .. } => caps.load(Ordering::Acquire),
        }
    }
}

/// The connection owner publishes the validated handshake and clears it on
/// failure or disconnect. A capability never changes the process rules.
pub fn set_negotiated_caps(caps: u32) {
    current().set_caps(caps, crate::server_caps::reset_terror_zones);
}

pub fn negotiated_caps() -> u32 {
    current().caps()
}

/// Reign of the Warlock content: edition-3 characters, the Warlock class and games
/// that only such characters can enter. A runtime check sets this after startup;
/// until it does, the installed RotW content stays available.
static ROTW_AVAILABLE: AtomicBool = AtomicBool::new(true);

// Compiled outside test builds too: the bin tests link d2r_client_core without cfg(test)
// (cfg(test) is per crate). Nothing but a test sets it, so it stays None in the client.
thread_local! {
    /// Each test thread can force the flag without changing what parallel tests read.
    static ROTW_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static CLASSIC_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Refusal shown whenever a RotW-only action is attempted while RotW is unavailable.
pub const ROTW_UNAVAILABLE: &str = "Reign of the Warlock is not available. Only Classic and Expansion characters can be created and played.";

pub fn rotw_available() -> bool {
    if let Some(forced) = ROTW_OVERRIDE.with(std::cell::Cell::get) {
        return forced;
    }
    ROTW_AVAILABLE.load(Ordering::Acquire)
}

/// Set by the runtime RotW check. Every create, convert, host and join path reads
/// the flag at the moment of the action, so a change applies to the next action.
pub fn set_rotw_available(available: bool) {
    ROTW_AVAILABLE.store(available, Ordering::Release);
}

/// Tests only: force the flag for the calling thread; `None` restores the process value.
#[doc(hidden)]
pub fn override_rotw_for_thread(available: Option<bool>) {
    ROTW_OVERRIDE.with(|cell| cell.set(available));
}

/// Native v105 editions 1 (Classic) and 2 (Expansion) are always available;
/// edition 3 (Reign of the Warlock) only while RotW is available.
pub fn edition_available(edition: u8) -> bool {
    edition != d2_save::d2r::game_version::WARLOCK || rotw_available()
}

/// Whether a new character of `edition` can be made for `profile`. The server has no Classic starter over extended
/// tables; existing Classic characters are not affected.
pub fn edition_creatable(profile: Profile, edition: u8) -> bool {
    edition_available(edition) && (edition != d2_save::d2r::game_version::CLASSIC || !profile.data_profile().is_extended())
}

pub fn classic_creatable() -> bool {
    if let Some(forced) = CLASSIC_OVERRIDE.with(std::cell::Cell::get) {
        return forced;
    }
    !crate::native_profile::data_profile().is_extended()
}

#[doc(hidden)]
pub fn override_classic_for_thread(available: Option<bool>) {
    CLASSIC_OVERRIDE.with(|cell| cell.set(available));
}

/// Refusal shown when the loaded data has no starter for the chosen edition.
pub const EDITION_NOT_CREATABLE: &str = "The loaded game data cannot create a character of this edition.";

/// `CHARLIST2` `CharacterSummary.flags` bit 13 (`0x2000`) marks Reign of the Warlock (edition 3)
/// on native 3.4 realms (`Profile::Native34`); legacy 1.14d realms never set it.
pub const NATIVE_FLAG_ROTW: u16 = 0x2000;

/// Decode the native 3.4 character edition (`1` Classic, `2` Expansion, `3` Reign of the Warlock)
/// from a `CHARLIST2` `CharacterSummary` (`flags` + `class`):
/// - `!expansion` (`flags & 0x20 == 0`) -> edition 1 (Classic);
/// - expansion without `0x2000` (and not Warlock class 7) -> edition 2 (Expansion);
/// - expansion with `0x2000`, or Warlock class 7 -> edition 3 (Reign of the Warlock).
pub const fn native_summary_edition(flags: u16, class: u8) -> u8 {
    use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
    const FLAG_EXPANSION: u16 = 0x20;
    if class == 7 {
        return WARLOCK;
    }
    if flags & FLAG_EXPANSION == 0 {
        return CLASSIC;
    }
    if flags & NATIVE_FLAG_ROTW != 0 {
        WARLOCK
    } else {
        EXPANSION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotw_flag_gates_only_edition_three_and_overrides_per_thread() {
        use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
        override_rotw_for_thread(Some(false));
        assert!(!rotw_available());
        assert!(edition_available(CLASSIC) && edition_available(EXPANSION));
        assert!(!edition_available(WARLOCK));
        // The override is thread-local: another thread still reads the process default.
        assert!(std::thread::spawn(rotw_available).join().unwrap());
        override_rotw_for_thread(Some(true));
        assert!(edition_available(WARLOCK));
        override_rotw_for_thread(None);
        assert!(rotw_available());
    }

    #[test]
    fn native_summary_edition_decodes_classic_expansion_and_rotw_flag() {
        use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
        // Classic: bit 0x20 clear (even if bit 0x2000 were ever stray-set on non-expansion).
        assert_eq!(native_summary_edition(0x0000, 1), CLASSIC);
        assert_eq!(native_summary_edition(0x0004 | (4 << 8), 4), CLASSIC);
        assert_eq!(native_summary_edition(NATIVE_FLAG_ROTW, 1), CLASSIC);
        // Expansion: bit 0x20 set, bit 0x2000 clear.
        assert_eq!(native_summary_edition(0x0020, 1), EXPANSION);
        assert_eq!(native_summary_edition(0x0020 | 0x0040 | (10 << 8), 6), EXPANSION);
        // Reign of the Warlock: expansion + bit 0x2000, or any Warlock (class 7).
        assert_eq!(native_summary_edition(0x0020 | NATIVE_FLAG_ROTW, 1), WARLOCK);
        assert_eq!(native_summary_edition(0x0020 | NATIVE_FLAG_ROTW | (15 << 8), 3), WARLOCK);
        assert_eq!(native_summary_edition(0x0020, 7), WARLOCK);
        assert_eq!(native_summary_edition(0x0020 | NATIVE_FLAG_ROTW, 7), WARLOCK);
    }

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_the_explicit_switch_selects_d2r() {
        for words in [
            &[][..],
            &["realm"],
            &["realm", "--server-data", "d2r"],
            &["realm", "--server", "realm.test"],
            &["play", "--test-drivers"],
            &["stage", "scene.json"],
        ] {
            let mut argv = args(words);
            assert!(matches!(select(&mut argv), Ok(Ruleset::Classic)));
            assert_eq!(argv, args(words));
        }
    }

    #[test]
    fn rust_gateway_is_explicit_and_preserves_realm_arguments() {
        assert!(!rust_gateway());
        let expected = args(&[
            "realm",
            "--server",
            "gateway.test",
            "--credentials-stdin",
            "--check",
            "test output",
            "--test-drivers",
        ]);
        assert!(matches!(
            select(&mut expected.clone()),
            Ok(Ruleset::Classic)
        ));
        for index in [0, 1, 3, expected.len()] {
            let mut argv = expected.clone();
            argv.insert(index, "--rust-gateway".into());
            let mode = select(&mut argv).unwrap();
            assert!(matches!(mode, Ruleset::RustGateway));
            assert_eq!(argv, expected);
            mode.set_caps(u32::MAX, || {});
            assert_eq!(mode.caps(), 0);
        }
    }

    #[test]
    fn native_realm_requires_both_flags_and_the_exact_installed_profile() {
        use d2_gs::d2r::{ALL_CAPABILITIES, PROTOCOL_VERSION};
        let profile = Profile::new(95032, ALL_CAPABILITIES);
        assert_eq!(
            (PROTOCOL_VERSION, profile.layout, profile.capabilities),
            (1, 2, ALL_CAPABILITIES)
        );
        let expected = args(&["realm", "--server", "127.0.0.1"]);
        for words in [
            ["--rust-gateway", "--d2r", "realm", "--server", "127.0.0.1"],
            ["--d2r", "realm", "--rust-gateway", "--server", "127.0.0.1"],
        ] {
            let mut argv = args(&words);
            let mode = select(&mut argv).unwrap();
            assert!(matches!(mode, Ruleset::D2r { gateway: true, .. }));
            assert_eq!(argv, expected);
            mode.bind_profile(|| Ok(profile)).unwrap();
            assert_eq!(mode.profile(), Some(profile));
            assert_eq!(mode.caps(), 0);
        }
        for wrong in [
            Profile::new(93847, ALL_CAPABILITIES),
            Profile::new(95032, 0x0f),
            Profile {
                layout: 1,
                ..profile
            },
            Profile {
                save_version: 96,
                ..profile
            },
        ] {
            let mode = select(&mut args(&["--d2r", "--rust-gateway", "realm"])).unwrap();
            assert!(mode.bind_profile(|| Ok(wrong)).is_err());
            assert!(mode.bind_profile(|| Ok(profile)).is_err());
            assert_eq!(mode.profile(), None);
        }
    }

    #[test]
    fn packaged_gateway_keeps_terror_and_shared_offers_independent() {
        let base = Profile::new(95032, d2_gs::d2r::ALL_CAPABILITIES);
        let shared = Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES);
        for zones in [false, true] {
            for stash in [false, true] {
                let mut argv = args(&["--rust-gateway", "--d2r"]);
                if zones {
                    argv.push("--realm-terror-zones".into());
                }
                if stash {
                    argv.push("--shared-stash".into());
                }
                let remaining = args(&["realm", "--server", "127.0.0.1"]);
                argv.extend(remaining.clone());
                let rules = select(&mut argv).unwrap();
                assert_eq!(argv, remaining);
                assert!(matches!(rules, Ruleset::D2r { gateway: true, .. }));
                assert_eq!(rules.realm_terror_zones(), zones);
                assert_eq!(rules.shared_stash(), stash);
                rules.bind_profile(|| Ok(base)).unwrap();
                let offer = if stash { shared } else { base };
                assert_eq!(rules.profile(), Some(base));
                assert_eq!(rules.game_profile(), offer);
                assert_eq!(rules.caps(), 0);
                rules.set_caps(offer.capabilities, || panic!("reset during admission"));
                assert_eq!(rules.caps(), offer.capabilities);
                let mut cleared = false;
                rules.set_caps(0, || {
                    assert_eq!(rules.caps(), 0);
                    cleared = true;
                });
                assert!(cleared);
                assert_eq!(rules.profile(), Some(base));
                assert_eq!(rules.game_profile(), offer);
            }
        }
    }

    #[test]
    fn gateway_game_offer_refuses_mismatched_hellos_and_replies_without_fallback() {
        // Use the packaged rules switches. Host selection is outside the profile codec.
        let installed = Profile::new(95032, d2_gs::d2r::ALL_CAPABILITIES);
        let shared = Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES);
        for (requested, other) in [(shared, installed), (installed, shared)] {
            let mut argv = args(&["--rust-gateway", "--d2r", "--realm-terror-zones"]);
            if requested == shared {
                argv.push("--shared-stash".into());
            }
            argv.push("realm".into());
            let rules = select(&mut argv).unwrap();
            assert!(rules.realm_terror_zones());
            rules.bind_profile(|| Ok(installed)).unwrap();
            let offer = rules.game_profile();
            assert_eq!(offer, requested);

            // A packaged shared client and a base-only client use the same
            // installed build. Neither may select the other's game hello.
            for peer in [other, Profile::new(93847, d2_gs::d2r::ALL_CAPABILITIES)] {
                assert!(offer.select(&peer.hello().unwrap()).is_err());
                assert_eq!(rules.game_profile(), requested);
                assert_eq!(rules.profile(), Some(installed));
                assert_eq!(rules.caps(), 0);
            }

            // Exercise the refusal after a valid hello separately. The reply
            // comes from a peer with a different capability set.
            let selection = offer.select(&requested.hello().unwrap()).unwrap();
            let (refusal, agreed) = other.answer(&selection).unwrap();
            assert!(!agreed);
            assert!(offer.accepted(&refusal).is_err());
            assert_eq!(rules.caps(), 0);
            assert_eq!(rules.game_profile(), requested);

            // A fresh matching exchange still succeeds with the original offer.
            let fresh = rules.game_profile();
            let selection = fresh.select(&requested.hello().unwrap()).unwrap();
            let (reply, agreed) = requested.answer(&selection).unwrap();
            assert!(agreed);
            fresh.accepted(&reply).unwrap();
            assert_eq!(rules.caps(), 0, "only the session owner publishes capabilities");
        }
    }

    #[test]
    fn stash_is_an_explicit_game_offer_only_for_build_95032() {
        let flag = "--shared-stash";
        for words in [
            &["realm", flag][..],
            &["realm", "--rust-gateway", flag],
            &["play", "--d2r", flag],
            &["realm", "--d2r", flag, flag],
        ] {
            assert!(select(&mut args(words)).is_err());
        }
        let installed = Profile::new(95032, d2_gs::d2r::ALL_CAPABILITIES);
        let offer = Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES);
        for base in [
            &["realm", "--d2r"][..],
            &["--rust-gateway", "--d2r", "realm", "--server", "localhost"],
        ] {
            let plain = select(&mut args(base)).unwrap();
            plain.bind_profile(|| Ok(installed)).unwrap();
            assert!(!plain.shared_stash());
            assert_eq!(plain.game_profile(), installed);
            let requested = || {
                let mut argv = args(base);
                argv.insert(0, flag.into());
                select(&mut argv).unwrap()
            };
            for wrong in [Profile::new(93847, d2_gs::d2r::ALL_CAPABILITIES), offer, Profile::new(95032, 0x0f)] {
                let rules = requested();
                assert!(rules.bind_profile(|| Ok(wrong)).is_err());
                assert_eq!(rules.profile(), None);
            }
            let rules = requested();
            rules.bind_profile(|| Ok(installed)).unwrap();
            assert!(rules.shared_stash());
            assert_eq!(rules.profile(), Some(installed));
            assert_eq!(rules.game_profile(), offer);
            assert_eq!(rules.caps(), 0);
        }
    }

    #[test]
    fn realm_terror_zones_require_explicit_native_gateway_opt_in() {
        assert!(!realm_terror_zones());
        let flag = "--realm-terror-zones";
        let expected = args(&["realm", "--server", "127.0.0.1"]);
        for flags in [
            &[][..],
            &["--d2r"],
            &["--rust-gateway"],
            &["--rust-gateway", "--d2r"],
        ] {
            let mut base = args(flags);
            base.extend(expected.clone());
            assert!(!select(&mut base.clone()).unwrap().realm_terror_zones());
            for at in 0..=base.len() {
                let mut argv = base.clone();
                argv.insert(at, flag.into());
                if flags.len() != 2 {
                    assert!(select(&mut argv).is_err());
                    continue;
                }
                let mut duplicate = argv.clone();
                duplicate.push(flag.into());
                assert!(select(&mut duplicate).is_err());
                assert!(select(&mut argv).unwrap().realm_terror_zones());
                assert_eq!(argv, expected);
            }
        }
        assert!(select(&mut args(&[flag, "--rust-gateway", "--d2r", "play"])).is_err());
    }

    #[test]
    fn rust_gateway_rejects_duplicate_and_non_realm_switches() {
        for words in [
            &["--rust-gateway"][..],
            &["--rust-gateway", "realm", "--rust-gateway"],
            &["--rust-gateway", "realm", "--d2r", "--d2r"],
            &["--d2r", "realm", "--rust-gateway", "--rust-gateway"],
            &["--d2r", "play", "--rust-gateway"],
            &["play", "--rust-gateway"],
            &["--rust-gateway", "attach"],
            &["stage", "scene.json", "--rust-gateway"],
        ] {
            assert!(select(&mut args(words)).is_err(), "{words:?}");
        }
    }

    #[test]
    fn switch_order_preserves_host_options_and_test_drivers() {
        let expected = args(&[
            "realm",
            "--server-exe",
            "my server.exe",
            "--server-data-dir",
            "game data",
            "--server-data",
            "d2r",
            "--test-drivers",
        ]);
        for index in [0, 1, expected.len() - 1, expected.len()] {
            let mut argv = expected.clone();
            argv.insert(index, "--d2r".into());
            assert!(matches!(
                select(&mut argv),
                Ok(Ruleset::D2r { gateway: false, .. })
            ));
            assert_eq!(argv, expected);
        }
    }

    #[test]
    fn duplicate_or_non_realm_switch_does_not_select_rules() {
        for words in [
            &["--d2r"][..],
            &["--d2r", "realm", "--d2r"],
            &["play", "--d2r"],
            &["--d2r", "attach"],
            &["stage", "scene.json", "--d2r"],
        ] {
            assert!(select(&mut args(words)).is_err());
        }
    }

    #[test]
    fn local_profile_does_not_negotiate_a_session() {
        assert_eq!(D2R_SAVE_VERSION, 105);
        for build in [93847, 95032] {
            let rules = select(&mut args(&["realm", "--d2r"])).unwrap();
            assert_eq!(rules.profile(), None);
            let installed = Profile::new(build, d2_gs::d2r::ALL_CAPABILITIES);
            installed.validate().unwrap();
            rules.bind_profile(|| Ok(installed)).unwrap();
            rules
                .bind_profile(|| panic!("read the marker twice"))
                .unwrap();
            assert_eq!(rules.profile(), Some(installed));
            assert_eq!(rules.game_profile(), installed);
            assert_eq!(rules.caps(), 0);
        }
    }

    #[test]
    fn missing_marker_never_selects_a_fallback_or_allows_caps() {
        let rules = select(&mut args(&["--d2r", "realm"])).unwrap();
        let err = rules
            .bind_profile(|| Err("missing marker".into()))
            .unwrap_err();
        assert_eq!(err, "missing marker");
        assert_eq!(rules.bind_profile(|| panic!("retry")), Err(err));
        assert_eq!(rules.profile(), None);
        rules.set_caps(d2_gs::d2r::ALL_CAPABILITIES, || {});
        assert_eq!(rules.caps(), 0);
    }

    #[test]
    fn classic_and_gateway_skip_detection_and_clear_zones() {
        for rules in [Ruleset::Classic, Ruleset::RustGateway] {
            rules
                .bind_profile(|| panic!("classic read a native marker"))
                .unwrap();
            assert_eq!(rules.profile(), None);
            let mut resets = 0;
            rules.set_caps(0, || resets += 1);
            rules.set_caps(u32::MAX, || resets += 1);
            assert_eq!(resets, 2);
            assert_eq!(rules.caps(), 0);
        }
    }

    #[test]
    fn capabilities_are_empty_before_and_after_a_d2r_connection() {
        let rules = select(&mut args(&["realm", "--d2r"])).unwrap();
        let profile = Profile::new(93847, d2_gs::d2r::ALL_CAPABILITIES);
        rules.bind_profile(|| Ok(profile)).unwrap();
        let mut resets = 0;
        rules.set_caps(0, || resets += 1);
        rules.set_caps(profile.capabilities, || panic!("cleared active zones"));
        assert_eq!(rules.caps(), profile.capabilities);
        rules.set_caps(0, || {
            assert_eq!(rules.caps(), 0);
            resets += 1;
        });
        rules.set_caps(0, || resets += 1);
        assert_eq!(resets, 3);
        assert_eq!(rules.profile(), Some(profile));
    }

    #[test]
    fn classic_has_no_negotiated_capabilities() {
        assert!(!d2r());
        assert_eq!(negotiated_caps(), 0);
        set_negotiated_caps(u32::MAX);
        assert_eq!(negotiated_caps(), 0);
    }

    #[test]
    fn mod_flags_work_before_or_after_realm_with_ruleset_switches() {
        use std::path::PathBuf;

        // Combined startup order (mods::take_startup_flags before ruleset::select), matching main.rs.
        for (words, expected_dir, expected_disabled) in [
            (&["--d2r", "--mods-dir", "foo", "realm"][..], Some(PathBuf::from("foo")), false),
            (&["--d2r", "--mods-dir=foo", "realm"][..], Some(PathBuf::from("foo")), false),
            (&["--mods-dir", "foo", "--d2r", "realm"][..], Some(PathBuf::from("foo")), false),
            (&["--d2r", "--no-mods", "realm"][..], None, true),
            (&["--no-mods", "--d2r", "realm"][..], None, true),
            (&["realm", "--d2r", "--mods-dir", "foo"][..], Some(PathBuf::from("foo")), false),
            (&["realm", "--d2r", "--no-mods"][..], None, true),
        ] {
            let mut argv = args(words);
            let cfg = crate::mods::take_startup_flags(&mut argv).unwrap();
            assert_eq!(cfg.dir, expected_dir, "{words:?}");
            assert_eq!(cfg.disabled, expected_disabled, "{words:?}");
            let rules = select(&mut argv).unwrap();
            assert!(matches!(rules, Ruleset::D2r { gateway: false, .. }), "{words:?}");
            assert_eq!(argv, args(&["realm"]), "{words:?}");
        }

        // ruleset::select alone also skips leading mod flags before realm and rejects non-realm.
        for words in [
            &["--d2r", "--mods-dir", "foo", "realm"][..],
            &["--d2r", "--mods-dir=foo", "realm"][..],
            &["--d2r", "--no-mods", "realm"][..],
            &["realm", "--d2r", "--mods-dir", "foo"][..],
        ] {
            let mut argv = args(words);
            let rules = select(&mut argv).unwrap();
            assert!(matches!(rules, Ruleset::D2r { gateway: false, .. }), "{words:?}");
        }
        for bad in [
            &["--d2r", "--mods-dir", "foo", "play"][..],
            &["--d2r", "--no-mods", "play"][..],
            &["--d2r", "--mods-dir", "realm"][..],
        ] {
            assert!(select(&mut args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ownership_path_works_before_or_after_realm_and_rejects_non_realm() {
        for words in [
            &["--d2r", "--ownership-path", "/path/to/user.reg", "realm"][..],
            &["--ownership-path", "/path/to/user.reg", "--d2r", "realm"][..],
            &["--d2r", "--ownership-path=/path/to/appmanifest_2536520.acf", "realm"][..],
            &["--ownership-path=/path/to/appmanifest_2536520.acf", "--d2r", "realm"][..],
            &["realm", "--d2r", "--ownership-path", "/path/to/user.reg"][..],
            &["realm", "--d2r", "--ownership-path=/path/to/appmanifest_2536520.acf"][..],
            &["--rust-gateway", "--d2r", "--ownership-path", "foo", "realm"][..],
        ] {
            let mut argv = args(words);
            let rules = select(&mut argv).unwrap();
            assert!(matches!(rules, Ruleset::D2r { .. }), "{words:?}");
        }
        for bad in [
            &["--d2r", "--ownership-path", "foo", "play"][..],
            &["--ownership-path", "foo", "--d2r", "play"][..],
            &["--d2r", "--ownership-path=foo", "play"][..],
            &["--rust-gateway", "--ownership-path", "foo", "play"][..],
            &["--d2r", "--ownership-path", "realm"][..],
        ] {
            assert!(select(&mut args(bad)).is_err(), "{bad:?}");
        }
    }
}

#[cfg(all(test, feature = "world"))]
pub(crate) fn ward_native_child() {
    // Only the exact child test gets a fresh process-wide OnceLock.
    let mut args = vec![
        "realm".to_owned(),
        "--d2r".to_owned(),
        "--rust-gateway".to_owned(),
    ];
    assert!(RULES.set(select(&mut args).unwrap()).is_ok());
    d2r_assets::gamefiles::require();
    bind_installed_profile().unwrap();
    let profile = game_profile();
    let selection = profile.select(&profile.hello().unwrap()).unwrap();
    let (reply, accepted) = profile.answer(&selection).unwrap();
    assert!(accepted);
    profile.accepted(&reply).unwrap();
    assert_eq!(negotiated_caps(), 0);
    set_negotiated_caps(profile.capabilities);
}
