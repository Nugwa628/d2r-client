//! Installed CPU integration gate for the offline creator. Run in its own
//! native test process with an isolated TEMP. Never start the warm server.
use super::super::{Cmd, GameTicket, JoinedGame, Reply, ReturnTo, ServerConfig, Spawner, Warm, choose};
use super::{Creator, Request, Roots, Saves, Tcpip, create_new, installed_writer};
use crate::realm_ui::{Frontend, Screen, warlock_dialog};
use d2_gs::d2r::{ALL_CAPABILITIES, Profile};
use d2r_ui::{
    assets::{Assets, GameReader},
    frontend::{Layouts, TextKey, tree},
    text::Fonts,
    ui::{Input, Ui, UiState},
};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

const UI: &str = "offline_click_worker_and_reopen";
const SCAN: &str = "mutation_before_and_after_publication";

include!("empty_offer.rs");

fn installed(build: u32) -> Profile {
    // Process-wide startup is irreversible. Refuse mixed or unscoped tests.
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    let profile = *PROFILE.get_or_init(|| {
        let module = module_path!().split_once("::").unwrap().1;
        let args: Vec<_> = std::env::args().skip(1).collect();
        let [mode, ignored, exact, serial, cases @ .., end, flag] = args.as_slice() else {
            panic!("run the dedicated offline creation batch");
        };
        assert_eq!(
            [mode, ignored, exact, serial, end, flag].map(String::as_str),
            ["realm", "--ignored", "--exact", "--test-threads=1", "--", "--d2r"]
        );
        let allowed = [UI, SCAN, EMPTY].map(|case| format!("{module}::installed_{build}_{case}"));
        assert!(!cases.is_empty() && cases.iter().all(|case| allowed.contains(case)));
        crate::ruleset::startup_args().unwrap();
        d2r_assets::gamefiles::require();
        crate::ruleset::bind_installed_profile().unwrap();
        crate::ruleset::d2r_profile()
    });
    assert_eq!(profile, Profile::new(build, ALL_CAPABILITIES));
    profile
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let tmp = std::env::temp_dir();
        assert!(tmp.is_absolute());
        assert!(!tmp.components().any(|part| part == std::path::Component::ParentDir));
        for part in tmp.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let meta = fs::symlink_metadata(part).unwrap();
            assert!(meta.is_dir() && meta.file_attributes() & 0x400 == 0);
        }
        let base = tmp.join(format!("creation-gate-{}-{label}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let case = Self(base);
        for dir in case.dirs() {
            fs::create_dir(dir.parent().unwrap()).unwrap();
            fs::create_dir(dir).unwrap();
        }
        case
    }

    fn dirs(&self) -> [PathBuf; 2] {
        ["bin", "work"].map(|part| self.0.join(part).join("d2r-saves"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            if !std::thread::panicking() {
                panic!("failed to remove owned test directory: {e}");
            }
        }
    }
}

fn only(dir: &Path, path: &Path, bytes: &[u8]) {
    let files: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files, [path.to_owned()]);
    assert!(fs::read(path).unwrap() == bytes);
}

fn fixture(name: &str, seed: u32) -> Request<'_> {
    Request {
        name: name.as_bytes(),
        created: 1_700_000_000,
        item_seed: seed,
    }
}

fn target(dirs: &[PathBuf]) -> Tcpip {
    let config = ServerConfig {
        exe: PathBuf::new(),
        data: "d2r".into(),
        data_dir: PathBuf::new(),
        ready_timeout: Duration::from_secs(1),
        realm_proof_tls: Default::default(),
    };
    Tcpip {
        warm: Warm::new(Spawner(config), Duration::from_secs(1)),
        saves: Saves::In(dirs.to_vec()),
        listed: vec![],
        returns: Default::default(),
        game: None,
    }
}

// Use the installed control rectangles and the complete frontend event path.
// Both pointer edges run through the same persistent immediate-mode state.
struct Panel {
    assets: Assets,
    fonts: Fonts,
    state: UiState,
    layouts: Layouts,
}

impl Panel {
    fn new() -> Self {
        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        Self {
            fonts: Fonts::new(&assets).unwrap(),
            layouts: Layouts::load(&assets).unwrap(),
            assets,
            state: UiState::default(),
        }
    }

    fn click(&mut self, f: &mut Frontend, target: &str, text: &str) {
        let layout = if target == "CreateCharacter" {
            &self.layouts.select
        } else if target == "QuickPlayButton" {
            &self.layouts.menu
        } else {
            &self.layouts.create
        };
        let cursor = {
            let mut measure = UiState::default();
            let input = Input::default();
            let ui = Ui::new(&self.assets, &mut self.fonts, &input, &mut measure, 1920, 1080);
            let r = tree::rect(&ui, layout.get(target).unwrap(), [0.; 2]);
            assert!(r.w > 0. && r.h > 0.);
            [r.x + 0.5 * r.w, r.y + 0.5 * r.h]
        };
        for down in [true, false] {
            let input = Input {
                cursor,
                down,
                pressed: down,
                released: !down,
                dt: 1. / 60.,
                ..Default::default()
            };
            let mut ui = Ui::new(&self.assets, &mut self.fonts, &input, &mut self.state, 1920, 1080);
            let keys: Vec<_> = (if down { text } else { "" }).chars().map(TextKey::Char).collect();
            f.draw(&mut ui, &self.layouts, &keys);
            let _ = ui.finish();
        }
    }

    fn submit(
        &mut self,
        f: &mut Frontend,
        expected: u64,
        draft: &str,
        worker: &mut Tcpip,
        creator: &mut Creator,
        tx: &mpsc::Sender<Reply>,
    ) {
        self.click(f, "CreateCharacter", "");
        assert_eq!(f.screen, Screen::Create);
        self.click(f, "Warlock", "");
        assert_eq!(f.create.class, Some(7));
        self.click(f, "ToGame", draft);
        assert!(f.busy && f.warlock.waiting());
        assert_eq!(f.screen, Screen::Select);
        let Some(Cmd::CreateWarlock {
            generation,
            profile,
            name,
            class,
            edition,
        }) = f.outbox.pop()
        else {
            panic!("expected exactly one native command");
        };
        assert!(f.outbox.is_empty());
        assert_eq!(
            (generation, profile, name.as_str(), class, edition),
            (expected, crate::ruleset::d2r_profile(), draft, 7, 3)
        );
        creator.submit(worker, generation, profile, name, class, edition, tx);
    }
}

fn offer(f: &mut Frontend, rx: &mpsc::Receiver<Reply>, enabled: bool) -> u64 {
    let msg = rx.try_recv().unwrap();
    let Reply::WarlockReady { generation, profile } = &msg else {
        panic!("expected a readiness token")
    };
    let id = *generation;
    assert_eq!(*profile, enabled.then(crate::ruleset::d2r_profile));
    f.reply(msg);
    assert!(rx.try_recv().is_err());
    id
}

#[test]
#[ignore = "dedicated native 93847 WINDOW batch with isolated TEMP"]
fn installed_93847_offline_click_worker_and_reopen() {
    offline_click_worker_and_reopen(93847);
}

#[test]
#[ignore = "dedicated native 95032 WINDOW batch with isolated TEMP"]
fn installed_95032_offline_click_worker_and_reopen() {
    offline_click_worker_and_reopen(95032);
}

fn offline_click_worker_and_reopen(build: u32) {
    let profile = installed(build);
    let scratch = Scratch::new("ui");
    let [primary, other] = scratch.dirs();
    let writer = installed_writer(profile).unwrap();
    // An existing hero sorts ahead of the new one. Selecting index zero
    // unconditionally cannot pass this case.
    let old = writer.encode(fixture("Amber", 1), &[]).unwrap();
    let prior = other.join("prior.d2s");
    fs::write(&prior, &old).unwrap();
    let mut worker = target(&scratch.dirs());
    let mut creator = Creator::default();
    let (tx, rx) = mpsc::channel();
    let mut front = Frontend::tcpip(false, 4000);
    front.warlock = warlock_dialog::State::bound(profile);
    worker.characters(&tx);
    front.reply(rx.try_recv().unwrap());
    front.reply(rx.try_recv().unwrap());
    front.select.selected = Some(0);
    assert_eq!(front.select_stage_input(), Some(("Amber", None)));
    creator.ready(&worker, &tx);
    let id = offer(&mut front, &rx, true);
    front.reply(Reply::WarlockReady {
        generation: id,
        profile: None,
    });
    let mut panel = Panel::new();
    let name = "Veil-AshWarlock";
    panel.submit(&mut front, id, name, &mut worker, &mut creator, &tx);

    // Untagged messages and a different generation must not finish the draft.
    front.reply(Reply::Characters(vec![]));
    front.reply(Reply::Looks(vec![]));
    front.reply(Reply::WarlockCreated {
        generation: id - 1,
        result: Err("stale".into()),
    });
    assert!(front.busy && front.warlock.waiting() && front.notice.is_none());
    assert_eq!(front.select_stage_input(), Some(("Amber", None)));
    let msg = rx.try_recv().unwrap();
    assert!(
        matches!(&msg, Reply::WarlockCreated { generation, result: Ok(c) } if *generation == id && c.name == name)
    );
    front.reply(msg);
    assert_eq!(front.select.selected, Some(1));
    assert_eq!(front.select_stage_input(), Some((name, None)));
    assert_eq!(front.rows.len(), 2);
    assert_eq!(front.looks.len(), 2);
    assert_eq!(
        (front.rows[1].0.level, front.rows[1].0.class, front.rows[1].1),
        (1, 7, 0)
    );
    assert!(!front.busy && front.joined.is_none() && front.outbox.is_empty());
    assert!(front.private_play.is_none() && front.notice.is_none());
    let next = offer(&mut front, &rx, true);
    assert!(next > id);

    // Consume private Play here, before a host can start.
    panel.click(&mut front, "QuickPlayButton", "");
    if !d2r_ui::frontend::character_select::realm_keynav_polish_on() {
        front.resolve_play_difficulty(Some(0));
    }
    let Some(Cmd::HostTcpip { character, difficulty, public: false, port: 4000, terror_zones: false }) = front.outbox.pop() else {
        panic!("expected private Play for the created Warlock");
    };
    assert!(front.outbox.is_empty());
    assert_eq!((character.as_str(), difficulty), (name, 0));

    // Reopen independently through the actual Play/Join selection guard.
    // Recover the production clock and seed from the opaque slot to compare
    // deterministic bytes without changing the product's entropy source.
    let reopened = worker.saves.read();
    assert_eq!(reopened, worker.listed);
    let (hero, image) = choose(&worker.listed, &reopened, &character, Some(difficulty)).unwrap();
    assert_eq!(hero.path.parent(), Some(primary.as_path()));
    assert_eq!((hero.native_edition, hero.progression), (Some(3), 0));
    assert!(choose(&worker.listed, &reopened, name, Some(1)).is_err());
    let stem = hero.path.file_stem().unwrap().to_str().unwrap();
    let (stamp, seed) = stem.strip_prefix("warlock-").unwrap().split_once('-').unwrap();
    assert_eq!((stamp.len(), seed.len()), (8, 8));
    let req = Request {
        name: name.as_bytes(),
        created: u32::from_str_radix(stamp, 16).unwrap(),
        item_seed: u32::from_str_radix(seed, 16).unwrap(),
    };
    writer.verify(req, &image).unwrap();
    assert!(writer.encode(req, &["Amber"]).unwrap() == image);
    only(&primary, &hero.path, &image);
    only(&other, &prior, &old);

    // Exercise the real mailbox order after a game without offering a sink
    // or opening any connection. The offer is unusable until batch commit.
    let destination = ReturnTo::CharacterSelect;
    let game = worker.returns.reserve(destination).unwrap();
    let generation = worker.returns.handoff(game);
    creator.invalidate();
    front.reply(Reply::Joined(JoinedGame {
        generation,
        destination,
        timing: None,
        direct_named_join: false,
        ticket: GameTicket {
            address: std::net::Ipv4Addr::LOCALHOST,
            port: 4000,
            game_hash: 1,
            game_token: 2,
            game_name: String::new(),
            character: Some((name.into(), 7)),
        },
    }));
    assert_eq!(front.screen, Screen::InGame);
    crate::play::StarterNetwork::assert_created_controls(profile, &image);
    front.game_ended(generation, true);
    assert!(matches!(front.outbox.as_slice(), [Cmd::GameEnded { generation: got, .. }] if *got == generation));
    front.outbox.clear();
    worker.game_ended(generation, &tx);
    creator.ready(&worker, &tx);
    let returned = rx.try_recv().unwrap();
    assert!(matches!(&returned, Reply::GameReturned(_)));
    front.reply(returned);
    let after_return = offer(&mut front, &rx, true);
    assert!(after_return > next);
    assert!(front.busy && front.return_fence.returning());
    front.finish_worker_batch().expect("commit returned roster");
    // Make an external folded-name collision after readiness. The new
    // submission must fail without an untagged refresh or a second local slot.
    let collision = writer.encode(fixture("Moon", 2), &[]).unwrap();
    let foreign = other.join("import.d2s");
    fs::write(&foreign, &collision).unwrap();
    panel.submit(&mut front, after_return, "mOOn", &mut worker, &mut creator, &tx);
    let rejection = rx.try_recv().unwrap();
    assert!(
        matches!(&rejection, Reply::WarlockCreated { generation, result: Err(_) } if *generation == after_return)
    );
    front.reply(rejection);
    assert!(!front.busy && !front.warlock.waiting() && front.notice.is_some());
    let disabled = offer(&mut front, &rx, false);
    assert!(disabled > after_return);
    front.notice = None;
    front.reply(Reply::WarlockReady {
        generation: after_return,
        profile: Some(profile),
    });
    panel.click(&mut front, "CreateCharacter", "");
    assert_eq!(front.screen, Screen::Select);
    assert_eq!(front.rows.len(), 2);
    assert!(front.outbox.is_empty());
    only(&primary, &hero.path, &image);
    assert!(fs::read(&prior).unwrap() == old && fs::read(&foreign).unwrap() == collision);
}

#[test]
#[ignore = "dedicated native 93847 WINDOW batch with isolated TEMP"]
fn installed_93847_mutation_before_and_after_publication() {
    mutation_before_and_after_publication(93847);
}

#[test]
#[ignore = "dedicated native 95032 WINDOW batch with isolated TEMP"]
fn installed_95032_mutation_before_and_after_publication() {
    mutation_before_and_after_publication(95032);
}

fn mutation_before_and_after_publication(build: u32) {
    let writer = installed_writer(installed(build)).unwrap();
    let old = writer.encode(fixture("Amber", 3), &[]).unwrap();
    let replacement = writer.encode(fixture("Amber", 4), &[]).unwrap();
    assert!(old != replacement);
    let req = fixture("Veil", 5);
    let expected = writer.encode(req, &["Amber"]).unwrap();
    for at in [2, 3] {
        let scratch = Scratch::new(if at == 2 { "before" } else { "after" });
        let [primary, other] = scratch.dirs();
        let prior = other.join("same.d2s");
        fs::write(&prior, &old).unwrap();
        let roots = Roots::explicit(&scratch.dirs()).unwrap();
        let listed = roots.read().unwrap();
        let mut pass = 0;
        let result = create_new::warlock(roots.directory(), &writer, req, || {
            pass += 1;
            if pass == at {
                fs::write(&prior, &replacement).unwrap();
                // Ordinary row comparison cannot distinguish this replacement.
                let fresh = Roots::explicit(&scratch.dirs()).unwrap().read().unwrap();
                assert_eq!(fresh.iter().find(|c| c.path == prior), listed.first());
            }
            roots.refresh()
        });
        assert!(result.is_err());
        assert_eq!(pass, at);
        assert!(roots.read().is_err(), "do not reuse a failed scan");
        only(&other, &prior, &replacement);
        if at == 2 {
            assert!(fs::read_dir(&primary).unwrap().next().is_none());
        } else {
            let slot = primary.join(format!("warlock-{:08x}-{:08x}.d2s", req.created, req.item_seed));
            only(&primary, &slot, &expected);
            let fresh = Roots::explicit(&scratch.dirs()).unwrap().read().unwrap();
            assert!(
                fresh
                    .iter()
                    .any(|c| c.path == slot && c.row.name == "Veil" && c.row.level == 1)
            );
        }
    }
}
