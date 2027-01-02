//! Exercise the warm server state machine with a simulated `serve-control` protocol 1 peer.
//! Each command produces the events defined by the protocol.

use super::*;
use crate::realm_ui::tcpip::control::Event;
use serde_json::Value;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

/// How one simulated process behaves.
#[derive(Clone, Debug, Default)]
struct Script {
    ready_after: Duration,
    protocol: Option<u64>,
    data_error: bool,
    bind_error: bool,
    ignore_stop: bool,
    /// noise before ready: an unknown event and a line that is not JSON
    noise: bool,
}

#[derive(Default)]
struct Sim {
    tx: Option<mpsc::Sender<Output>>,
    ready: bool,
    pending: Vec<String>,
    hosting: Option<(String, u8)>,
    port: u16,
    exit: Option<i32>,
    eof: bool,
    /// every command line and stdin end, in order
    log: Vec<String>,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Sim>>, Script);

fn emit(sim: &mut Sim, v: Value) {
    if let Some(tx) = &sim.tx {
        let line = v.to_string();
        let _ = tx.send(match control::parse(&line) {
            Ok(e) => Output::Event(e),
            Err(e) => Output::Bad(line, e),
        });
    }
}

fn exit(sim: &mut Sim, code: i32) {
    sim.exit = Some(code);
    sim.tx = None;
}

impl Fake {
    fn lock(&self) -> std::sync::MutexGuard<'_, Sim> {
        self.0.lock().unwrap()
    }

    fn handle(&self, sim: &mut Sim, line: &str) {
        if !sim.ready {
            sim.pending.push(line.to_string());
            return;
        }
        let v: Value = serde_json::from_str(line).unwrap();
        let id = v["id"].clone();
        match v["cmd"].as_str().unwrap_or("") {
            "host" if sim.hosting.is_some() => emit(sim, serde_json::json!({"event":"error","id":id,"code":"busy","message":"a game is running"})),
            "host" if self.1.bind_error => emit(sim, serde_json::json!({"event":"error","id":id,"code":"bind","message":"127.0.0.1:4000: address in use"})),
            "host" => {
                sim.port += 1;
                let g = &v["game"];
                emit(sim, serde_json::json!({"event":"game","id":id,"name":g["name"],"difficulty":g["difficulty"],"hardcore":g["hardcore"],"classic":g["classic"]}));
                emit(sim, serde_json::json!({"event":"listening","id":id,"addr":format!("127.0.0.1:{}", sim.port),"extra":"ignored"}));
                sim.hosting = Some((id.as_str().unwrap().to_string(), v["seats"].as_u64().unwrap() as u8));
            }
            "stop-host" if self.1.ignore_stop => {}
            "stop-host" => match sim.hosting.take() {
                Some((host_id, _)) => emit(sim, serde_json::json!({"event":"host-ended","id":host_id,"reason":"stopped"})),
                None => emit(sim, serde_json::json!({"event":"error","id":id,"code":"idle","message":"no game"})),
            },
            "status" => emit(sim, serde_json::json!({"event":"status","id":id,"state":if sim.hosting.is_some() {"hosting"} else {"idle"},"addr":null,"players":[]})),
            "shutdown" => self.end(sim),
            "create-character" if v["name"] == "Bad" => emit(sim, serde_json::json!({"event":"error","id":id,"code":"create","message":"invalid new character name or class"})),
            "create-character" => {
                let edition = v["edition"].as_u64().and_then(|e| u8::try_from(e).ok()).unwrap();
                let save = [&[0xd2, v["class"].as_u64().unwrap() as u8, edition][..], v["name"].as_str().unwrap().as_bytes()].concat();
                let hex: String = save.iter().map(|b| format!("{b:02x}")).collect();
                emit(sim, serde_json::json!({"event":"created","id":id,"name":v["name"],"class":v["class"],"bytes":save.len(),"save":hex}));
            }
            "debug" => emit(sim, serde_json::json!({"event":"debug","id":id,"ok":true,"op":v["op"],"unit":{"id":5}})),
            "save" => emit(sim, serde_json::json!({"event":"saved","id":id,"ok":true,"unit":{"id":5}})),
            _ => emit(sim, serde_json::json!({"event":"error","id":id,"code":"bad-command","message":"unknown"})),
        }
    }

    fn end(&self, sim: &mut Sim) {
        if sim.exit.is_some() {
            return;
        }
        if let Some((host_id, _)) = sim.hosting.take() {
            emit(sim, serde_json::json!({"event":"host-ended","id":host_id,"reason":"stopped"}));
        }
        emit(sim, serde_json::json!({"event":"bye"}));
        exit(sim, 0);
    }

    /// The process reaches `ready` (or its data error) and works off the queued commands.
    fn become_ready(&self) {
        let mut sim = self.lock();
        if self.1.noise {
            emit(&mut sim, serde_json::json!({"event":"prepared","id":null,"ms":3}));
            if let Some(tx) = &sim.tx {
                let _ = tx.send(Output::Bad("loading tables".into(), ParseError::NotJson("x".into())));
                let _ = tx.send(Output::Log("INFO reading the tables".into()));
            }
        }
        if self.1.data_error {
            if let Some(tx) = &sim.tx {
                let _ = tx.send(Output::Log("error: the data folder has no .build.info".into()));
            }
            emit(&mut sim, serde_json::json!({"event":"error","id":null,"code":"data","message":"the data folder has no .build.info"}));
            exit(&mut sim, 1);
            return;
        }
        emit(&mut sim, serde_json::json!({"event":"ready","protocol":self.1.protocol.unwrap_or(1),"server":"00d5ff9d","data":"d2r","data_build":91636,"load_ms":812}));
        sim.ready = true;
        for line in std::mem::take(&mut sim.pending) {
            self.handle(&mut sim, &line);
        }
        if sim.eof {
            self.end(&mut sim);
        }
    }

    /// A player of the hosted game joins, saves and leaves; a one-seat game then ends by itself.
    fn play(&self, name: &str) {
        let mut sim = self.lock();
        let Some((id, seats)) = sim.hosting.clone() else { return };
        emit(&mut sim, serde_json::json!({"event":"player","kind":"joined","id":id,"seat":0,"name":name,"class":"paladin"}));
        emit(&mut sim, serde_json::json!({"event":"save","id":id,"name":name,"bytes":816,"reason":"checkpoint"}));
        emit(&mut sim, serde_json::json!({"event":"save","id":id,"name":name,"bytes":816,"reason":"leave"}));
        emit(&mut sim, serde_json::json!({"event":"player","kind":"left","id":id,"seat":0,"name":name,"cause":"left"}));
        if seats == 1 {
            sim.hosting = None;
            emit(&mut sim, serde_json::json!({"event":"host-ended","id":id,"reason":"last-player-left"}));
        }
    }

    fn crash(&self) {
        let mut sim = self.lock();
        exit(&mut sim, 101);
    }

    fn log(&self) -> Vec<String> {
        self.lock().log.clone()
    }

    fn cmds(&self) -> Vec<String> {
        self.log().iter().map(|l| serde_json::from_str::<Value>(l).map_or(l.clone(), |v| v["cmd"].as_str().unwrap_or("?").to_string())).collect()
    }
}

impl Process for Fake {
    fn send(&mut self, line: &str) -> io::Result<()> {
        let mut sim = self.lock();
        if sim.exit.is_some() || sim.eof {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        sim.log.push(line.to_string());
        let me = self.clone();
        me.handle(&mut sim, line);
        Ok(())
    }
    fn close_stdin(&mut self) {
        let mut sim = self.lock();
        sim.log.push("<eof>".into());
        sim.eof = true;
        if sim.ready {
            let me = self.clone();
            me.end(&mut sim);
        }
    }
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(self.lock().exit)
    }
    fn kill(&mut self) -> io::Result<()> {
        let mut sim = self.lock();
        sim.log.push("<kill>".into());
        exit(&mut sim, 1);
        Ok(())
    }
}

/// Launches simulated processes; each launch takes the next script (the last one repeats).
#[derive(Clone, Default)]
struct Launcher {
    scripts: Vec<Script>,
    launched: Arc<Mutex<Vec<Fake>>>,
    refuse: bool,
}

impl Launcher {
    fn new(scripts: Vec<Script>) -> Self {
        Self { scripts, ..Default::default() }
    }
    fn fake(&self, n: usize) -> Fake {
        self.launched.lock().unwrap()[n].clone()
    }
    fn count(&self) -> usize {
        self.launched.lock().unwrap().len()
    }
}

impl Launch for Launcher {
    type P = Fake;
    fn launch(&mut self) -> Result<(Fake, Receiver<Output>), String> {
        if self.refuse {
            return Err("./no-such-d2-server.exe: program not found".into());
        }
        let n = self.count();
        let script = self.scripts.get(n).or(self.scripts.last()).cloned().unwrap_or_default();
        let (tx, rx) = mpsc::channel();
        let fake = Fake(Arc::new(Mutex::new(Sim { tx: Some(tx), port: 50_000 + 100 * n as u16, ..Default::default() })), script.clone());
        self.launched.lock().unwrap().push(fake.clone());
        let ready = fake.clone();
        if script.ready_after.is_zero() {
            ready.become_ready();
        } else {
            std::thread::spawn(move || {
                std::thread::sleep(script.ready_after);
                ready.become_ready();
            });
        }
        Ok((fake, rx))
    }
}

const FAST: Timing = Timing {
    poll: Duration::from_millis(2),
    host_timeout: Duration::from_millis(300),
    respawn_delay: Duration::from_millis(20),
    respawn_budget: 2,
    respawn_window: Duration::from_secs(60),
    report_every: Duration::from_millis(20),
};
const QUICK: StopPlan = StopPlan { natural: Duration::from_millis(100), after_stop: Duration::from_millis(100) };

fn warm(launcher: &Launcher) -> Warm<Launcher> {
    let mut w = Warm::new(launcher.clone(), Duration::from_secs(2));
    w.timing = FAST;
    w
}

fn spec(name: &str, seats: u8) -> HostSpec {
    HostSpec { bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), seats, game: GameSpec { name: name.into(), difficulty: 1, hardcore: false, classic: false, edition: None, native_creator: None } }
}

fn quiet(_: Waiting) {}

#[test]
fn the_command_line_and_the_game_name() {
    use crate::mods::ServerModArgs;
    let config = ServerConfig { exe: "d2-server.exe".into(), data: "d2r".into(), data_dir: "C:/Games/D2R".into(), ready_timeout: Duration::from_secs(1), realm_proof_tls: HostProofTls::Disabled };
    assert_eq!(server_args(&config, crate::ruleset::d2r(), false, &ServerModArgs::None).unwrap().join(" "), "serve-control --data-dir C:/Games/D2R --data d2r");
    assert_eq!(game_name("A very long hero name"), "Averylongherona");
    assert_eq!(game_name(""), "TCPIP");
}

// Off Windows there is no installed-game folder to default to: the server refuses to start without one.
#[cfg(not(windows))]
#[test]
fn a_missing_game_data_folder_asks_for_d2r_game_or_the_flag() {
    use crate::mods::ServerModArgs;
    let config = ServerConfig { exe: "d2-server".into(), data: "d2r".into(), data_dir: PathBuf::new(), ready_timeout: Duration::from_secs(1), realm_proof_tls: HostProofTls::Disabled };
    let err = server_args(&config, crate::ruleset::d2r(), false, &ServerModArgs::None).unwrap_err();
    assert!(err.contains("D2R_GAME") && err.contains("--server-data-dir"), "{err}");
    let named = ServerConfig { data_dir: "/games/d2r".into(), ..config };
    assert!(server_args(&named, crate::ruleset::d2r(), false, &ServerModArgs::None).is_ok());
}

#[test]
fn d2r_host_switch_is_explicit_and_independent_of_the_data_source() {
    use crate::mods::ServerModArgs;
    let mut config = ServerConfig {
        exe: "d2-server.exe".into(),
        data: "d2r".into(),
        data_dir: "C:/Game Data".into(),
        ready_timeout: Duration::from_secs(1),
        realm_proof_tls: HostProofTls::Disabled,
    };
    let none = ServerModArgs::None;
    let classic = ["serve-control", "--data-dir", "C:/Game Data", "--data", "d2r"];
    assert_eq!(server_args(&config, false, false, &none).unwrap(), classic);
    assert_eq!(server_args(&config, true, false, &none).unwrap(), ["serve-control", "--data-dir", "C:/Game Data", "--data", "d2r", "--d2r"]);
    assert_eq!(server_args(&config, true, true, &none).unwrap(), ["serve-control", "--data-dir", "C:/Game Data", "--data", "d2r", "--d2r", "--shared-stash"]);
    assert!(server_args(&config, false, true, &none).is_err());
    config.data = "--shared-stash".into();
    assert!(server_args(&config, false, false, &none).is_err());
    config.data = "legacy".into();
    assert_eq!(server_args(&config, false, false, &none).unwrap(), ["serve-control", "--data-dir", "C:/Game Data", "--data", "legacy"]);
    assert!(server_args(&config, true, false, &none).is_err());
    config.data = "--d2r".into();
    assert!(server_args(&config, false, false, &none).is_err());
    config.data = "d2r".into();
    config.data_dir = "--shared-stash".into();
    assert!(server_args(&config, true, false, &none).is_err());
    config.data_dir = "--d2r".into();
    assert!(server_args(&config, false, false, &none).is_err());
}

#[test]
fn realm_proof_tls_passes_ephemeral_cert_and_key_and_fails_closed_on_error() {
    use crate::mods::ServerModArgs;
    let root = std::env::temp_dir().join(format!("d2r-server-args-tls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let files = Arc::new(crate::realm_proof::EphemeralHostCertFiles::generate_in(&root).unwrap());
    let cert_str = files.cert_path().display().to_string();
    let key_str = files.key_path().display().to_string();

    let config = ServerConfig {
        exe: "d2-server.exe".into(),
        data: "d2r".into(),
        data_dir: "C:/Game Data".into(),
        ready_timeout: Duration::from_secs(1),
        realm_proof_tls: HostProofTls::Ready(Arc::clone(&files)),
    };
    assert_eq!(
        server_args(&config, true, false, &ServerModArgs::None).unwrap(),
        [
            "serve-control",
            "--data-dir",
            "C:/Game Data",
            "--data",
            "d2r",
            "--d2r",
            "--realm-proof-cert",
            cert_str.as_str(),
            "--realm-proof-key",
            key_str.as_str(),
        ]
    );
    let failed = ServerConfig {
        realm_proof_tls: HostProofTls::Failed("disk full".into()),
        ..config
    };
    assert!(server_args(&failed, true, false, &ServerModArgs::None).is_err());
    drop(files);
    let _ = std::fs::remove_dir(&root);
}

#[test]
fn mod_flags_forward_to_embedded_server_only_when_configured() {
    use crate::mods::ServerModArgs;
    let config = ServerConfig {
        exe: "d2-server.exe".into(),
        data: "d2r".into(),
        data_dir: "C:/Game Data".into(),
        ready_timeout: Duration::from_secs(1),
        realm_proof_tls: HostProofTls::Disabled,
    };
    assert_eq!(
        server_args(&config, false, false, &ServerModArgs::None).unwrap(),
        ["serve-control", "--data-dir", "C:/Game Data", "--data", "d2r"]
    );
    assert_eq!(
        server_args(&config, false, false, &ServerModArgs::NoMods).unwrap(),
        ["serve-control", "--data-dir", "C:/Game Data", "--data", "d2r", "--no-mods"]
    );
    assert_eq!(
        server_args(&config, true, true, &ServerModArgs::ModsDir("C:/D2 Mods".into())).unwrap(),
        ["serve-control", "--data-dir", "C:/Game Data", "--data", "d2r", "--d2r", "--shared-stash", "--mods-dir", "C:/D2 Mods"]
    );
    assert!(server_args(&config, false, false, &ServerModArgs::ModsDir("".into())).is_err());
    assert!(server_args(&config, false, false, &ServerModArgs::ModsDir("--no-mods".into())).is_err());
}

#[test]
fn terror_choice_warm_host_sends_an_explicit_boolean_on_every_native_game() {
    let launcher = Launcher::new(vec![Script::default()]);
    let mut warm = warm(&launcher);
    for (seats, enabled) in [(8, true), (1, false), (8, false), (1, true)] {
        let mut game = spec("Hero", seats);
        game.game.native_creator = Some(control::NativeCreator { name: "Skaël".into(), terror_zones: enabled });
        let hosted = warm.host(&game, &mut quiet).unwrap();
        let log = launcher.fake(0).log();
        let command: Value = serde_json::from_str(log.last().unwrap()).unwrap();
        assert_eq!(command["game"]["terror_zones"].as_bool(), Some(enabled));
        assert_eq!(command["game"]["creator"], "Skaël");
        assert_eq!(command["game"]["name"], "Hero");
        assert_eq!(command["seats"], seats);
        assert_eq!(warm.stop_host(&hosted.id, StopPlan::PUBLIC), StopOutcome::Stopped("stopped".into()));
    }
    assert_eq!(launcher.count(), 1);
    assert_eq!(warm.shutdown(Duration::from_secs(1)), ShutdownOutcome::Bye(Some(0)));
}

#[test]
fn one_warm_process_hosts_stops_and_hosts_again_then_shuts_down() {
    let launcher = Launcher::new(vec![Script { noise: true, ..Default::default() }]);
    let mut w = warm(&launcher);
    assert_eq!(w.phase(), &Phase::Down(Down::NotStarted));
    w.start();
    w.tick();
    assert_eq!(w.phase(), &Phase::Idle, "ready (after an unknown event and a non-JSON line)");
    let ready = w.ready_info().unwrap();
    assert_eq!((ready.server.as_str(), ready.data.as_str(), ready.data_build, ready.load_ms), ("00d5ff9d", "d2r", Some(91636), 812));
    let mut seen = Vec::new();
    let first = w.host(&spec("Hero", 8), &mut |x| seen.push(x)).unwrap();
    assert_eq!(first, Hosted { id: "g1".into(), addr: "127.0.0.1:50001".into() });
    assert_eq!(seen, [Waiting::Hosting], "a ready server reports no load");
    assert_eq!(w.phase(), &Phase::Hosting { id: "g1".into(), addr: "127.0.0.1:50001".into() });
    assert_eq!(w.stop_host("g1", StopPlan::PUBLIC), StopOutcome::Stopped("stopped".into()));
    assert_eq!(w.phase(), &Phase::Idle);
    let second = w.host(&spec("Hero", 1), &mut quiet).unwrap();
    assert_eq!(second, Hosted { id: "g2".into(), addr: "127.0.0.1:50002".into() });
    assert_eq!(w.game().unwrap().listening.as_deref(), Some("127.0.0.1:50002"));
    // the client's end while a game runs: it ends in order, bye, exit 0
    assert_eq!(w.shutdown(Duration::from_secs(1)), ShutdownOutcome::Bye(Some(0)));
    assert_eq!(w.game().unwrap().ended.as_deref(), Some("stopped"));
    assert_eq!(w.phase(), &Phase::Down(Down::Shutdown));
    assert_eq!(launcher.count(), 1, "one process for the whole session");
    assert_eq!(launcher.fake(0).cmds(), ["host", "stop-host", "host", "shutdown", "<eof>"]);
    let host: Value = serde_json::from_str(&launcher.fake(0).log()[2]).unwrap();
    assert_eq!(host, serde_json::json!({"cmd":"host","id":"g2","listen":"127.0.0.1:0","seats":1,"game_seed":null,
        "game":{"name":"Hero","difficulty":"nightmare","hardcore":false,"classic":false}}));
    w.tick();
    assert_eq!(launcher.count(), 1, "a shut down server is not started again");
}

#[test]
fn a_host_during_the_load_waits_and_reports_it() {
    let launcher = Launcher::new(vec![Script { ready_after: Duration::from_millis(150), ..Default::default() }]);
    let mut w = warm(&launcher);
    w.start();
    assert_eq!(w.phase(), &Phase::Loading);
    let mut seen = Vec::new();
    let hosted = w.host(&spec("Hero", 1), &mut |x| seen.push(x)).unwrap();
    assert_eq!(hosted.id, "g1");
    assert!(matches!(seen.first(), Some(Waiting::Loading(_))), "{seen:?}");
    assert!(seen.iter().filter(|x| matches!(x, Waiting::Loading(_))).count() >= 2, "the load is reported while it lasts: {seen:?}");
    assert_eq!(seen.last(), Some(&Waiting::Hosting));
    assert_eq!(launcher.fake(0).cmds(), ["host"], "sent before ready: the server queued it");
}

#[test]
fn a_private_game_ends_by_itself_after_the_leave_save() {
    let launcher = Launcher::new(vec![Script::default()]);
    let mut w = warm(&launcher);
    w.start();
    let hosted = w.host(&spec("Hero", 1), &mut quiet).unwrap();
    let fake = launcher.fake(0);
    let player = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        fake.play("Hero");
    });
    assert_eq!(w.wait_departed(&hosted.id, "hero", Duration::from_secs(1)), Departure::Left("left".into()));
    player.join().unwrap();
    let game = w.game().unwrap().clone();
    assert_eq!(game.saves_of("Hero"), 2);
    assert_eq!(game.saves.last(), Some(&("Hero".to_string(), 816, "leave".to_string())));
    assert_eq!(game.joined, ["Hero"]);
    assert_eq!(w.stop_host(&hosted.id, QUICK), StopOutcome::Ended("last-player-left".into()));
    assert_eq!(launcher.fake(0).cmds(), ["host"], "no stop-host for a game that ended by itself");
    assert_eq!(w.phase(), &Phase::Idle);
    // a public game: the player's leave does not end it; stop-host does
    let public = w.host(&spec("Hero", 8), &mut quiet).unwrap();
    launcher.fake(0).play("Hero");
    assert_eq!(w.wait_departed(&public.id, "Hero", Duration::from_secs(1)), Departure::Left("left".into()));
    assert_eq!(w.stop_host(&public.id, StopPlan::PUBLIC), StopOutcome::Stopped("stopped".into()));
    // a departure that never comes: the timeout
    let silent = w.host(&spec("Hero", 8), &mut quiet).unwrap();
    assert_eq!(w.wait_departed(&silent.id, "Hero", Duration::from_millis(30)), Departure::Timeout);
}

#[test]
fn refusals_and_failures_have_messages() {
    // bind: the error of the host's id
    let launcher = Launcher::new(vec![Script { bind_error: true, ..Default::default() }]);
    let mut w = warm(&launcher);
    w.start();
    let e = w.host(&spec("Hero", 8), &mut quiet).unwrap_err();
    assert_eq!(e, HostFailure::Refused { code: "bind".into(), message: "127.0.0.1:4000: address in use".into() });
    assert_eq!(e.message(), "The game server cannot use that address: 127.0.0.1:4000: address in use");
    assert_eq!(w.phase(), &Phase::Idle, "the process stays warm");
    // data: exit 1, no respawn by itself, a click tries again
    let launcher = Launcher::new(vec![Script { data_error: true, ..Default::default() }]);
    let mut w = warm(&launcher);
    w.start();
    w.tick();
    assert_eq!(w.phase(), &Phase::Down(Down::Data("the data folder has no .build.info".into())));
    std::thread::sleep(Duration::from_millis(40));
    w.tick();
    assert_eq!(launcher.count(), 1, "a data error is not retried by itself");
    let e = w.host(&spec("Hero", 1), &mut quiet).unwrap_err();
    assert_eq!(e.message(), "The game server cannot read the game data: the data folder has no .build.info");
    assert_eq!(launcher.count(), 2, "the click started it again");
    // another protocol: refused and shut down
    let launcher = Launcher::new(vec![Script { protocol: Some(2), ..Default::default() }]);
    let mut w = warm(&launcher);
    w.start();
    w.tick();
    assert_eq!(w.phase(), &Phase::Down(Down::Protocol(2)));
    assert_eq!(launcher.fake(0).cmds(), ["shutdown", "<eof>"]);
    assert!(w.host(&spec("Hero", 1), &mut quiet).unwrap_err().message().contains("control protocol 2"));
    // no binary
    let mut launcher = Launcher::new(vec![]);
    launcher.refuse = true;
    let mut w = warm(&launcher);
    w.start();
    assert!(matches!(w.phase(), Phase::Down(Down::Spawn(_))));
    assert_eq!(w.host(&spec("Hero", 1), &mut quiet).unwrap_err().message(), "The game server did not start: ./no-such-d2-server.exe: program not found");
    // a crash: its status and last log line
    let e = HostFailure::Down { down: Down::Exited(Some(101)), errors: vec!["thread 'main' panicked".into(), "".into()] };
    assert_eq!(e.message(), "The game server ended with status 101: thread 'main' panicked");
    assert_eq!(HostFailure::Timeout { loading: true, after: Duration::from_secs(120) }.message(), "The game server was still loading its data after 120 s");
}

#[test]
fn a_crash_is_started_again_within_a_budget_and_a_click_always_starts_it() {
    let launcher = Launcher::new(vec![Script::default()]);
    let mut w = warm(&launcher);
    w.start();
    w.tick();
    assert_eq!(w.phase(), &Phase::Idle);
    for round in 1..=FAST.respawn_budget {
        launcher.fake(round - 1).crash();
        w.tick();
        assert_eq!(w.phase(), &Phase::Down(Down::Exited(Some(101))));
        assert_eq!(launcher.count(), round, "not at once: after the delay");
        std::thread::sleep(FAST.respawn_delay + Duration::from_millis(10));
        w.tick();
        assert_eq!(launcher.count(), round + 1);
        w.tick();
        assert_eq!(w.phase(), &Phase::Idle);
    }
    launcher.fake(FAST.respawn_budget).crash();
    w.tick();
    std::thread::sleep(FAST.respawn_delay + Duration::from_millis(10));
    w.tick();
    assert_eq!(launcher.count(), FAST.respawn_budget + 1, "the budget is spent");
    let hosted = w.host(&spec("Hero", 1), &mut quiet).unwrap();
    assert_eq!(launcher.count(), FAST.respawn_budget + 2, "a click starts it anyway");
    assert_eq!(hosted.id, "g1");
    // a crash during a game: the game is gone
    launcher.fake(FAST.respawn_budget + 1).crash();
    assert_eq!(w.stop_host(&hosted.id, QUICK), StopOutcome::Gone);
    assert_eq!(w.wait_departed(&hosted.id, "Hero", Duration::from_millis(20)), Departure::Gone);
}

#[test]
fn a_stuck_stop_is_killed_and_the_next_host_starts_a_new_process() {
    let launcher = Launcher::new(vec![Script { ignore_stop: true, ..Default::default() }, Script::default()]);
    let mut w = warm(&launcher);
    w.start();
    let hosted = w.host(&spec("Hero", 8), &mut quiet).unwrap();
    assert_eq!(w.stop_host(&hosted.id, QUICK), StopOutcome::Killed);
    assert_eq!(launcher.fake(0).cmds(), ["host", "stop-host", "<kill>"]);
    assert_eq!(w.phase(), &Phase::Down(Down::Killed));
    let again = w.host(&spec("Hero", 8), &mut quiet).unwrap();
    assert_eq!((again.id.as_str(), launcher.count()), ("g2", 2));
    // a second host while one runs is the server's busy; the client stops the old game first
    let third = w.host(&spec("Hero", 8), &mut quiet).unwrap();
    assert_eq!(third.id, "g3");
    assert_eq!(launcher.fake(1).cmds(), ["host", "stop-host", "host"]);
    // no end by itself within the plan's wait: stop-host
    assert_eq!(w.stop_host("g3", QUICK), StopOutcome::Stopped("stopped".into()));
    assert_eq!(w.stop_host("g3", QUICK), StopOutcome::Ended("stopped".into()), "a second stop of an ended game sends nothing");
    assert_eq!(launcher.fake(1).cmds(), ["host", "stop-host", "host", "stop-host"]);
    drop(w);
    assert_eq!(launcher.fake(1).cmds().last().map(String::as_str), Some("<eof>"), "the drop shuts the server down");
}

#[test]
fn a_host_that_never_listens_times_out_and_its_late_game_is_stopped() {
    let launcher = Launcher::new(vec![Script { ready_after: Duration::from_millis(400), ..Default::default() }]);
    let mut w = warm(&launcher);
    w.start();
    let mut short = w;
    short.ready_timeout = Duration::from_millis(50);
    let e = short.host(&spec("Hero", 1), &mut quiet).unwrap_err();
    assert!(matches!(e, HostFailure::Timeout { loading: true, .. }), "{e:?}");
    // Retry while the first host and its cancellation are both queued. Its late
    // listening event must not send another stop that would cancel the retry.
    short.ready_timeout = Duration::from_secs(2);
    let next = short.host(&spec("Again", 1), &mut quiet).unwrap();
    short.tick();
    assert_eq!(next.id, "g2");
    assert_eq!(short.stop_host("g1", QUICK), StopOutcome::Gone);
    assert!(matches!(short.phase(), Phase::Hosting { id, .. } if id == "g2"));
    assert_eq!(launcher.fake(0).cmds(), ["host", "stop-host", "host"]);
    assert_eq!(short.stop_host("g2", QUICK), StopOutcome::Stopped("stopped".into()));
}

#[test]
fn status_events_and_unknown_events_pass_through() {
    let launcher = Launcher::new(vec![Script::default()]);
    let mut w = warm(&launcher);
    w.start();
    w.send(&Command::Status { id: "s1".into() }).unwrap();
    let mut got = None;
    for _ in 0..10 {
        if let Some(e @ Event::Status { .. }) = w.pump(Duration::from_millis(5)) {
            got = Some(e);
            break;
        }
    }
    assert_eq!(got, Some(Event::Status { id: Some("s1".into()), state: "idle".into(), addr: None, players: vec![] }));
}

#[test]
fn a_change_of_the_mods_replaces_the_server() {
    let launcher = Launcher::new(vec![Script::default(), Script::default()]);
    let mut w = warm(&launcher);
    w.use_mods(vec!["devtools"], Duration::from_secs(5));
    assert_eq!(w.phase(), &Phase::Down(Down::NotStarted), "setting them starts nothing");
    w.start();
    w.tick();
    w.use_mods(vec!["devtools"], Duration::from_secs(5));
    assert_eq!(launcher.count(), 1);
    w.use_mods(Vec::new(), Duration::from_secs(5));
    w.tick();
    assert_eq!((launcher.count(), w.phase()), (2, &Phase::Idle));
}

#[test]
fn other_commands_go_out_as_they_are_and_their_events_are_kept() {
    // commands the server gets later need no state machine change
    let launcher = Launcher::new(vec![Script::default()]);
    let mut w = warm(&launcher);
    w.start();
    w.tick();
    assert_eq!(w.phase(), &Phase::Idle);
    let save = w.command(serde_json::json!({"cmd":"save","name":"Mira"})).unwrap();
    let frob = w.command(serde_json::json!({"cmd":"frob","id":"x1"})).unwrap();
    assert_eq!(frob, "x1", "an own id is kept");
    assert!(w.command(serde_json::json!(["save"])).is_err() && w.command(serde_json::json!({"name":"Mira"})).is_err());
    w.tick();
    let sent = launcher.fake(0).lock().log.clone();
    let line = sent.iter().find(|l| l.contains("Mira")).expect("sent");
    assert_eq!(serde_json::from_str::<Value>(line).unwrap(), serde_json::json!({"cmd":"save","id":save,"name":"Mira"}));
    let replies = w.replies(&save);
    assert_eq!(replies.len(), 1, "{replies:?}");
    let Event::Other { event, fields, .. } = &replies[0] else { panic!("{replies:?}") };
    assert_eq!((event.as_str(), &fields["ok"], &fields["unit"]["id"]), ("saved", &Value::Bool(true), &serde_json::json!(5)));
    assert!(w.replies(&save).is_empty(), "taken once");
    assert!(matches!(w.replies("x1").as_slice(), [Event::Error { code, .. }] if code == "bad-command"));
    assert_eq!(w.phase(), &Phase::Idle, "the state machine is untouched");
    let game = w.host(&spec("Hero", 1), &mut quiet).expect("hosts after other commands");
    assert_eq!(game.id, "g2", "one id counter for both kinds");
}

#[test]
fn a_character_is_created_by_the_warm_server_once_it_is_ready() {
    // The command waits for `ready` on the server, and the answer is the starter save.
    let launcher = Launcher::new(vec![Script { ready_after: Duration::from_millis(30), ..Default::default() }]);
    let mut w = warm(&launcher);
    w.start();
    assert_eq!(w.create_character("Hero", 7, 3, Duration::from_secs(2)), Ok(vec![0xd2, 7, 3, b'H', b'e', b'r', b'o']));
    let sent = launcher.fake(0).cmds();
    assert_eq!(sent, ["create-character"]);
    let line = launcher.fake(0).log().remove(0);
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        (&v["name"], &v["class"], &v["edition"], &v["hardcore"], &v["ladder"]),
        (&"Hero".into(), &7.into(), &3.into(), &false.into(), &false.into())
    );
    assert_eq!(w.phase(), &Phase::Idle, "creating needs no game");
}

#[test]
fn a_refused_creation_reports_the_servers_message_and_a_down_server_is_started_again() {
    let launcher = Launcher::new(vec![Script::default()]);
    let mut w = warm(&launcher);
    assert!(matches!(w.phase(), Phase::Down(Down::NotStarted)));
    assert_eq!(w.create_character("Bad", 1, 2, Duration::from_secs(2)), Err("invalid new character name or class".into()));
    assert_eq!(launcher.count(), 1, "started by the request");
    launcher.fake(0).crash();
    w.tick();
    let again = w.create_character("Hero", 0, 1, Duration::from_secs(2)).unwrap();
    assert_eq!(again[..3], [0xd2, 0, 1]);
    assert_eq!(launcher.count(), 2);
}

#[test]
fn a_creation_that_gets_no_answer_times_out_and_a_failed_start_is_reported() {
    let launcher = Launcher::new(vec![Script { ready_after: Duration::from_secs(30), ..Default::default() }]);
    let mut w = warm(&launcher);
    w.start();
    let error = w.create_character("Hero", 7, 3, Duration::from_millis(60)).unwrap_err();
    assert_eq!(error, "The game server did not answer in time.");
    let refused = Launcher { refuse: true, ..Launcher::default() };
    let error = warm(&refused).create_character("Hero", 7, 3, Duration::from_millis(60)).unwrap_err();
    assert!(error.starts_with("The game server is not running (Spawn("), "{error}");
}

#[test]
fn create_character_serializes_editions_and_enforces_rotw_gating() {
    use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};

    struct RotwOverrideGuard;
    impl Drop for RotwOverrideGuard {
        fn drop(&mut self) {
            crate::ruleset::override_rotw_for_thread(None);
        }
    }

    let _guard = RotwOverrideGuard;
    crate::ruleset::override_rotw_for_thread(Some(true));
    let launcher = Launcher::new(vec![Script::default()]);
    let mut w = warm(&launcher);
    for (name, class, edition) in [
        ("Barb", 4u8, CLASSIC),
        ("Sin", 6, EXPANSION),
        ("Sorc", 1, WARLOCK),
        ("Lock", 7, WARLOCK),
    ] {
        let mut expected = vec![0xd2, class, edition];
        expected.extend_from_slice(name.as_bytes());
        assert_eq!(w.create_character(name, class, edition, Duration::from_secs(2)), Ok(expected));
        let line = launcher.fake(0).log().pop().unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            (&v["cmd"], &v["name"], &v["class"], &v["edition"], &v["hardcore"], &v["ladder"]),
            (&"create-character".into(), &name.into(), &class.into(), &edition.into(), &false.into(), &false.into())
        );
    }

    crate::ruleset::override_rotw_for_thread(Some(false));
    let gated_launcher = Launcher::new(vec![Script::default()]);
    let mut gated = warm(&gated_launcher);
    assert_eq!(gated.create_character("Lock", 7, WARLOCK, Duration::from_secs(2)), Err(crate::ruleset::ROTW_UNAVAILABLE.into()));
    assert_eq!(gated.create_character("Sorc", 1, WARLOCK, Duration::from_secs(2)), Err(crate::ruleset::ROTW_UNAVAILABLE.into()));
    assert!(gated.create_character("Lock", 7, EXPANSION, Duration::from_secs(2)).is_err());
    assert!(gated.create_character("Lock", 7, CLASSIC, Duration::from_secs(2)).is_err());
    assert!(gated.create_character("Druid", 5, CLASSIC, Duration::from_secs(2)).is_err());
    assert!(gated.create_character("Zero", 0, 0, Duration::from_secs(2)).is_err());
    assert!(gated.create_character("Four", 0, 4, Duration::from_secs(2)).is_err());
    assert_eq!(gated_launcher.count(), 0, "refused requests must not launch the warm server");

    for (name, class, edition) in [("Barb", 4u8, CLASSIC), ("Sin", 6, EXPANSION)] {
        let mut expected = vec![0xd2, class, edition];
        expected.extend_from_slice(name.as_bytes());
        assert_eq!(gated.create_character(name, class, edition, Duration::from_secs(2)), Ok(expected));
        let line = gated_launcher.fake(0).log().pop().unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!((&v["name"], &v["class"], &v["edition"]), (&name.into(), &class.into(), &edition.into()));
    }
    assert_eq!(gated_launcher.count(), 1);
}
