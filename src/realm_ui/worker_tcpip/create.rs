//! The TCP/IP worker owns the writer, the displayed roster and the one
//! outstanding creation offer. No file or table work runs on the UI thread.
#[cfg(all(test, windows, feature = "world"))]
#[path = "creation_gate.rs"]
mod creation_gate;

#[cfg(all(test, windows, feature = "world"))]
#[path = "rename_qa.rs"]
mod rename_qa;

use super::super::{CreatedWarlock, WarlockRoster};
use super::{LocalCharacter, Reply, Saves, Sender, Tcpip, local_looks, offline_roster::create_scan::Roots, rows};
use crate::open_game::create_new;
use crate::warlock_writer::{BASE_INPUTS, INPUTS, Input, Request, Writer, check_edition_class, check_new_name, supports_profile};
use d2_gs::d2r::Profile;
use d2_save::d2r::game_version::CLASSIC;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const STALE: &str = "The offline character list changed. Refresh it before creating a character.";
const UNAVAILABLE: &str = "Warlock creation requires verified offline game data for build 93847 or 95032.";
const SERVED_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

// Mod tables differ from the retail ones this writer is built on: the warm server builds those starters.
fn served(profile: Profile) -> bool {
    profile.data_profile().is_extended()
}

#[derive(Default)]
pub(super) struct Creator {
    // A disabled offer can authorize a rescan, never a write.
    latest: Option<u64>,
    writer: Option<Writer>,
    // Keep the scanner that proved readiness. It owns the pinned roots,
    // optional leaf presence, working directory and exact bounded images.
    offer: Option<(u64, Roots)>,
}

impl Creator {
    pub(super) fn invalidate(&mut self) {
        self.latest = None;
        self.offer = None;
    }

    fn consume(&mut self, generation: u64) -> Option<Roots> {
        let (_, root) = self.offer.take_if(|(id, _)| *id == generation)?;
        self.latest = None;
        Some(root)
    }
}

fn next_generation() -> Option<u64> {
    // Shared across replacement workers. A delayed command can never spend
    // an offer from another roster or roll the counter back to an old value.
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .ok()
        .map(|id| id + 1)
}

fn installed_profile() -> Result<Profile, String> {
    if !crate::ruleset::d2r()
        || d2r_assets::gamefiles::active().is_none()
        || !cfg!(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))
    {
        return Err(UNAVAILABLE.into());
    }
    crate::ruleset::bind_installed_profile()?;
    let profile = crate::ruleset::d2r_profile();
    if !supports_profile(profile) {
        return Err(UNAVAILABLE.into());
    }
    Ok(profile)
}

fn installed_writer(profile: Profile) -> Result<Writer, String> {
    let files = d2r_assets::gamefiles::active().ok_or(UNAVAILABLE)?;
    let mut raw = Vec::with_capacity(INPUTS.len());
    for name in INPUTS {
        let path = if name == "dataversionbuild" {
            "data/global/dataversionbuild.txt".to_owned()
        } else {
            format!("data/global/excel/{name}.txt")
        };
        let key = files.content_key_bytes(&path).ok_or(UNAVAILABLE)?;
        raw.push((name, files.read(&path).map_err(|e| e.to_string())?, key));
    }
    let inputs: Vec<_> = raw
        .iter()
        .map(|(name, bytes, key)| Input {
            name: *name,
            bytes,
            key: *key,
        })
        .collect();
    let mut base_raw = Vec::with_capacity(BASE_INPUTS.len());
    for name in BASE_INPUTS {
        let path = format!("data/global/excel/base/{name}.txt");
        let key = files.content_key_bytes(&path).ok_or(UNAVAILABLE)?;
        base_raw.push((name, files.read(&path).map_err(|e| e.to_string())?, key));
    }
    let base_inputs: Vec<_> = base_raw
        .iter()
        .map(|(name, bytes, key)| Input {
            name: *name,
            bytes,
            key: *key,
        })
        .collect();
    Writer::from_installed_with_base(profile, &inputs, &base_inputs)
}

fn roots(saves: &Saves) -> Result<Roots, String> {
    let roots = match saves {
        Saves::Nearby => Roots::nearby()?,
        Saves::In(dirs) => Roots::explicit(dirs)?,
    };
    let dir = roots.directory();
    if !dir.is_absolute() || dir.file_name() != Some(std::ffi::OsStr::new("d2r-saves")) {
        return Err(STALE.into());
    }
    Ok(roots)
}

// Match the character select's lowercase order. Never choose one winner
// from a folded-name collision in the duplicate-preserving scanner.
fn ordered(mut saves: Vec<LocalCharacter>) -> Result<Vec<LocalCharacter>, String> {
    saves.sort_by_cached_key(|c| c.row.name.to_lowercase());
    if let Some(pair) = saves
        .windows(2)
        .find(|p| p[0].row.name.to_lowercase() == p[1].row.name.to_lowercase())
    {
        let folded = pair[0].row.name.to_lowercase();
        let paths: Vec<std::path::PathBuf> = saves
            .iter()
            .filter(|c| c.row.name.to_lowercase() == folded)
            .map(|c| c.path.clone())
            .collect();
        return Err(super::duplicate_name_error(&pair[0].row.name, &paths));
    }
    Ok(saves)
}

fn selected(profile: Profile, class: u8, edition: u8, name: &str, listed: &[LocalCharacter]) -> Result<(), String> {
    if !supports_profile(profile) || check_edition_class(edition, class).is_err() {
        return Err(UNAVAILABLE.into());
    }
    // Only edition 3 admits the Warlock, so the edition decides both.
    if !crate::ruleset::edition_available(edition) {
        return Err(crate::ruleset::ROTW_UNAVAILABLE.into());
    }
    if !crate::ruleset::edition_creatable(profile, edition) {
        return Err(crate::ruleset::EDITION_NOT_CREATABLE.into());
    }
    let names: Vec<_> = listed.iter().map(|c| c.row.name.as_str()).collect();
    check_new_name(name.as_bytes(), &names)?;
    Ok(())
}

fn reconcile(
    listed: &[LocalCharacter],
    refreshed: Vec<LocalCharacter>,
    name: &str,
    class: u8,
    edition: u8,
    slot: &Path,
) -> Result<Vec<LocalCharacter>, String> {
    let saves = ordered(refreshed)?;
    let Some(index) = saves.iter().position(|c| c.row.name == name) else {
        return Err(STALE.into());
    };
    let c = &saves[index];
    let expected_expansion = edition != CLASSIC;
    if c.path.as_os_str() != slot.as_os_str()
        || c.row.class != class
        || c.native_edition != Some(edition)
        || c.row.level != 1
        || c.progression != 0
        || c.row.expansion != expected_expansion
        || c.row.dead
        || c.row.hardcore
        || c.row.ladder
        || saves[..index].iter().chain(&saves[index + 1..]).ne(listed.iter())
    {
        return Err(STALE.into());
    }
    Ok(saves)
}

impl Tcpip {
    fn idle_for_creation(&self) -> bool {
        self.game.is_none() && !self.returns.active()
    }
}

impl Creator {
    fn snapshot(
        &mut self,
        saves: &Saves,
        displayed: Option<&[LocalCharacter]>,
    ) -> Result<(Profile, Roots, Vec<LocalCharacter>), String> {
        let profile = installed_profile()?;
        let root = roots(saves)?;
        let current = ordered(root.read()?)?;
        if displayed.is_some_and(|rows| rows != current.as_slice()) {
            return Err(STALE.into());
        }
        if served(profile) {
            return Ok((profile, root, current));
        }
        if let Some(writer) = &self.writer {
            if writer.profile() != profile {
                return Err(UNAVAILABLE.into());
            }
        } else {
            self.writer = Some(installed_writer(profile)?);
        }
        Ok((profile, root, current))
    }

    pub(super) fn ready(&mut self, worker: &Tcpip, tx: &Sender<Reply>) {
        self.invalidate();
        if !crate::ruleset::d2r() || !worker.idle_for_creation() {
            return;
        }
        let Some(generation) = next_generation() else { return };
        self.latest = Some(generation);
        let profile = match self.snapshot(&worker.saves, Some(&worker.listed)) {
            Ok((profile, root, _)) => {
                self.offer = Some((generation, root));
                Some(profile)
            }
            Err(reason) => {
                eprintln!("tcpip-ui: 3.4 offline character creation not ready: {reason}");
                None
            }
        };
        if tx.send(Reply::WarlockReady { generation, profile }).is_err() {
            self.invalidate();
        }
    }

    // Only the current idle Select can rotate this generation. A failed
    // rescan retains the last display and issues a new read-only generation.
    pub(super) fn refresh(&mut self, worker: &mut Tcpip, generation: u64, tx: &Sender<Reply>) {
        if self.latest != Some(generation) || !worker.idle_for_creation() || !crate::ruleset::d2r() {
            let _ = tx.send(Reply::WarlockRefreshed {
                generation,
                next: None,
                result: Err(STALE.into()),
            });
            return;
        }
        self.invalidate();
        let next = next_generation();
        self.latest = next;
        let result = next.ok_or_else(|| UNAVAILABLE.to_owned()).and_then(|id| {
            let (profile, root, current) = self.snapshot(&worker.saves, None)?;
            let roster = WarlockRoster {
                profile,
                looks: local_looks(&current),
                rows: rows(&current),
            };
            // As on successful creation, compare exact images around preview reads.
            if root.read()? != current {
                return Err(STALE.into());
            }
            worker.listed = current;
            self.offer = Some((id, root));
            Ok(roster)
        });
        if tx
            .send(Reply::WarlockRefreshed {
                generation,
                next,
                result,
            })
            .is_err()
        {
            self.invalidate();
        }
    }

    fn publish(
        &self,
        worker: &mut Tcpip,
        root: Roots,
        profile: Profile,
        name: String,
        class: u8,
        edition: u8,
    ) -> Result<CreatedWarlock, String> {
        if !worker.idle_for_creation() || installed_profile()? != profile {
            return Err(UNAVAILABLE.into());
        }
        selected(profile, class, edition, &name, &worker.listed)?;
        // A private read compares with the offer without advancing the
        // publisher's three callbacks. Never rediscover paths on submission.
        if ordered(root.read()?)? != worker.listed {
            return Err(STALE.into());
        }
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| u32::try_from(d.as_secs()).ok())
            .filter(|&n| n != 0)
            .ok_or("Invalid clock for a new character.")?;
        let request = Request {
            name: name.as_bytes(),
            created,
            item_seed: d2_bnet::session::random_u32(),
        };
        let root = root.prepare_for_publish()?;
        let slot = if served(profile) {
            let warm = &mut worker.warm;
            let ask = |name: &str| warm.create_character(name, class, edition, SERVED_WAIT);
            create_new::served_character(root.directory(), class, edition, request, || root.refresh(), ask)?
        } else {
            let writer = self.writer.as_ref().ok_or(UNAVAILABLE)?;
            create_new::native_character(root.directory(), writer, class, edition, request, || root.refresh())?
        };
        let confirm = || -> Result<CreatedWarlock, String> {
            let saves = reconcile(&worker.listed, root.read()?, &name, class, edition, &slot)?;
            let created = CreatedWarlock {
                name,
                looks: local_looks(&saves),
                rows: rows(&saves),
            };
            // Previews reopen fixed headers. Keep the roots pinned and check
            // the scanner's exact images once more before accepting the batch.
            if root.read()? != saves {
                return Err(STALE.into());
            }
            worker.listed = saves;
            Ok(created)
        };
        confirm().map_err(|why| format!("Save already published. Refresh the character list. {why}"))
    }

    pub(super) fn submit(
        &mut self,
        worker: &mut Tcpip,
        generation: u64,
        profile: Profile,
        name: String,
        class: u8,
        edition: u8,
        tx: &Sender<Reply>,
    ) {
        let Some(root) = self.consume(generation) else {
            let _ = tx.send(Reply::WarlockCreated {
                generation,
                result: Err(STALE.into()),
            });
            return;
        };
        let result = self.publish(worker, root, profile, name, class, edition);
        if tx.send(Reply::WarlockCreated { generation, result }).is_ok() {
            self.ready(worker, tx);
        }
    }
}

#[cfg(test)]
fn profile_93847() -> Profile {
    Profile::new(93847, d2_gs::d2r::ALL_CAPABILITIES)
}

#[cfg(test)]
mod tests {
    use super::super::{GameReturns, ReturnTo, ServerConfig, Spawner, Warm};
    use super::*;
    use d2_gs::d2r::ALL_CAPABILITIES;
    use d2_save::d2r::game_version::WARLOCK;
    use d2r_ui::frontend::CharacterRow;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    const CLASS: u8 = 7;

    #[test]
    fn only_extended_data_is_served_and_still_passes_the_starter_profile_gate() {
        let retail = profile_93847();
        let wide = retail.with_data_profile(d2_tables::DataProfile::D2r34Extended);
        assert!(!served(retail) && served(wide));
        assert!(supports_profile(retail) && supports_profile(wide));
        assert!(!supports_profile(Profile::new(95033, ALL_CAPABILITIES)));
    }

    #[test]
    fn extended_data_refuses_a_new_classic_character_with_a_reason() {
        let retail = profile_93847();
        let wide = retail.with_data_profile(d2_tables::DataProfile::D2r34Extended);
        assert!(selected(retail, 4, CLASSIC, "Qa-Hero", &[]).is_ok());
        assert_eq!(selected(wide, 4, CLASSIC, "Qa-Hero", &[]), Err(crate::ruleset::EDITION_NOT_CREATABLE.into()));
        assert!(selected(wide, 6, 2, "Qa-Hero", &[]).is_ok());
        assert!(selected(wide, CLASS, WARLOCK, "Qa-Hero", &[]).is_ok());
    }

    fn hero(name: &str, path: &str) -> LocalCharacter {
        LocalCharacter {
            row: CharacterRow {
                name: name.into(),
                class: CLASS,
                level: 1,
                expansion: true,
                ..Default::default()
            },
            native_edition: Some(WARLOCK),
            native_birth: Some(1),
            baal: [false; 3],
            progression: 0,
            path: path.into(),
        }
    }

    // Construct the serialized command target directly. Never start the server.
    fn worker(dirs: Vec<PathBuf>) -> Tcpip {
        let config = ServerConfig {
            exe: PathBuf::new(),
            data: "d2r".into(),
            data_dir: PathBuf::new(),
            ready_timeout: Duration::from_secs(1),
            realm_proof_tls: Default::default(),
        };
        Tcpip {
            warm: Warm::new(Spawner(config), Duration::from_secs(1)),
            saves: Saves::In(dirs),
            listed: Vec::new(),
            returns: GameReturns::default(),
            game: None,
        }
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
    #[test]
    fn old_or_replayed_command_cannot_consume_a_new_offer() {
        Roots::with_test_snapshot(false, |root, _, _| {
            let old = next_generation().unwrap();
            let new = next_generation().unwrap();
            assert!(new > old);
            let mut creator = Creator::default();
            creator.offer = Some((new, root));
            assert!(creator.consume(old).is_none());
            let retained = creator.consume(new).unwrap();
            assert!(creator.consume(new).is_none());
            assert!(retained.read().unwrap().is_empty());
            creator.offer = Some((next_generation().unwrap(), retained));
            creator.invalidate();
            assert!(creator.offer.is_none());
        });
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
    #[test]
    fn same_path_same_row_replacement_invalidates_the_ready_offer() {
        Roots::with_test_snapshot(true, |root, _, reopen| {
            let prior = root.read().unwrap();
            let id = next_generation().unwrap();
            let mut creator = Creator::default();
            creator.offer = Some((id, root));
            let path = &prior[0].path;
            let mut bytes = std::fs::read(path).unwrap();
            // Change last-played time, preserving even the new birth identity.
            bytes[0x20] ^= 1;
            let sum = d2_save::save_header::checksum(&bytes);
            bytes[12..16].copy_from_slice(&sum.to_le_bytes());
            std::fs::write(path, bytes).unwrap();
            assert_eq!(reopen().read().unwrap(), prior);
            let held = creator.consume(id).unwrap();
            assert!(held.read().is_err());
            assert!(held.refresh().is_err());
            assert!(creator.consume(id).is_none());
        });
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
    #[test]
    fn empty_secondary_appearing_after_ready_invalidates_the_spent_offer() {
        Roots::with_test_snapshot(false, |root, secondary, reopen| {
            let id = next_generation().unwrap();
            let mut creator = Creator::default();
            creator.offer = Some((id, root));
            std::fs::create_dir(secondary).unwrap();
            assert!(reopen().read().unwrap().is_empty());
            let held = creator.consume(id).unwrap();
            assert!(held.read().is_err());
            assert!(held.refresh().is_err());
            assert!(creator.consume(id).is_none());

            // A fresh offer now sees the empty secondary as present.
            let present = next_generation().unwrap();
            let root = reopen();
            assert!(root.read().unwrap().is_empty());
            creator.offer = Some((present, root));
            #[cfg(windows)]
            {
                assert!(std::fs::remove_dir(secondary).is_err());
                creator.invalidate();
                std::fs::remove_dir(secondary).unwrap();
            }
            #[cfg(unix)]
            {
                std::fs::remove_dir(secondary).unwrap();
                assert!(creator.consume(present).unwrap().read().is_err());
            }
            assert!(creator.consume(present).is_none());
        });
    }

    #[test]
    fn refresh_refuses_stale_active_and_classic_requests_without_consuming_the_latest() {
        let mut t = worker(Vec::new());
        let mut creator = Creator::default();
        let (tx, rx) = mpsc::channel();
        creator.latest = Some(2);
        for id in [1, 2, 2] {
            creator.refresh(&mut t, id, &tx);
            assert!(matches!(
                rx.try_recv(),
                Ok(Reply::WarlockRefreshed { generation, next: None, result: Err(_) }) if generation == id
            ));
            assert!(rx.try_recv().is_err() && t.listed.is_empty());
            assert_eq!(creator.latest, Some(2));
            if id == 1 {
                let game = t.returns.reserve(ReturnTo::CharacterSelect).unwrap();
                t.returns.handoff(game);
            } else {
                t.returns = GameReturns::default();
            }
        }
        creator.invalidate();
        assert!(creator.latest.is_none());
    }

    #[test]
    fn classic_and_in_game_commands_never_open_a_directory() {
        let mut t = worker(Vec::new());
        let mut creator = Creator::default();
        let (tx, rx) = mpsc::channel();
        creator.ready(&t, &tx);
        assert!(rx.try_recv().is_err());
        let generation = next_generation().unwrap();
        creator.submit(&mut t, generation, profile_93847(), "QaHero".into(), CLASS, WARLOCK, &tx);
        assert!(
            matches!(rx.try_recv(), Ok(Reply::WarlockCreated { generation: got, result: Err(_) }) if got == generation)
        );
        assert!(rx.try_recv().is_err());
        assert!(creator.offer.is_none());
        #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
        Roots::with_test_snapshot(false, |root, _, _| {
            creator.offer = Some((generation, root));
            creator.submit(&mut t, generation, profile_93847(), "QaHero".into(), CLASS, WARLOCK, &tx);
            assert!(matches!(
                rx.try_recv(),
                Ok(Reply::WarlockCreated { result: Err(_), .. })
            ));
            assert!(creator.offer.is_none());
            assert!(rx.try_recv().is_err());
        });
        let game = t.returns.reserve(ReturnTo::CharacterSelect).unwrap();
        let active = t.returns.handoff(game);
        assert!(!t.idle_for_creation());
        creator.submit(&mut t, generation, profile_93847(), "QaHero".into(), CLASS, WARLOCK, &tx);
        assert!(matches!(
            rx.try_recv(),
            Ok(Reply::WarlockCreated { result: Err(_), .. })
        ));
        #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
        Roots::with_test_snapshot(false, |root, _, _| {
            creator.offer = Some((generation, root));
            creator.submit(&mut t, generation, profile_93847(), "QaHero".into(), CLASS, WARLOCK, &tx);
            assert!(matches!(
                rx.try_recv(),
                Ok(Reply::WarlockCreated { result: Err(_), .. })
            ));
            assert!(creator.offer.is_none());
            assert!(rx.try_recv().is_err());
        });
        assert!(t.returns.take(active).is_some());
        assert!(t.listed.is_empty());
    }

    #[test]
    fn exact_profile_class_edition_and_original_name_are_required() {
        let listed = [hero("Already", "old.d2s")];
        let p = profile_93847();
        assert!(selected(p, 7, 3, "Qa-Hero", &listed).is_ok());
        assert!(selected(p, 6, 2, "Qa-Hero", &listed).is_ok());
        assert!(selected(p, 4, 1, "Qa-Hero", &listed).is_ok());
        assert!(selected(Profile::new(95032, ALL_CAPABILITIES), 7, 3, "Qa-Hero", &listed).is_ok());
        for (profile, class, edition, name) in [
            (Profile::new(95033, ALL_CAPABILITIES), 7, 3, "Hero"),
            (Profile::new(95032, 3), 7, 3, "Hero"),
            (Profile::new(93847, 3), 7, 3, "Hero"),
            (Profile { layout: 1, ..p }, 7, 3, "Hero"),
            (Profile { save_version: 104, ..p }, 7, 3, "Hero"),
            (p, 8, 3, "Hero"),
            (p, 7, 2, "Hero"),
            (p, 5, 1, "Hero"),
            (p, 0, 0, "Hero"),
            (p, 0, 4, "Hero"),
            (p, 7, 3, "aLREADY"),
            (p, 7, 3, "He/ro"),
            (p, 7, 3, "Hero "),
            (p, 7, 3, "Hero..Name"),
        ] {
            assert!(selected(profile, class, edition, name, &listed).is_err());
        }
    }

    struct RotwOverrideGuard;

    impl Drop for RotwOverrideGuard {
        fn drop(&mut self) {
            crate::ruleset::override_rotw_for_thread(None);
        }
    }

    #[test]
    fn without_rotw_the_worker_refuses_edition_three_and_the_warlock() {
        let listed = [hero("Already", "old.d2s")];
        let retail = profile_93847();
        let extended = retail.with_data_profile(d2_tables::DataProfile::D2r34Extended);
        let _guard = RotwOverrideGuard;
        crate::ruleset::override_rotw_for_thread(Some(false));
        for p in [retail, extended] {
            assert_eq!(selected(p, 7, 3, "Qa-Hero", &listed), Err(crate::ruleset::ROTW_UNAVAILABLE.into()));
            assert_eq!(selected(p, 1, 3, "Qa-Hero", &listed), Err(crate::ruleset::ROTW_UNAVAILABLE.into()));
            assert!(selected(p, 7, 2, "Qa-Hero", &listed).is_err());
            assert!(selected(p, 7, 1, "Qa-Hero", &listed).is_err());
            assert!(selected(p, 6, 2, "Qa-Hero", &listed).is_ok());
            assert_eq!(selected(p, 4, 1, "Qa-Hero", &listed).is_ok(), p == retail);
        }
        crate::ruleset::override_rotw_for_thread(Some(true));
        for p in [retail, extended] {
            assert!(selected(p, 7, 3, "Qa-Hero", &listed).is_ok());
            assert!(selected(p, 1, 3, "Qa-Hero", &listed).is_ok());
            assert!(selected(p, 6, 2, "Qa-Hero", &listed).is_ok());
            assert_eq!(selected(p, 4, 1, "Qa-Hero", &listed).is_ok(), p == retail);
        }
    }

    #[test]
    fn reconcile_accepts_classic_and_expansion_starters_and_rejects_edition_mismatch() {
        let old = hero("Zed", "before.d2s");
        let listed = std::slice::from_ref(&old);
        for (class, edition, expansion) in [(4u8, CLASSIC, false), (6, d2_save::d2r::game_version::EXPANSION, true)] {
            let mut added = hero("Hero", "new.d2s");
            added.row.class = class;
            added.row.expansion = expansion;
            added.native_edition = Some(edition);
            let current = vec![old.clone(), added.clone()];
            let saves = reconcile(listed, current.clone(), "Hero", class, edition, &added.path).unwrap();
            assert_eq!(saves, [added.clone(), old.clone()]);
            let mut wrong_flag = current.clone();
            wrong_flag[1].row.expansion = !expansion;
            assert!(reconcile(listed, wrong_flag, "Hero", class, edition, &added.path).is_err());
            let mut wrong_edition = current;
            wrong_edition[1].native_edition = Some(WARLOCK);
            assert!(reconcile(listed, wrong_edition, "Hero", class, edition, &added.path).is_err());
        }
    }

    #[test]
    fn exact_new_path_and_unique_name_survive_roster_reordering() {
        let old = hero("Zed", "before.d2s");
        let listed = std::slice::from_ref(&old);
        let added = hero("Hero", "new.d2s");
        let current = vec![old.clone(), added.clone()];
        let saves = reconcile(listed, current.clone(), "Hero", CLASS, WARLOCK, &added.path).unwrap();
        assert_eq!(saves, [added.clone(), old.clone()]);
        assert!(reconcile(listed, current.clone(), "hero", CLASS, WARLOCK, &added.path).is_err());
        assert!(reconcile(listed, current.clone(), "Hero", CLASS, WARLOCK, &old.path).is_err());
        assert!(reconcile(listed, vec![added.clone()], "Hero", CLASS, WARLOCK, &added.path).is_err());
        for duplicate in [hero("heRO", "other.d2s"), hero("ZED", "another.d2s")] {
            let mut torn = current.clone();
            torn.push(duplicate);
            assert!(reconcile(listed, torn, "Hero", CLASS, WARLOCK, &added.path).is_err());
        }
        for field in 0..9 {
            let mut torn = current.clone();
            match field {
                0 => torn[0].row.level += 1,
                1 => torn[1].row.class -= 1,
                2 => torn[1].native_edition = Some(2),
                3 => torn[1].row.level += 1,
                4 => torn[1].progression += 1,
                5 => torn[1].row.expansion = false,
                6 => torn[1].row.dead = true,
                7 => torn[1].row.hardcore = true,
                _ => torn[1].row.ladder = true,
            }
            assert!(reconcile(listed, torn, "Hero", CLASS, WARLOCK, &added.path).is_err());
        }
    }

    fn installed_starter(build: u32) {
        d2r_assets::gamefiles::require();
        let profile = Profile::new(build, ALL_CAPABILITIES);
        assert_eq!(crate::native_profile::installed_profile().unwrap(), profile);
        let writer = installed_writer(profile).unwrap();
        assert_eq!(writer.profile(), profile);
        let request = Request {
            name: b"QaHero",
            created: 1_700_000_000,
            item_seed: 123,
        };
        let bytes = writer.encode(request, &[]).unwrap();
        writer.verify(request, &bytes).unwrap();
        println!("starter build={build} bytes={} md5={:02x?}", bytes.len(), d2r_assets::pool::md5(&bytes));
    }

    #[test]
    fn every_class_starts_in_every_edition() {
        use d2_save::d2r::game_version::{CLASSIC, EXPANSION};
        d2r_assets::gamefiles::require();
        let writer = installed_writer(crate::native_profile::installed_profile().unwrap()).unwrap();
        let request = Request { name: b"QaHero", created: 1_700_000_000, item_seed: 123 };
        for (edition, last) in [(CLASSIC, 4), (EXPANSION, 6), (WARLOCK, 7)] {
            for class in 0..=last {
                let bytes = writer.encode_for_edition(class, edition, request, &[]).unwrap_or_else(|e| panic!("edition {edition} class {class}: {e}"));
                assert_eq!((bytes[0xf8], bytes[0x18]), (edition, class));
                d2_gs::stash::upload_frames(&bytes, &[], 0).unwrap_or_else(|e| panic!("edition {edition} class {class}: {e}"));
            }
        }
    }

    #[test]
    #[ignore = "requires installed 93847 through D2R_GAME_FILES"]
    fn installed_93847_starter_in_memory() {
        installed_starter(93847);
    }

    #[test]
    #[ignore = "requires installed 95032 through D2R_GAME_FILES"]
    fn installed_95032_starter_in_memory() {
        installed_starter(95032);
    }

    #[cfg(d2r_world_host)]
    #[test]
    #[ignore = "dedicated native 93847 process, D2R_GAME_FILES and synthetic TEMP"]
    fn installed_93847_serialized_creation_and_refresh() {
        serialized_creation_and_refresh(93847, 95032);
    }

    #[cfg(d2r_world_host)]
    #[test]
    #[ignore = "dedicated native 95032 process, D2R_GAME_FILES and synthetic TEMP"]
    fn installed_95032_serialized_creation_and_refresh() {
        serialized_creation_and_refresh(95032, 93847);
    }

    #[cfg(d2r_world_host)]
    fn serialized_creation_and_refresh(build: u32, other_build: u32) {
        use std::fs;
        // The ruleset is process-wide. Refuse a mixed or unscoped test sweep.
        let module = module_path!().split_once("::").unwrap().1;
        let case = format!("{module}::installed_{build}_serialized_creation_and_refresh");
        let args: Vec<_> = std::env::args().skip(1).collect();
        assert_eq!(
            args.iter().map(String::as_str).collect::<Vec<_>>(),
            [
                "realm",
                "--ignored",
                "--exact",
                "--test-threads=1",
                case.as_str(),
                "--",
                "--d2r"
            ]
        );
        crate::ruleset::startup_args().unwrap();
        d2r_assets::gamefiles::require();
        let profile = Profile::new(build, ALL_CAPABILITIES);
        let wrong = Profile::new(other_build, ALL_CAPABILITIES);
        assert_eq!(installed_profile().unwrap(), profile);
        assert_eq!(installed_writer(wrong).err().unwrap(), "wrong native build marker");

        struct Sandbox(PathBuf);
        impl Drop for Sandbox {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("worker-starter-{}-{nonce}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let scratch = Sandbox(base);
        let primary = scratch.0.join("d2r-saves");
        let other = scratch.0.join("other").join("d2r-saves");
        fs::create_dir(&primary).unwrap();
        fs::create_dir(other.parent().unwrap()).unwrap();
        fs::create_dir(&other).unwrap();
        let mut t = worker(vec![primary.clone(), primary.clone(), other.clone()]);
        let mut creator = Creator::default();
        let (tx, rx) = mpsc::channel();
        let ready = || match rx.try_recv().unwrap() {
            Reply::WarlockReady {
                generation,
                profile: Some(p),
            } if p == profile => generation,
            other => panic!("missing verified creation offer: {other:?}"),
        };
        let rejected = |generation| {
            assert!(matches!(rx.try_recv(),
            Ok(Reply::WarlockCreated { generation: got, result: Err(_) }) if got == generation))
        };

        creator.ready(&t, &tx);
        let mismatch = ready();
        creator.submit(&mut t, mismatch, wrong, "QaHero".into(), CLASS, WARLOCK, &tx);
        rejected(mismatch);
        assert_eq!(fs::read_dir(&primary).unwrap().count(), 0);
        let first = ready();
        assert!(first > mismatch);
        creator.submit(&mut t, first, profile, "QaHero".into(), 8, WARLOCK, &tx);
        rejected(first);
        let second = ready();
        creator.submit(&mut t, first, profile, "QaHero".into(), CLASS, WARLOCK, &tx);
        rejected(first);
        assert!(rx.try_recv().is_err());
        assert_eq!(fs::read_dir(&primary).unwrap().count(), 0);

        creator.submit(&mut t, second, profile, "QaHero".into(), CLASS, WARLOCK, &tx);
        let Reply::WarlockCreated {
            generation,
            result: Ok(created),
        } = rx.try_recv().unwrap()
        else {
            panic!("expected one atomic creation result");
        };
        assert_eq!(generation, second);
        assert_eq!(created.name, "QaHero");
        assert_eq!(created.rows, rows(&t.listed));
        assert_eq!(created.looks.len(), 1);
        assert_eq!((&created.looks[0].name, created.looks[0].class), (&created.name, CLASS));
        assert_eq!(t.listed.len(), 1);
        let path = t.listed[0].path.clone();
        assert_eq!(path.parent(), Some(primary.as_path()));
        let original = fs::read(&path).unwrap();
        let third = ready();
        creator.submit(&mut t, third, profile, "qahero".into(), CLASS, WARLOCK, &tx);
        rejected(third);
        let fourth = ready();
        // Install a second disposable actor, then replace only that actor
        // after a fresh offer. A new scan still reports exactly the same rows.
        let writer = creator.writer.as_ref().unwrap();
        let image = |seed, created| {
            writer
                .encode(
                    Request {
                        name: b"QaPrior",
                        created,
                        item_seed: seed,
                    },
                    &[],
                )
                .unwrap()
        };
        let before = image(123, 1);
        let changed = image(456, 1);
        let reborn = image(123, 2);
        assert!(changed != before);
        let prior = other.join("prior.d2s");
        fs::write(&prior, &before).unwrap();
        t.listed = roots(&t.saves).unwrap().read().unwrap();
        creator.ready(&t, &tx);
        let bound = ready();
        assert!(bound > fourth);
        // Replace the synthetic character *after* the ordinary rescan.
        // Even a valid final image cannot switch the selected birth.
        let rescanned = t.saves.read();
        fs::write(&prior, &reborn).unwrap();
        for route in [None, Some(0)] {
            let err = super::super::choose(&t.listed, &rescanned, "QaPrior", route).unwrap_err();
            assert!(err.contains("edition changed"), "{err}");
        }
        assert_eq!(fs::read(&prior).unwrap(), reborn);
        fs::write(&prior, &changed).unwrap();
        assert_eq!(roots(&t.saves).unwrap().read().unwrap(), t.listed);
        creator.submit(&mut t, bound, profile, "QaNext".into(), CLASS, WARLOCK, &tx);
        rejected(bound);
        let fresh = ready();
        assert!(fresh > bound);
        assert_eq!(fs::read_dir(&primary).unwrap().count(), 1);
        assert!(fs::read(&prior).unwrap() == changed);

        // A present directory stays pinned on Windows. Its contents can
        // still disappear, which must invalidate the outstanding submission.
        fs::remove_file(&prior).unwrap();
        assert!(fs::remove_dir(&other).is_err());
        creator.submit(&mut t, fresh, profile, "QaNext".into(), CLASS, WARLOCK, &tx);
        rejected(fresh);
        fs::remove_dir(&other).unwrap();
        let Reply::WarlockReady {
            generation: disabled,
            profile: None,
        } = rx.try_recv().unwrap()
        else {
            panic!("expected disabled offer");
        };
        // A missing root and then a duplicate must remain disabled. Neither
        // recovery rotates a save or publishes a partial display.
        let prior_rows = t.listed.clone();
        let mut id = disabled;
        for missing in [true, false] {
            if !missing {
                fs::create_dir(&other).unwrap();
                fs::write(&prior, &original).unwrap();
                // The ordinary scan still displays one winner. A late peer
                // in the second root must block both Host and Join.
                let conflicted = t.saves.read();
                assert_eq!(conflicted.len(), 1);
                for route in [None, Some(0)] {
                    let err = super::super::choose(&t.listed, &conflicted, "QaHero", route).unwrap_err();
                    assert!(err.contains("Duplicate"), "{err}");
                }
                assert_eq!(fs::read(&prior).unwrap(), original);
            }
            creator.refresh(&mut t, id, &tx);
            let Reply::WarlockRefreshed {
                generation,
                next: Some(next),
                result: Err(_),
            } = rx.try_recv().unwrap()
            else {
                panic!("unsafe refresh accepted");
            };
            assert_eq!(generation, id);
            assert!(next > id && creator.offer.is_none());
            assert_eq!(t.listed, prior_rows);
            id = next;
        }
        fs::remove_file(&prior).unwrap();
        creator.refresh(&mut t, id, &tx);
        let Reply::WarlockRefreshed {
            generation,
            next: Some(next),
            result: Ok(roster),
        } = rx.try_recv().unwrap()
        else {
            panic!("repaired roots did not refresh");
        };
        assert_eq!(generation, id);
        assert!(next > id && t.listed.len() == 1);
        assert_eq!(roster.profile, profile);
        assert_eq!(roster.rows, rows(&t.listed));
        assert_eq!(roster.looks.len(), 1);
        for route in [None, Some(0)] {
            assert_eq!(
                super::super::choose(&t.listed, &t.saves.read(), "QaHero", route)
                    .unwrap()
                    .1,
                original
            );
        }
        creator.refresh(&mut t, id, &tx);
        assert!(matches!(
            rx.try_recv(),
            Ok(Reply::WarlockRefreshed {
                next: None,
                result: Err(_),
                ..
            })
        ));
        assert!(creator.consume(next).is_some());
        assert!(rx.try_recv().is_err());
        assert_eq!(fs::read_dir(&primary).unwrap().count(), 1);
        assert_eq!(fs::read(path).unwrap(), original);
    }
}
