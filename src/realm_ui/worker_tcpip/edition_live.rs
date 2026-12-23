//! Every save edition end to end on the real warm server: create, host, join, bank, leave, rejoin.
//! Ignored by default. Run alone (it selects the process rules) with `--ignored --exact`, `D2R_TCPIP_LIVE_SERVER`,
//! `D2R_GAME` and, for a modded game, `D2R_TCPIP_LIVE_MODS`.
use super::*;
use crate::play::headless::HeadlessGame;
use crate::play::AttachedNetworkOutcome;
use crate::presentation::{Action, SharedBank, Snapshot};
use d2_gs::stash::{Action as BankAction, Slot, Tab};
use d2_save::d2r::{D2rSave, game_version::{CLASSIC, EXPANSION, WARLOCK}};
use d2_items::d2r_item_codec::{D2rItemData, d2r_from_item};
use d2_items::item_codec::{F_COMPACT, F_IDENTIFIED, F_JUSTSAVED, Item, MODE_STORED};
use d2_save::layout::{char_stats::CharStat, d2r_head::HeaderLadder, d2r_item_lists::Record};
use d2_save::stash::Stash;
use d2r_ui::inventory::Location;
use std::path::Path;

const LOAD: Duration = Duration::from_secs(120);
const ANSWER: Duration = Duration::from_secs(20);
const GOLD: u16 = 14;
const PURSE: u32 = 500;
const DEPOSIT: u32 = 123;
/// The backpack rows a stash request can name.
const BANK_ROWS: u8 = 4;

struct Case {
    name: &'static str,
    class: u8,
    edition: u8,
    hardcore: bool,
    stash: &'static str,
}

const CASES: [Case; 6] = [
    Case { name: "Lodsoft", class: 1, edition: EXPANSION, hardcore: false, stash: "SharedStashSoftCoreV2.d2i" },
    Case { name: "Lodhard", class: 6, edition: EXPANSION, hardcore: true, stash: "SharedStashHardCoreV2.d2i" },
    Case { name: "Classicsoft", class: 0, edition: CLASSIC, hardcore: false, stash: "ClassicSharedStashSoftCoreV2.d2i" },
    Case { name: "Classichard", class: 4, edition: CLASSIC, hardcore: true, stash: "ClassicSharedStashHardCoreV2.d2i" },
    Case { name: "Rotwsoft", class: 7, edition: WARLOCK, hardcore: false, stash: "ModernSharedStashSoftCoreV2.d2i" },
    Case { name: "Rotwhard", class: 2, edition: WARLOCK, hardcore: true, stash: "ModernSharedStashHardCoreV2.d2i" },
];

fn start() -> ServerConfig {
    crate::ruleset::apply_startup_args(&mut ["--d2r", "--shared-stash", "realm"].map(String::from).to_vec())
        .expect("run this test alone with --exact");
    let mods = std::env::var_os("D2R_TCPIP_LIVE_MODS").map(PathBuf::from);
    crate::mods::initialize(&crate::mods::ModsStartupConfig { disabled: mods.is_none(), dir: mods }).unwrap();
    crate::play::open_assets().unwrap();
    crate::ruleset::bind_installed_profile().unwrap();
    let var = |name| PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("set {name}")));
    ServerConfig {
        exe: var("D2R_TCPIP_LIVE_SERVER"),
        data: "d2r".into(),
        data_dir: var("D2R_GAME"),
        ready_timeout: LOAD,
        realm_proof_tls: server::HostProofTls::Disabled,
    }
}

fn reply<T>(w: &Worker, what: &str, mut read: impl FnMut(Reply) -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + LOAD;
    loop {
        match w.replies.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(Reply::Error(e)) => panic!("{what}: {e}"),
            Ok(other) => {
                if let Some(found) = read(other) {
                    return found;
                }
            }
            Err(e) => panic!("{what}: {e}"),
        }
    }
}

fn save_of(path: &Path, edition: u8) -> D2rSave {
    D2rSave::parse_native(&std::fs::read(path).unwrap(), open::native_tables_for_edition(edition).unwrap()).unwrap()
}

fn gold_of(save: &D2rSave) -> u32 {
    save.stats.stats.iter().find(|s| s.id == GOLD).and_then(|s| s.value).unwrap_or(0) as u32
}

fn hero_path(dir: &Path, case: &Case) -> PathBuf {
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "d2s") && std::fs::read(p).unwrap()[0x18] == case.class)
        .unwrap_or_else(|| panic!("{}: no created save", case.name))
}

fn gem(code: [u8; 4], x: u32, tables: &d2_tables::TxtSaveTables) -> Record {
    let item = Item {
        flags: F_IDENTIFIED | F_COMPACT | F_JUSTSAVED,
        format: 101,
        mode: MODE_STORED,
        ground: None,
        body_loc: 0,
        x,
        y: 3,
        page: 1,
        code,
        ear: None,
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        socketed: Vec::new(),
        ext: None,
    };
    let version = crate::ruleset::native_save_version();
    Record { item: d2r_from_item(&item, &D2rItemData::default(), 0, version, tables).unwrap(), socketed: Vec::new() }
}

/// Creation offers neither gold, gems nor hardcore, so they are written into the new file. A mod server refuses
/// a Classic starter, so there the case starts from an Expansion file.
fn endow(path: &Path, case: &Case) {
    let tables = open::native_tables_for_edition(case.edition).unwrap();
    let mut save = save_of(path, std::fs::read(path).unwrap()[0xf8]);
    if save.game_version() != case.edition {
        let HeaderLadder::LadderV104(ladder) = &mut save.head.header.ladder else { panic!("no edition in the header") };
        ladder.game_version = case.edition;
        save.head.header.status &= !0x20;
        save.items.tail = None;
        save.items.player.items.clear();
    }
    let items = &mut save.items.player;
    let taken: Vec<_> = items.items.iter().filter_map(|r| r.item.stored.as_ref()).filter(|p| p.page == 1).map(|p| (p.x, p.y)).collect();
    // No starter item is larger than 2 x 4.
    let free = |x: u8| !taken.iter().any(|&(left, top)| (left..left + 2).contains(&x) && top < BANK_ROWS);
    let cells: Vec<_> = (0..10).filter(|&x| free(x)).take(2).collect();
    items.items.extend([gem(*b"gcv ", cells[0].into(), tables), gem(*b"gcw ", cells[1].into(), tables)]);
    items.count = items.items.len() as u16;
    save.stats.stats.retain(|s| s.id != GOLD);
    let at = save.stats.stats.iter().position(|s| s.id > GOLD).unwrap();
    save.stats.stats.insert(at, CharStat { id: GOLD, param: Some(0), value: Some(u64::from(PURSE)) });
    if case.hardcore {
        save.head.header.status |= 4;
    }
    std::fs::write(path, save.encode_native(tables).unwrap()).unwrap();
}

struct Table<'a> {
    game: HeadlessGame,
    case: &'a Case,
    opened: u32,
}

impl<'a> Table<'a> {
    fn sit(w: &Worker, case: &'a Case) -> (Self, GameGeneration) {
        w.send(Cmd::HostTcpip { character: case.name.into(), difficulty: 0, public: false, port: 4000, terror_zones: case.edition != CLASSIC });
        let joined = reply(w, "host", |r| if let Reply::Joined(j) = r { Some(j) } else { None });
        let mut game = HeadlessGame::join(joined.ticket);
        let started = std::time::Instant::now();
        let opened = loop {
            let key = game.wait("the town stash", LOAD, |s| s.object_input.stash_label().map(|(key, _)| key));
            game.act(Action::OperateStash { object: key });
            let until = std::time::Instant::now() + Duration::from_secs(4);
            let open = game.wait("the stash", LOAD, |s| match &s.stash {
                Some(stash) => Some(Some(stash.opened)),
                None => (std::time::Instant::now() > until).then_some(None),
            });
            if let Some(opened) = open {
                break opened;
            }
            assert!(started.elapsed() < LOAD, "{}: the stash never opened", case.name);
        };
        (Self { game, case, opened }, joined.generation)
    }

    fn view<T>(&mut self, what: &str, mut read: impl FnMut(&Snapshot, &SharedBank) -> Option<T>) -> T {
        let what = format!("{}: {what}", self.case.name);
        self.game.wait(&what, ANSWER, |s| s.shared_bank.as_deref().filter(|b| !b.pending).and_then(|b| read(s, b)))
    }

    fn bank(&mut self, action: BankAction) {
        let generation = self.view("a shared bank", |_, b| Some(b.generation));
        self.game.act(Action::SharedBank { opened: self.opened, generation, action });
        self.view(&format!("the result of {action:?}"), |_, b| (b.generation > generation).then_some(()));
    }

    fn rise(self, w: &Worker, generation: GameGeneration) {
        let outcome = self.game.leave();
        assert!(matches!(outcome, AttachedNetworkOutcome::Ended { sent_leave: true }), "{}: {outcome:?}", self.case.name);
        w.send(Cmd::GameEnded { generation, confirmed_act: None });
        reply(w, "return", |r| if let Reply::GameReturned(_) = r { Some(()) } else { None });
        reply(w, "the next creation offer", |r| if let Reply::WarlockReady { .. } = r { Some(()) } else { None });
    }
}

fn bag_gem(s: &Snapshot, code: &str) -> Option<(String, [u8; 2])> {
    s.inventory.as_ref()?.items.iter().find_map(|i| match i.location {
        Location::Bag { column, row } if i.hover.base_code.as_deref().map(str::trim) == Some(code) => Some((i.label.clone(), [column, row])),
        _ => None,
    })
}

#[test]
#[ignore = "live: needs D2R_TCPIP_LIVE_SERVER and D2R_GAME; run alone with --exact"]
fn every_edition_banks_and_rejoins_on_the_warm_server() {
    let config = start();
    let config_mods = std::env::var_os("D2R_TCPIP_LIVE_MODS").is_some();
    let root = std::env::temp_dir().join(format!("edition-live-{}", std::process::id()));
    let dir = root.join("d2r-saves");
    std::fs::create_dir_all(&dir).unwrap();
    let w = Worker::tcpip(config, Saves::In(vec![dir.clone()]));
    let mut offer = reply(&w, "the creation offer", |r| if let Reply::WarlockReady { generation, profile } = r { Some((generation, profile)) } else { None });
    let only = std::env::var("D2R_TCPIP_LIVE_CASE").ok();
    for case in CASES.iter().filter(|c| only.as_deref().is_none_or(|n| n == c.name)) {
        crate::ruleset::set_rotw_available(case.edition == WARLOCK);
        let profile = offer.1.expect("creation is offered");
        let creation = if config_mods && case.edition == CLASSIC { EXPANSION } else { case.edition };
        w.send(Cmd::CreateWarlock { generation: offer.0, profile, name: case.name.into(), class: case.class, edition: creation });
        reply(&w, "create", |r| if let Reply::WarlockCreated { result, .. } = r { Some(result.unwrap()) } else { None });
        let hero = hero_path(&dir, case);
        let stash = dir.join(case.stash);
        endow(&hero, case);
        w.send(Cmd::BackToCharacters);
        assert!(!stash.exists());

        let (mut table, generation) = Table::sit(&w, case);
        let size = table.view("the personal stash", |s, _| s.stash.as_ref().map(|p| p.size));
        table.bank(BankAction::Gold { tab: Tab::Shared(0), amount: DEPOSIT as i32 });
        table.view("the banked gold", |s, b| (s.gold == Some(PURSE - DEPOSIT) && b.pages[0].gold_bank == Some(DEPOSIT)).then_some(()));
        let (label, [x, y]) = table.view("a gem", |s, _| bag_gem(s, "gcv"));
        let from = Slot { tab: Tab::Backpack, x, y };
        table.bank(BankAction::Move { from, to: Slot { tab: Tab::Shared(1), x: 3, y: 2 }, count: 0 });
        table.view("the banked item", |_, b| (b.pages[1].items.len() == 1 && b.pages[1].items[0].label == label).then_some(()));
        let [w_cells, h_cells] = size;
        let second = table.view("a second gem", |s, _| bag_gem(s, "gcw"));
        let corner = Slot { tab: Tab::Personal, x: w_cells - 1, y: h_cells - 1 };
        table.bank(BankAction::Move { from: Slot { tab: Tab::Backpack, x: second.1[0], y: second.1[1] }, to: corner, count: 0 });
        table.view("the last personal cell", |s, _| s.stash.as_ref().filter(|p| !p.items.is_empty()).map(drop));
        table.rise(&w, generation);

        let saved = save_of(&hero, case.edition);
        assert_eq!((saved.game_version(), saved.class(), gold_of(&saved)), (case.edition, case.class, PURSE - DEPOSIT), "{}", case.name);
        assert_eq!(saved.head.header.status & 4 != 0, case.hardcore);
        let bank = Stash::parse_native(&std::fs::read(&stash).unwrap(), open::native_tables_for_edition(case.edition).unwrap()).unwrap();
        assert_eq!((bank.pages[0].gold, bank.pages[1].items.len()), (DEPOSIT, 1), "{}", case.name);

        let (mut table, generation) = Table::sit(&w, case);
        table.view("the kept bank", |s, b| {
            (s.gold == Some(PURSE - DEPOSIT) && b.pages[0].gold_bank == Some(DEPOSIT) && b.pages[1].items.first().is_some_and(|i| i.label == label)).then_some(())
        });
        table.bank(BankAction::Gold { tab: Tab::Shared(0), amount: -(DEPOSIT as i32) });
        table.bank(BankAction::Move { from: Slot { tab: Tab::Shared(1), x: 3, y: 2 }, to: from, count: 0 });
        table.view("the withdrawn item and gold", |s, b| (s.gold == Some(PURSE) && b.pages[1].items.is_empty()).then_some(()));
        table.rise(&w, generation);
        let bank = Stash::parse_native(&std::fs::read(&stash).unwrap(), open::native_tables_for_edition(case.edition).unwrap()).unwrap();
        assert_eq!((bank.pages[0].gold, bank.pages[1].items.len(), gold_of(&save_of(&hero, case.edition))), (0, 0, PURSE), "{}", case.name);
        eprintln!("edition-live: {} edition {} hardcore {} passed, personal stash {size:?}", case.name, case.edition, case.hardcore);

        w.send(Cmd::BackToCharacters);
        offer = reply(&w, "the next creation offer", |r| if let Reply::WarlockReady { generation, profile } = r { Some((generation, profile)) } else { None });
    }
    drop(w);
    std::fs::remove_dir_all(&root).unwrap();
}
