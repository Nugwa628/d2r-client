use super::*;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use d2r_ui::assets::Assets;
use d2r_ui::frontend::chat;
use d2r_ui::frontend::game_chat::GameLine;
use d2r_ui::jsonc::{Profile, parse};

use crate::presentation::chat_window::ChatWindow;
use crate::realm_link::{RealmLink, ToGame, ToRealm};
use crate::wire::chat_input::{self, ChatLine as ParsedInput, ClientCommand};

const REALM_NAME: &str = "GlobalChatE2E";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const EVENT_TIMEOUT: Duration = Duration::from_secs(10);
const SILENCE_WINDOW: Duration = Duration::from_millis(350);

const ORANGE: [f32; 4] = [1.0, 165.0 / 255.0, 0.0, 1.0];
const GOLD: [f32; 4] = [1.0, 204.0 / 255.0, 102.0 / 255.0, 1.0];
const CREAM: [f32; 4] = [1.0, 232.0 / 255.0, 192.0 / 255.0, 1.0];

struct GatewayProcess {
    child: Child,
    temp_dir: PathBuf,
    bncs: SocketAddr,
    mcp: SocketAddr,
}

impl GatewayProcess {
    fn spawn() -> Self {
        let bin = env::var_os("D2_GATEWAY_BIN")
            .filter(|v| !v.is_empty())
            .expect("set D2_GATEWAY_BIN to the built d2-gateway executable");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let temp_dir = env::temp_dir().join(format!(
            "d2-gateway-global-chat-e2e-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&temp_dir).expect("create temp dir for d2-gateway");
        let db_path = temp_dir.join("gateway.redb");

        let mut child = Command::new(&bin)
            .arg("--database")
            .arg(&db_path)
            .args([
                "--store-bind",
                "127.0.0.1:0",
                "--bind",
                "127.0.0.1:0",
                "--mcp-bind",
                "127.0.0.1:0",
                "--realm",
                REALM_NAME,
                "--exit-after",
                "120",
                "--exit-on-input-end",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("failed to spawn d2-gateway at {bin:?}: {e}"));

        let stderr = child.stderr.take().expect("gateway stderr");
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("[d2-gateway stderr] {line}");
            }
        });

        let [bncs, mcp] = read_listeners(
            child.stdout.take().expect("gateway stdout"),
            "gateway listening ",
        );
        Self { child, temp_dir, bncs, mcp }
    }
}

impl Drop for GatewayProcess {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut exited = false;
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                exited = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if !exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = fs::remove_dir_all(&self.temp_dir);
    }
}

fn read_listeners(pipe: impl Read + Send + 'static, prefix: &'static str) -> [SocketAddr; 2] {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix(prefix) {
                let _ = tx.send(rest.to_owned());
            } else {
                eprintln!("[d2-gateway stdout] {line}");
            }
        }
    });
    let line = rx
        .recv_timeout(STARTUP_TIMEOUT)
        .unwrap_or_else(|e| panic!("timed out waiting for {prefix:?}: {e}"));
    let mut parts = line.split_whitespace();
    let addrs = std::array::from_fn(|_| {
        let addr: SocketAddr = parts.next().expect("listener address").parse().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(addr.port(), 0);
        addr
    });
    assert!(parts.next().is_none(), "unexpected gateway listening output: {line}");
    addrs
}

fn synthetic_assets() -> Assets {
    let profile = Profile::from_value(
        parse(r#"{ "FontColorLightBlue": { "r": 100, "g": 180, "b": 255, "a": 255 } }"#).unwrap(),
    );
    Assets::synthetic(profile, Vec::new(), HashMap::new())
}

fn expected_global_runs(sender: &str, msg: &str) -> Vec<(String, [f32; 4])> {
    vec![
        ("[Global] ".to_owned(), ORANGE),
        (format!("{sender}: "), GOLD),
        (msg.to_owned(), CREAM),
    ]
}

fn expected_global_chat_line(sender: &str, msg: &str) -> ChatLine {
    ChatLine::Broadcast(format!("|c00FFA500[Global] |c00FFCC66{sender}: |c00FFE8C0{msg}"))
}

struct LiveClient {
    label: &'static str,
    realm: Realm,
    _cmd_tx: Sender<Cmd>,
    cmd_rx: Receiver<Cmd>,
    reply_tx: Sender<Reply>,
    reply_rx: Receiver<Reply>,
    later: Vec<Cmd>,
    in_game: Option<(RealmLink, ChatWindow)>,
    seen_history: usize,
}

impl LiveClient {
    fn connect_and_create(bncs: SocketAddr, label: &'static str, account: &str, hero: &str) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let mut later = Vec::new();
        let mut realm = Realm::connect(
            &bncs.to_string(),
            account,
            "e2e-fixture-secret".into(),
            true,
            ClassicAuth::default(),
            &cmd_rx,
            &reply_tx,
        )
        .unwrap_or_else(|e| panic!("{label}: Realm::connect failed: {e}"));
        let initial = realm.characters().expect("initial character list");
        realm.send(&reply_tx, initial);

        let create = NewCharacter {
            name: hero.into(),
            class: 3,
            hardcore: false,
            ladder: false,
            expansion: true,
            rotw: false,
        };
        let created = realm
            .handle(Cmd::CreateCharacter(create), &cmd_rx, &reply_tx, &mut later)
            .unwrap_or_else(|e| panic!("{label}: CreateCharacter({hero}) failed: {e}"));
        if let Some(reply) = created {
            realm.send(&reply_tx, reply);
        }
        let _ = reply_rx.try_iter().count();
        Self {
            label,
            realm,
            _cmd_tx: cmd_tx,
            cmd_rx,
            reply_tx,
            reply_rx,
            later,
            in_game: None,
            seen_history: 0,
        }
    }

    fn enter_lobby(&mut self, hero: &str) {
        assert!(
            self.realm
                .handle(
                    Cmd::ChooseCharacter(hero.into()),
                    &self.cmd_rx,
                    &self.reply_tx,
                    &mut self.later,
                )
                .unwrap_or_else(|e| panic!("{}: ChooseCharacter({hero}) failed: {e}", self.label))
                .is_none()
        );
        self.realm.pending_events(&self.reply_tx);
        let _ = self.reply_rx.try_iter().count();
        assert_eq!(self.realm.bncs.state(), BncsState::InChat);
    }

    fn transition_lobby_to_game(&mut self, game: &str, assets: &Assets) {
        self.realm.leave_chat().expect("leave_chat before NotifyJoin");
        self.realm.bncs.notify_join(game, "").expect("notify_join");
        assert_ne!(self.realm.bncs.state(), BncsState::InChat);
        self.attach_in_game(assets);
    }

    fn enter_private_game_without_lobby(&mut self, hero: &str, game: &str, assets: &Assets) {
        // PlayPrivate logs onto MCP and sends SID_NOTIFYJOIN without ever entering BNCS chat.
        self.realm
            .mcp_mut()
            .expect("mcp session")
            .char_logon(hero)
            .unwrap_or_else(|e| panic!("{}: char_logon({hero}) failed: {e}", self.label));
        self.realm.chosen = Some((hero.into(), 3));
        self.realm.bncs.notify_join(game, "").expect("notify_join");
        assert_ne!(self.realm.bncs.state(), BncsState::InChat);
        self.attach_in_game(assets);
    }

    fn attach_in_game(&mut self, assets: &Assets) {
        let (realm_link, game_link) = RealmLink::local_pair();
        let window = ChatWindow::with_link(assets, game_link);
        assert!(window.is_linked());
        self.in_game = Some((realm_link, window));
        self.seen_history = 0;
    }

    fn send_in_game_typed(&mut self, typed: &str) {
        let parsed = chat_input::parse_line(typed, |_| false)
            .unwrap_or_else(|e| panic!("{}: parse_line({typed:?}) failed: {e:?}", self.label));
        let cmd = match parsed {
            ParsedInput::Realm(cmd) => cmd,
            other => panic!(
                "{}: expected ChatLine::Realm for {typed:?}, got {other:?} (must never route to local D2GS Say)",
                self.label
            ),
        };
        let (realm_link, window) = self.in_game.as_mut().expect("in-game link");
        window.realm_command(cmd);
        let forwarded: Vec<ToRealm> = realm_link.requests.try_iter().collect();
        assert_eq!(forwarded.len(), 1, "{}: expected 1 ToRealm request", self.label);
        match &forwarded[0] {
            ToRealm::Chat(text) => {
                assert!(
                    self.realm
                        .handle(
                            Cmd::Chat(text.clone()),
                            &self.cmd_rx,
                            &self.reply_tx,
                            &mut self.later,
                        )
                        .unwrap_or_else(|e| panic!("{}: Cmd::Chat({text:?}) failed: {e}", self.label))
                        .is_none()
                );
                self.realm.pending_events(&self.reply_tx);
            }
            other => panic!("{}: unexpected ToRealm message: {other:?}", self.label),
        }
    }

    fn send_lobby_chat(&mut self, text: &str) {
        assert!(self.in_game.is_none(), "{}: expected lobby client", self.label);
        assert!(
            self.realm
                .handle(
                    Cmd::Chat(text.into()),
                    &self.cmd_rx,
                    &self.reply_tx,
                    &mut self.later,
                )
                .unwrap_or_else(|e| panic!("{}: lobby Cmd::Chat({text:?}) failed: {e}", self.label))
                .is_none()
        );
        self.realm.pending_events(&self.reply_tx);
    }

    fn pump_once(&mut self) -> Vec<ChatLine> {
        self.realm
            .idle_pump()
            .unwrap_or_else(|e| panic!("{}: idle_pump failed: {e}", self.label));
        self.realm.pending_events(&self.reply_tx);
        let mut out = Vec::new();
        for reply in self.reply_rx.try_iter() {
            if let Reply::Chat(lines) = reply {
                out.extend(lines);
            }
        }
        out
    }

    fn recv_in_game_line(&mut self, assets: &Assets) -> (ChatLine, GameLine) {
        let deadline = Instant::now() + EVENT_TIMEOUT;
        loop {
            let mut lines = self.pump_once();
            if !lines.is_empty() {
                assert_eq!(lines.len(), 1, "{}: unexpected extra lines: {lines:?}", self.label);
                let raw = lines.remove(0);
                let (realm_link, window) = self.in_game.as_mut().expect("in-game client");
                realm_link.send(&ToGame::Chat(vec![raw.clone()]));
                window.update(assets, &[]);
                let history = window.history();
                assert_eq!(
                    history.len(),
                    self.seen_history + 1,
                    "{}: ChatWindow did not append rendered line",
                    self.label
                );
                let rendered = history[self.seen_history].1.clone();
                self.seen_history = history.len();
                return (raw, rendered);
            }
            assert!(
                Instant::now() < deadline,
                "{}: timed out waiting for in-game chat event",
                self.label
            );
        }
    }

    fn recv_lobby_line(&mut self) -> ChatLine {
        let deadline = Instant::now() + EVENT_TIMEOUT;
        loop {
            let mut lines = self.pump_once();
            if !lines.is_empty() {
                assert_eq!(lines.len(), 1, "{}: unexpected extra lobby lines: {lines:?}", self.label);
                return lines.remove(0);
            }
            assert!(
                Instant::now() < deadline,
                "{}: timed out waiting for lobby chat event",
                self.label
            );
        }
    }

    fn assert_no_chat_for(&mut self, duration: Duration, context: &str) {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            let lines = self.pump_once();
            assert!(
                lines.is_empty(),
                "{}: expected silence ({context}), but received {lines:?}",
                self.label
            );
        }
    }
}

fn assert_global_rendered(
    label: &str,
    raw: &ChatLine,
    rendered: &GameLine,
    sender: &str,
    msg: &str,
) {
    assert_eq!(
        *raw,
        expected_global_chat_line(sender, msg),
        "{label}: raw ChatLine mismatch"
    );
    assert_eq!(rendered.channel, None, "{label}: global chat must have channel=None");
    assert_eq!(
        rendered.runs,
        expected_global_runs(sender, msg),
        "{label}: ChatWindow RGB runs mismatch"
    );
}

#[test]
#[ignore = "requires D2_GATEWAY_BIN pointing to a built d2-gateway binary"]
fn live_gateway_global_chat_e2e() {
    let gateway = GatewayProcess::spawn();
    let assets = synthetic_assets();
    println!(
        "[E2E] Live d2-gateway listening: bncs={} mcp={} realm={REALM_NAME}",
        gateway.bncs, gateway.mcp
    );

    let mut player_a = LiveClient::connect_and_create(gateway.bncs, "PlayerA", "e2e_alice", "HeroA");
    player_a.enter_lobby("HeroA");
    player_a.transition_lobby_to_game("GameA", &assets);
    println!("[E2E] Player A (HeroA) connected, entered Lobby, then moved in-game (GameA)");

    let mut player_b = LiveClient::connect_and_create(gateway.bncs, "PlayerB", "e2e_bob", "HeroB");
    player_b.enter_private_game_without_lobby("HeroB", "GameB", &assets);
    println!("[E2E] Player B (HeroB) connected, PlayPrivate-style in-game (GameB, no EnterChat)");

    let mut player_c = LiveClient::connect_and_create(gateway.bncs, "PlayerC", "e2e_carol", "HeroC");
    player_c.enter_lobby("HeroC");
    println!("[E2E] Player C (HeroC) connected and entered Lobby");

    // 1. Default ON across Game A, Game B (PlayPrivate), and Lobby.
    println!("[E2E] --- Phase 1: Default ON cross-game & lobby broadcasts ---");
    player_a.send_in_game_typed("/g Hello from Game A");
    let (raw_a, win_a) = player_a.recv_in_game_line(&assets);
    let (raw_b, win_b) = player_b.recv_in_game_line(&assets);
    let raw_c = player_c.recv_lobby_line();
    assert_global_rendered("PlayerA", &raw_a, &win_a, "HeroA", "Hello from Game A");
    assert_global_rendered("PlayerB", &raw_b, &win_b, "HeroA", "Hello from Game A");
    assert_eq!(raw_c, expected_global_chat_line("HeroA", "Hello from Game A"));
    assert_eq!(
        chat::runs(&assets, &raw_c, [1.0; 4]),
        expected_global_runs("HeroA", "Hello from Game A")
    );
    println!("[E2E] PlayerA '/g Hello from Game A' -> received by A, B (ChatWindow RGB verified), and C (Lobby)");

    player_b.send_in_game_typed("/global Hello from Game B");
    let (raw_a, win_a) = player_a.recv_in_game_line(&assets);
    let (raw_b, win_b) = player_b.recv_in_game_line(&assets);
    let raw_c = player_c.recv_lobby_line();
    assert_global_rendered("PlayerA", &raw_a, &win_a, "HeroB", "Hello from Game B");
    assert_global_rendered("PlayerB", &raw_b, &win_b, "HeroB", "Hello from Game B");
    assert_eq!(raw_c, expected_global_chat_line("HeroB", "Hello from Game B"));
    assert_eq!(
        chat::runs(&assets, &raw_c, [1.0; 4]),
        expected_global_runs("HeroB", "Hello from Game B")
    );
    println!("[E2E] PlayerB '/global Hello from Game B' -> received by A, B (ChatWindow RGB verified), and C (Lobby)");

    player_c.send_lobby_chat("/all Hello from Lobby");
    let (raw_a, win_a) = player_a.recv_in_game_line(&assets);
    let (raw_b, win_b) = player_b.recv_in_game_line(&assets);
    let raw_c = player_c.recv_lobby_line();
    assert_global_rendered("PlayerA", &raw_a, &win_a, "HeroC", "Hello from Lobby");
    assert_global_rendered("PlayerB", &raw_b, &win_b, "HeroC", "Hello from Lobby");
    assert_eq!(raw_c, expected_global_chat_line("HeroC", "Hello from Lobby"));
    assert_eq!(
        chat::runs(&assets, &raw_c, [1.0; 4]),
        expected_global_runs("HeroC", "Hello from Lobby")
    );
    println!("[E2E] PlayerC '/all Hello from Lobby' -> received by A, B (ChatWindow RGB verified), and C (Lobby)");

    // 2. Toggle off / muted silence / muted send refusal / toggle on / resume.
    println!("[E2E] --- Phase 2: /global off & /global on toggle semantics ---");
    player_b.send_in_game_typed("/global off");
    let (raw_b, win_b) = player_b.recv_in_game_line(&assets);
    assert_eq!(raw_b, ChatLine::Info("Global chat muted.".into()));
    assert_eq!(win_b.runs.iter().map(|(t, _)| t.as_str()).collect::<String>(), "Global chat muted.");
    println!("[E2E] PlayerB '/global off' -> Info('Global chat muted.')");

    player_a.send_in_game_typed("/g Muted check");
    let (raw_a, win_a) = player_a.recv_in_game_line(&assets);
    let raw_c = player_c.recv_lobby_line();
    assert_global_rendered("PlayerA", &raw_a, &win_a, "HeroA", "Muted check");
    assert_eq!(raw_c, expected_global_chat_line("HeroA", "Muted check"));
    player_b.assert_no_chat_for(SILENCE_WINDOW, "PlayerB muted during HeroA /g Muted check");
    println!("[E2E] PlayerA '/g Muted check' -> received by A & C; PlayerB silent for >=350ms");

    player_b.send_in_game_typed("/g Can I talk while muted?");
    let (raw_b, win_b) = player_b.recv_in_game_line(&assets);
    assert_eq!(
        raw_b,
        ChatLine::Info("Global chat is muted. Use /global on to enable it.".into())
    );
    assert!(
        win_b
            .runs
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<String>()
            .contains("/global on")
    );
    player_a.assert_no_chat_for(SILENCE_WINDOW, "PlayerA silent when muted PlayerB tries /g");
    player_c.assert_no_chat_for(SILENCE_WINDOW, "PlayerC silent when muted PlayerB tries /g");
    println!("[E2E] PlayerB '/g Can I talk while muted?' -> Info muted reminder; A & C silent for >=350ms");

    player_b.send_in_game_typed("/global on");
    let (raw_b, win_b) = player_b.recv_in_game_line(&assets);
    assert_eq!(raw_b, ChatLine::Info("Global chat enabled.".into()));
    assert_eq!(
        win_b.runs.iter().map(|(t, _)| t.as_str()).collect::<String>(),
        "Global chat enabled."
    );
    println!("[E2E] PlayerB '/global on' -> Info('Global chat enabled.')");

    player_a.send_in_game_typed("/g Back online!");
    let (raw_a, win_a) = player_a.recv_in_game_line(&assets);
    let (raw_b, win_b) = player_b.recv_in_game_line(&assets);
    let raw_c = player_c.recv_lobby_line();
    assert_global_rendered("PlayerA", &raw_a, &win_a, "HeroA", "Back online!");
    assert_global_rendered("PlayerB", &raw_b, &win_b, "HeroA", "Back online!");
    assert_eq!(raw_c, expected_global_chat_line("HeroA", "Back online!"));
    println!("[E2E] PlayerA '/g Back online!' -> received by A, B, and C");

    // 3. /help in Lobby, local IN_GAME_HELP constant, and /help in-game via live gateway.
    println!("[E2E] --- Phase 3: /help coverage (Lobby + IN_GAME_HELP + In-Game Gateway) ---");
    player_c.send_lobby_chat("/help");
    let help_c = player_c.recv_lobby_line();
    let ChatLine::Info(ref help_c_text) = help_c else {
        panic!("PlayerC: expected ChatLine::Info for /help, got {help_c:?}");
    };
    assert!(help_c_text.contains("/g <msg>"), "Lobby /help missing /g <msg>: {help_c_text:?}");
    assert!(
        help_c_text.contains("/global on|off"),
        "Lobby /help missing /global on|off: {help_c_text:?}"
    );
    println!("[E2E] PlayerC (Lobby) '/help' -> Info({help_c_text:?})");

    let local_help = crate::presentation::window::IN_GAME_HELP;
    assert!(local_help.contains("/g <msg>"), "IN_GAME_HELP missing /g <msg>: {local_help:?}");
    assert!(
        local_help.contains("/global on|off"),
        "IN_GAME_HELP missing /global on|off: {local_help:?}"
    );
    assert_eq!(chat_input::parse_client_command("/help"), Some(ClientCommand::Help));
    println!("[E2E] IN_GAME_HELP verified: {local_help:?}");

    player_a.send_in_game_typed("/help");
    let (help_a, win_help_a) = player_a.recv_in_game_line(&assets);
    let ChatLine::Info(ref help_a_text) = help_a else {
        panic!("PlayerA: expected ChatLine::Info for /help, got {help_a:?}");
    };
    assert!(help_a_text.contains("/g <msg>"), "In-game /help missing /g <msg>: {help_a_text:?}");
    assert!(
        help_a_text.contains("/global on|off"),
        "In-game /help missing /global on|off: {help_a_text:?}"
    );
    let rendered_help_a: String = win_help_a.runs.iter().map(|(t, _)| t.as_str()).collect();
    assert!(rendered_help_a.contains("/g <msg>") && rendered_help_a.contains("/global on|off"));
    println!("[E2E] PlayerA (In-Game) '/help' -> Info({help_a_text:?}) rendered in ChatWindow");
    println!("[E2E] ALL 4 LIVE GLOBAL CHAT REQUIREMENTS PASSED");
}
