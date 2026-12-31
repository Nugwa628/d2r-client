//! `d2r-client lobby-shots DIR`: headless GPU frames of the lobby screens, one launch for every
//! reference state (08 to 17), 1920x1080.
//!
//! - **What is drawn.** The realm window's draw ([`Frontend::draw`] over the installed layouts and strings) with the
//!   window's renderer (`d2r_ui::gpu::Renderer::composite_rgba`, the present's passes) on a headless device, over
//!   the window's black clear. The CPU raster of the same draw list is compared pixel by pixel.
//! - **Not drawn.** The 3D stage (realm: the hero, the figurines and the lobby backdrop scene), except in
//!   `08-stage` below.
//! - **`--stage [HEX22]`** (feature `world`, `D2R_CLIENT_WORLD_ROOT` at the repository): one more state,
//!   `08-stage`, ref 08 with the main portrait on the realm window's lobby path headless: the stage opened with the
//!   fixture character (`HEX22`: its 11 appearance components, default all 0xFF), UI underlay, the stage's lobby
//!   frame at the MainFigurine rect, then UI foreground. Each part is its own submit, as in the window.
//! - **`--prepare-stage [HEX22]`** (feature `world`): no device, no state. The CPU half of the `--stage` open
//!   (`FrontendScene::prepare`: the stages, the hero looks and the front-end particle cache), run before the
//!   GPU hold so the hold builds no cache.
//! - **`--only S[,S...]`**: only the states whose names start with one of these (a short GPU hold).
//! - **Inputs.** Fixture rows, not server data: the character, channel lines, eight channel members, a game list
//!   with details and players, friends, ladder entries with dead hardcore characters. Pointer clicks open the
//!   difficulty dropdown; the other states are the screens' own fields.
//! - **Output.** `<DIR>/<state>.rgba` (RGBA8, 1920x1080) and `<DIR>/lobby-shots.json` (adapter, states, CPU
//!   difference counts).
//! - **In-game chat** (captures 31 to 36, the same launch): `frontend::game_chat` and `frontend::friends`
//!   at 3840x2160 (the captures are native 4K crops) over a grey clear, with synthetic names and dialogue.
//!   The 3D world, the HUD and the trade window are not drawn.
//! - **Sign-in** (states 40 to 43, the same launch): the sign-in screen (`login`) empty, with a refused password
//!   and after an account creation, then character select with three fixture rows (1920x1080).

use std::path::{Path, PathBuf};

use d2r_ui::assets::GameReader;
use d2r_ui::draw::Rect;
use d2r_ui::frontend::chat::ChatLine;
use d2r_ui::frontend::friends::FriendRow;
use d2r_ui::frontend::ladder::{LadderChoice, LadderRow};
use d2r_ui::frontend::lobby::members::LobbyMember;
use d2r_ui::frontend::lobby::{GameDetailsRow, GameRow, Lobby, TAB_CREATE, TAB_JOIN, TAB_LADDER};
use d2r_ui::frontend::{tree, CharacterRow, Layouts};
use d2r_ui::overlay::Overlay;
use d2r_ui::ui::Input;

use super::login_brand::{self, ModDir};
use super::{Frontend, Screen};

const W: u32 = 1920;
const H: u32 = 1080;
const USAGE: &str = "Usage: d2r-client lobby-shots DIR";

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: d2r_ui::gpu::Renderer,
    adapter: String,
}

impl Gpu {
    fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("graphics adapter: {e}"))?;
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("lobby shots"), ..Default::default() }))
            .map_err(|e| format!("graphics device: {e}"))?;
        let renderer = d2r_ui::gpu::Renderer::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
        Ok(Self { device, queue, renderer, adapter: format!("{} ({:?}, driver {})", info.name, info.backend, info.driver_info) })
    }
}

fn member(character: &str, class: u8, level: u8, flags: u16, user_flags: u32) -> LobbyMember {
    LobbyMember { user: format!("{character}*acct{}", character.to_lowercase()), character: character.into(), account: format!("acct{}", character.to_lowercase()), class: Some(class), level, flags, user_flags, statstring: Vec::new() }
}

/// The fixture state every shot starts from (reference 08's layout: Join Game tab, the joined line, a full strip).
fn fixture() -> Frontend {
    let mut f = Frontend::default();
    f.screen = Screen::Lobby;
    f.busy = false;
    f.status.clear();
    f.rows = vec![(CharacterRow { name: "Fixturesorc".into(), class: 1, level: 81, hardcore: false, dead: false, expansion: true, ladder: false, title: None }, 2)];
    f.chosen = Some(0);
    f.lobby = Lobby::open(TAB_JOIN);
    f.account = "fixtureaccount".into();
    f.channel = "Lobby".into();
    f.channels = vec!["Lobby".into(), "Diablo II".into()];
    f.chat = vec![ChatLine::ChannelJoined("Lobby".into())];
    // expansion 0x20, hardcore 0x04, title progression in bits 8..12 (15 = three difficulties in expansion)
    f.lobby_ext.members = vec![
        member("Fixturepal", 3, 92, 0x20 | (15 << 8), 0),
        member("Fixtureama", 0, 88, 0x20 | (15 << 8), 0),
        member("Fixturebar", 4, 75, 0x20 | (10 << 8), 0),
        member("Fixturesor", 1, 90, 0x20 | (15 << 8), 0),
        member("Fixturedru", 5, 70, 0x20 | 0x04 | (10 << 8), 0),
        member("Fixtureasn", 6, 66, 0x20 | (10 << 8), 0x20),
        member("Fixturenec", 2, 12, 0x20, 0),
        member("Fixtureold", 3, 85, 4 << 8, 0),
        member("Fixturenine", 2, 40, 0x20 | (5 << 8), 0),
    ];
    let names = [
        "baal run 01", "cows nm", "act1-5", "baal hell 2", "trade 8/8", "pindle runs", "lets go hell", "baal-02", "chaos 12", "lk keys", "mephisto", "nihl run",
        "tele baal 38", "travincal",
    ];
    f.games = names.iter().enumerate().map(|(i, n)| GameRow { name: (*n).into(), players: 1 + (i % 3) as u8, ..Default::default() }).collect();
    f.games_seen = 1;
    f.friends = vec![
        FriendRow { account: "fixturefriend".into(), status: 1, location: 2, location_name: "Lobby".into() },
        FriendRow { account: "fixtureaway".into(), status: 0, location: 0, location_name: String::new() },
    ];
    f.friends_seen = 1;
    f
}

fn details(name: &str) -> GameDetailsRow {
    GameDetailsRow {
        name: name.into(),
        elapsed_s: 121,
        level_range: None,
        description: "fixture description".into(),
        players: vec![("Fixturepal".into(), 3, 92), ("Fixtureama".into(), 0, 88), ("Fixturesor".into(), 1, 90)],
    }
}

fn ladder_rows() -> Vec<LadderRow> {
    (0..14u32)
        .map(|i| LadderRow { rank: i + 1, name: format!("Fixtureladder{i}"), class: (i % 7) as u8, level: 99 - (i / 2) as u8, experience: 3_520_485_254 - u64::from(i) * 40_000_000, died: i % 4 == 2 })
        .collect()
}

struct Shots {
    overlay: Overlay,
    layouts: Layouts,
    gpu: Gpu,
    dir: PathBuf,
    states: Vec<String>,
    /// `--only`: the state name prefixes shot (empty: all)
    only: Vec<String>,
    /// the `example-mod` fixture's login brand, as the realm window holds it after its early check
    brand: d2r_ui::frontend::brand::FrontendBrand,
}

impl Shots {
    fn skip(&self, name: &str) -> bool {
        !self.only.is_empty() && !self.only.iter().any(|o| name.starts_with(o.as_str()))
    }
}

impl Shots {
    /// Frames of `f` with these inputs (the last one is shot); `name`: the state's file stem.
    fn shoot(&mut self, f: &mut Frontend, name: &str, inputs: &[Input]) -> Result<(), String> {
        // the pointer stays where the last input left it (ref 11 hovers a list row)
        let idle = Input { cursor: inputs.last().map_or([-1., -1.], |i| i.cursor), dt: 1. / 60., ..Default::default() };
        self.shoot_settled(f, name, inputs, idle)
    }

    /// [`Self::shoot`] with `idle` as the settling frames' input (tcpip-ui: a held button stays held).
    fn shoot_settled(&mut self, f: &mut Frontend, name: &str, inputs: &[Input], idle: Input) -> Result<(), String> {
        if self.skip(name) {
            return Ok(());
        }
        let layouts = &self.layouts;
        for input in inputs {
            let _ = self.overlay.custom(input, W, H, |ui| f.draw(ui, layouts, &[]));
        }
        // two settling frames: scroll offsets and lists follow the previous frame
        let _ = self.overlay.custom(&idle, W, H, |ui| f.draw(ui, layouts, &[]));
        let out = self.overlay.custom(&idle, W, H, |ui| f.draw(ui, layouts, &[]));
        f.outbox.clear();
        let background: Vec<u8> = std::iter::repeat_n([0u8, 0, 0, 255], (W * H) as usize).flatten().collect();
        let gpu = self.gpu.renderer.composite_rgba(&self.gpu.device, &self.gpu.queue, &background, W, H, &out.list, self.overlay.glyphs())?;
        let mut cpu = background;
        d2r_ui::draw::raster(&out.list, self.overlay.glyphs(), &mut cpu, W, H);
        let differ = gpu.chunks(4).zip(cpu.chunks(4)).filter(|(g, c)| g[..3].iter().zip(c[..3].iter()).any(|(a, b)| a.abs_diff(*b) > 8)).count();
        let inked = gpu.chunks(4).filter(|p| p[..3] != [0, 0, 0]).count();
        let path = self.dir.join(format!("{name}.rgba"));
        std::fs::write(&path, &gpu).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("lobby-shots: {name}: {} quads, {inked} pixels inked, {differ} differ from the CPU raster by more than 8", out.list.quads.len());
        self.states.push(format!("{{\"state\":\"{name}\",\"quads\":{},\"inked\":{inked},\"cpu_differ\":{differ}}}", out.list.quads.len()));
        Ok(())
    }

    /// Frames without a shot (the overlay keeps its state: an open dropdown stays open until clicked again).
    fn frames(&mut self, f: &mut Frontend, inputs: &[Input]) {
        let layouts = &self.layouts;
        for input in inputs {
            let _ = self.overlay.custom(input, W, H, |ui| f.draw(ui, layouts, &[]));
        }
        f.outbox.clear();
    }

    /// The pixel rect of a join-tab node (the tab's tree is drawn at its own layout place).
    fn join_node_rect(&mut self, f: &mut Frontend, node: &str) -> Option<Rect> {
        let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
        let layouts = &self.layouts;
        let mut at = None;
        let _ = self.overlay.custom(&idle, W, H, |ui| {
            at = layouts.join_game.get(node).map(|n| tree::rect(ui, n, [0., 0.]));
            f.draw(ui, layouts, &[]);
        });
        at
    }
}

impl Shots {
    /// lane lobby: one frame of `draw` at `w` x `h` over `clear` after `inputs` (the in-game chat states).
    fn shoot_ui(&mut self, name: &str, (w, h): (u32, u32), inputs: &[Input], clear: [u8; 4], draw: &mut dyn FnMut(&mut d2r_ui::ui::Ui<'_>)) -> Result<(), String> {
        if self.skip(name) {
            return Ok(());
        }
        let idle = Input { cursor: inputs.last().map_or([-1., -1.], |i| i.cursor), dt: 1. / 60., ..Default::default() };
        for input in inputs {
            let _ = self.overlay.custom(input, w, h, |ui| draw(ui));
        }
        let _ = self.overlay.custom(&idle, w, h, |ui| draw(ui));
        let out = self.overlay.custom(&idle, w, h, |ui| draw(ui));
        let background: Vec<u8> = std::iter::repeat_n(clear, (w * h) as usize).flatten().collect();
        let gpu = self.gpu.renderer.composite_rgba(&self.gpu.device, &self.gpu.queue, &background, w, h, &out.list, self.overlay.glyphs())?;
        // the debug CPU raster of a 4K frame takes seconds: opt-in with LOBBY_SHOTS_CPU_4K=1 (-1: not compared)
        let differ = if std::env::var("LOBBY_SHOTS_CPU_4K").as_deref() == Ok("1") {
            let mut cpu = background;
            d2r_ui::draw::raster(&out.list, self.overlay.glyphs(), &mut cpu, w, h);
            gpu.chunks(4).zip(cpu.chunks(4)).filter(|(g, c)| g[..3].iter().zip(c[..3].iter()).any(|(a, b)| a.abs_diff(*b) > 8)).count() as i64
        } else {
            -1
        };
        let inked = gpu.chunks(4).filter(|p| p[..3] != clear[..3]).count();
        let path = self.dir.join(format!("{name}.rgba"));
        std::fs::write(&path, &gpu).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("lobby-shots: {name}: {} quads, {inked} pixels inked, CPU raster difference {differ} (-1: not compared)", out.list.quads.len());
        self.states.push(format!("{{\"state\":\"{name}\",\"w\":{w},\"h\":{h},\"quads\":{},\"inked\":{inked},\"cpu_differ\":{differ}}}", out.list.quads.len()));
        Ok(())
    }
}

/// Synthetic, unchannelled alerts for shots 31-33 and 36. These use inline chat colours,
/// independent of the legacy server's event and party templates.
fn location_alerts(look: &d2r_ui::item_tooltip::Look) -> [d2r_ui::frontend::game_chat::GameLine; 2] {
    use d2r_ui::frontend::game_chat::GameLine;
    use d2r_ui::item_tooltip::{chat_runs, Tint};

    [
        "Dark clouds gather over \u{ff}c;Stone Ridge\u{ff}c0!",
        "Dark clouds gather over \u{ff}c;Act 1\u{ff}c0 and \u{ff}c;Stone Ridge\u{ff}c0!",
    ]
    .map(|text| GameLine { runs: chat_runs(text, look.color(Tint::Default), look, &mut Vec::new()), channel: None })
}

#[test]
fn location_alerts_keep_purple_names_and_default_separators_in_both_filters() {
    use d2r_ui::assets::Assets;
    use d2r_ui::frontend::game_chat;
    use d2r_ui::item_tooltip::Look;

    d2r_assets::gamefiles::require();
    let assets = Assets::load(Box::new(GameReader::new().expect("installed game files"))).unwrap();
    let alerts = location_alerts(&Look::from_assets(&assets));
    let white = [240. / 255., 240. / 255., 240. / 255., 1.];
    let purple = [174. / 255., 0., 1., 1.];
    let prefix = ("Dark clouds gather over ".to_owned(), white);
    let ridge = ("Stone Ridge".to_owned(), purple);
    let end = ("!".to_owned(), white);
    let expected = vec![
        vec![prefix.clone(), ridge.clone(), end.clone()],
        vec![prefix, ("Act 1".to_owned(), purple), (" and ".to_owned(), white), ridge, end],
    ];
    let channels = [assets.text("@GameChat"), assets.text("@TradeChat")];
    for filter in [None, Some(0)] {
        assert_eq!(game_chat::shown(&alerts, &channels, filter, [1.; 4]), expected);
    }
}

/// lane lobby: the in-game chat states of captures 31 to 36 (module note).
fn game_chat_states(s: &mut Shots) -> Result<(), String> {
    use d2r_ui::frontend::friends::{self, Friends, FriendsView};
    use d2r_ui::frontend::game_chat::{self, GameChat, GameChatView, GameLine};
    use d2r_ui::frontend::tree::Tree;
    use d2r_ui::item_tooltip::{runs, Look};
    const K: (u32, u32) = (3840, 2160);
    const CLEAR: [u8; 4] = [64, 64, 64, 255];
    let a = &s.overlay.assets;
    let load = |f: &str| Tree::load(a, f);
    let (panel, log, fp, add, menu) = (load(game_chat::FILE)?, load(game_chat::LOG_FILE)?, load(friends::FILE)?, load(friends::ADD_FILE)?, load(friends::MENU_FILE)?);
    let look = Look::from_assets(a);
    let white = [240. / 255., 240. / 255., 240. / 255., 1.];
    // the fixture's colours: the lobby's joined-channel blue (measured on ref 32); the purple, green and gold of the
    // captures through their colour codes (`;` purple, `2` green, `4` gold)
    let line = |text: &str, channel: Option<usize>| {
        let mut unresolved = Vec::new();
        GameLine { runs: runs(text, white, &look, &mut unresolved), channel }
    };
    let joined = |text: &str, channel: Option<usize>| GameLine { runs: vec![(text.to_string(), [124. / 255., 193. / 255., 1., 1.])], channel };
    let channels = vec![a.text("@GameChat"), a.text("@TradeChat")];
    // Keep the long alert and invitation on one row at the default chat size and two at both larger sizes.
    let [single, pair] = location_alerts(&look);
    let ref32 = vec![
        joined("You entered the Lobby channel.", None),
        joined("You left the Lobby chat room.", Some(0)),
        joined("You entered the Trade channel.", Some(1)),
        single.clone(),
    ];
    let ref36 = vec![
        joined("You left the Lobby chat room.", Some(0)),
        single,
        joined("You left the Lobby chat room.", Some(0)),
        pair,
        line("\u{ff}c2Copper invites you to meet at the old bridge at two.", None),
        line("\u{ff}c2You joined a party with Copper", None),
        line("\u{ff}c4Copper: \u{ff}c0oi", Some(0)),
        line("\u{ff}c4Ivy: \u{ff}c0oi", Some(0)),
        line("\u{ff}c4Copper: \u{ff}c0gems for a scroll?", Some(0)),
        line("\u{ff}c4Ivy: \u{ff}c0ok", Some(0)),
    ];
    let rows: Vec<friends::FriendRow> = [("Gale", 1), ("Violet", 1), ("Bark", 0), ("Rainfern", 1), ("Frost", 0), ("Oats", 0)]
        .iter()
        .map(|(n, l)| friends::FriendRow { account: n.to_string(), status: 0, location: *l, location_name: String::new() })
        .collect();

    s.shoot_ui("31-ingame-closed", K, &[], CLEAR, &mut |ui| game_chat::draw_closed(ui, &log, &ref32[1..], &channels))?;
    let mut chat = GameChat::default();
    s.shoot_ui("32-ingame-open", K, &[], CLEAR, &mut |ui| {
        chat.draw(ui, &panel, &log, &GameChatView { lines: &ref32, channels: &channels, send: 0, input: "" });
    })?;
    let mut chat = GameChat::default();
    chat.channels_open = true;
    s.shoot_ui("33-ingame-filter", K, &[], CLEAR, &mut |ui| {
        chat.draw(ui, &panel, &log, &GameChatView { lines: &ref32, channels: &channels, send: 0, input: "" });
    })?;
    // ref 34: the friends panel with the status list open, the pointer on the Offline tile
    let mut chat = GameChat::default();
    let mut fr = Friends { open: true, status_open: true, ..Friends::default() };
    let mut tile = None;
    let _ = s.overlay.custom(&Input { cursor: [-1., -1.], ..Default::default() }, K.0, K.1, |ui| {
        let at = friends::in_game_anchor(ui, &fp).unwrap_or([0., 0.]);
        tile = fp.get("OnlineStatusDropdown").map(|n| {
            let r = tree::rect(ui, n, [at[0] / ui.scale, at[1] / ui.scale]);
            [r.x + ui.px(4. + 25.), r.y + ui.px(2. + 43. * 3. + 21.)]
        });
    });
    let hover: Vec<Input> = tile.map(|c| Input { cursor: c, dt: 0.5, ..Default::default() }).into_iter().collect();
    s.shoot_ui("34-ingame-friends-status", K, &hover, CLEAR, &mut |ui| {
        chat.draw(ui, &panel, &log, &GameChatView { lines: &[], channels: &channels[..1], send: 0, input: "" });
        fr.anchor = friends::in_game_anchor(ui, &fp);
        fr.draw(ui, &fp, &add, &menu, &FriendsView { me: "Ivy", friends: &[], recent: &[] }, &[]);
    })?;
    // ref 35: Friends collapsed, the recent players under "Recently Played With"
    let mut fr = Friends { open: true, expanded: false, ..Friends::default() };
    s.shoot_ui("35-ingame-friends", K, &[], CLEAR, &mut |ui| {
        fr.anchor = friends::in_game_anchor(ui, &fp);
        fr.draw(ui, &fp, &add, &menu, &FriendsView { me: "Ivy", friends: &[], recent: &rows }, &[]);
    })?;
    let mut chat = GameChat::default();
    chat.filter = Some(0);
    s.shoot_ui("36-ingame-trade-game-filter", K, &[], CLEAR, &mut |ui| {
        chat.draw(ui, &panel, &log, &GameChatView { lines: &ref36, channels: &channels[..1], send: 0, input: "" });
    })?;
    Ok(())
}

/// Capture sign-in states and character select with MCP_CHARLIST2 fixture rows at 1920x1080 on black.
/// The sign-in screen has no reference capture.
fn login_states(s: &mut Shots) -> Result<(), String> {
    use d2r_ui::frontend::login::{Field, Message};
    use d2_bnet::session::ClassicAuth;
    let stage = |s: &Shots| super::login::LoginStage::new(&s.overlay.assets, "realm.test", ClassicAuth::default(), None, super::login::LoginPolicy::default());
    let mut f = Frontend { login: Some(stage(s)?), ..Frontend::default() };
    s.shoot(&mut f, "40-login", &[])?;
    let mut st = stage(s)?;
    st.form.account.set_text("lobbytest");
    st.form.set_password("secret12");
    st.form.focus = Field::Password;
    st.form.save_password = true;
    st.form.message = Some(Message::Error("@strwrongpassword".into()));
    let mut f = Frontend { login: Some(st), ..Frontend::default() };
    s.shoot(&mut f, "41-login-wrong-password", &[])?;
    let mut st = stage(s)?;
    st.form.account.set_text("lobbytest");
    st.form.set_password("secret12");
    st.form.message = Some(Message::Info("Account created.".into()));
    let mut f = Frontend { login: Some(st), ..Frontend::default() };
    s.shoot(&mut f, "42-login-created", &[])?;
    // Sign-in screen with external registration button enabled (all four buttons visible).
    let policy = super::login::LoginPolicy {
        require_email: true,
        registration_url: Some("https://example.invalid/register".into()),
    };
    let mut st = super::login::LoginStage::new(&s.overlay.assets, "realm.test", ClassicAuth::default(), None, policy)?;
    st.form.account.set_text("lobbytest");
    st.form.set_password("secret12");
    let mut f = Frontend { login: Some(st), ..Frontend::default() };
    s.shoot(&mut f, "44-login-registration-url", &[])?;
    // Create Account screen showing mandatory Email field and inline validation error when empty.
    let mut st = stage(s)?;
    st.form.account.set_text("newplayer");
    st.form.set_password("secret12");
    st.event(d2r_ui::frontend::login::LoginEvent::CreateAccount);
    let _ = st.account.form.submit();
    let mut f = Frontend { login: Some(st), ..Frontend::default() };
    s.shoot(&mut f, "45-create-account-missing-email", &[])?;
    // the example-mod fixture's backdrop and logo behind the sign-in screen and an account form
    let mut st = stage(s)?;
    st.form.brand = s.brand.clone();
    st.form.account.set_text("lobbytest");
    st.form.set_password("secret12");
    let mut f = Frontend { login: Some(st), ..Frontend::default() };
    s.shoot(&mut f, "43-login-brand", &[])?;
    let mut st = stage(s)?;
    st.form.brand = s.brand.clone();
    st.form.account.set_text("newplayer");
    st.form.set_password("secret12");
    st.event(d2r_ui::frontend::login::LoginEvent::CreateAccount);
    let mut f = Frontend { login: Some(st), ..Frontend::default() };
    s.shoot(&mut f, "44-account-brand", &[])?;
    // character select from the list (three rows: expansion, hardcore, classic)
    let mut f = fixture();
    f.screen = Screen::Select;
    f.chosen = None;
    f.rows = vec![
        (CharacterRow { name: "Fixturesorc".into(), class: 1, level: 81, hardcore: false, dead: false, expansion: true, ladder: false, title: None }, 2),
        (CharacterRow { name: "Fixturepal".into(), class: 3, level: 92, hardcore: true, dead: false, expansion: true, ladder: true, title: None }, 2),
        (CharacterRow { name: "Fixtureold".into(), class: 4, level: 30, hardcore: false, dead: false, expansion: false, ladder: false, title: None }, 0),
    ];
    s.shoot(&mut f, "43-character-select", &[])?;
    Ok(())
}

/// tcpip-ui: character select of the TCP/IP game (no --server): private, the toggle held, public, and the join
/// panel's entry, wait and failure states (1920x1080, fixture rows, no 3D stage).
fn tcpip_states(s: &mut Shots) -> Result<(), String> {
    use d2r_ui::frontend::tcpip::{self as tcpip, JoinPanel, JoinState};
    let rows = vec![
        (CharacterRow { name: "Fixturesorc".into(), class: 1, level: 81, expansion: true, title: Some("@FemaleSlayerPlayerTitle".into()), ..Default::default() }, 2),
        (CharacterRow { name: "Fixturepal".into(), class: 3, level: 42, hardcore: true, expansion: true, ..Default::default() }, 1),
        (CharacterRow { name: "Fixtureold".into(), class: 4, level: 30, ..Default::default() }, 0),
    ];
    let select = |public: bool| {
        let mut f = Frontend::tcpip(public, tcpip_port());
        f.apply_reply(super::Reply::Characters(rows.clone()));
        f.busy = false;
        f.select.selected = Some(0);
        f
    };
    let mut f = select(false);
    s.shoot(&mut f, "50-tcpip-select-private", &[])?;
    // the toggle held: its last frame
    let play = s.layouts.menu.get("QuickPlayButton").ok_or("mainmenupanelhd has no QuickPlayButton")?.clone();
    let size = |name: &str| s.overlay.assets.sheet(name).map(|sheet| sheet.size()).ok_or_else(|| format!("no sprite {name}"));
    let (button, icon) = (size(play.str("filename").unwrap_or_default())?, size(tcpip::TOGGLE_SPRITE)?);
    let at = tcpip::toggle_at(&play, button, icon);
    let scale = H as f32 / 2160.;
    let toggle = [play.anchor[0] * W as f32 + (at[0] + icon[0] * 0.5) * scale, play.anchor[1] * H as f32 + (at[1] + icon[1] * 0.5) * scale];
    let mut f = select(false);
    let held = Input { cursor: toggle, down: true, dt: 1. / 60., ..Default::default() };
    s.shoot_settled(&mut f, "51-tcpip-select-pressed", &[Input { pressed: true, ..held }], held)?;
    let mut f = select(true);
    s.shoot(&mut f, "52-tcpip-select-public", &[])?;
    let mut f = select(false);
    let mut panel = JoinPanel::new("203.0.113.20:4000");
    f.tcpip_join = Some((panel.clone(), "Fixturesorc".into()));
    s.shoot(&mut f, "53-tcpip-join", &[])?;
    panel.state = JoinState::Wait;
    f.tcpip_join = Some((panel.clone(), "Fixturesorc".into()));
    s.shoot(&mut f, "54-tcpip-join-wait", &[])?;
    panel.state = JoinState::Failed(String::new());
    f.tcpip_join = Some((panel, "Fixturesorc".into()));
    s.shoot(&mut f, "55-tcpip-join-failed", &[])?;
    Ok(())
}

/// RotW-unavailable states (1920x1080): the native creator with the edition dropdown open
/// (Classic + Expansion only, Expansion selected, Warlock blocked) and the roster with a locked
/// edition-3 RotW character hovered to show the locked state and `ROTW_UNAVAILABLE` tooltip.
fn rotw_off_states(s: &mut Shots) -> Result<(), String> {
    struct RestoreRotw(bool);
    impl Drop for RestoreRotw {
        fn drop(&mut self) {
            crate::ruleset::set_rotw_available(self.0);
        }
    }
    let _restore = RestoreRotw(crate::ruleset::rotw_available());
    crate::ruleset::set_rotw_available(false);

    let rows = vec![
        (
            CharacterRow {
                name: "Fixturesorc".into(),
                class: 1,
                level: 81,
                expansion: true,
                title: Some("@FemaleSlayerPlayerTitle".into()),
                ..Default::default()
            },
            2,
        ),
        (
            CharacterRow {
                name: "Ashveil".into(),
                class: 7,
                level: 42,
                expansion: true,
                ..Default::default()
            },
            1,
        ),
        (
            CharacterRow {
                name: "Fixtureold".into(),
                class: 4,
                level: 30,
                expansion: false,
                ..Default::default()
            },
            0,
        ),
    ];

    // 1. Roster with a locked RotW (edition 3) character hovered to display ROTW_UNAVAILABLE.
    if !s.skip("rotw-off-locked-roster") {
        let mut f = Frontend::tcpip(false, tcpip_port());
        f.apply_reply(super::Reply::Characters(rows.clone()));
        f.busy = false;
        f.offline_editions = vec![
            Some(d2_save::d2r::game_version::EXPANSION),
            Some(d2_save::d2r::game_version::WARLOCK),
            Some(d2_save::d2r::game_version::CLASSIC),
        ];
        f.select.tcpip_convertible =
            Frontend::compute_tcpip_convertible(&f.offline_rows, &f.offline_editions);
        f.select.selected = Some(0);

        let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
        let layouts = &s.layouts;
        let mut hover_at = [-1., -1.];
        let _ = s.overlay.custom(&idle, W, H, |ui| {
            if let Some(li) = layouts.select.index("CharacterList") {
                let row_h = layouts
                    .select
                    .index_in(li, "CharacterTemplate")
                    .map_or(184., |i| layouts.select.nodes[i].size[1]);
                let view = tree::rect(ui, &layouts.select.nodes[li], [0., 0.]);
                hover_at = [view.x + view.w * 0.5, view.y + ui.px(row_h) * 1.5];
            }
            f.draw(ui, layouts, &[]);
        });
        s.shoot(
            &mut f,
            "rotw-off-locked-roster",
            &[Input { cursor: hover_at, dt: 1. / 60., ..Default::default() }],
        )?;
    }

    // 2. Native creator with the edition dropdown open (Classic and Expansion only, no RotW).
    if !s.skip("rotw-off-creator-dropdown") {
        let profile = d2_gs::d2r::Profile::new(
            crate::ruleset::D2R_BUILD,
            d2_gs::d2r::ALL_CAPABILITIES,
        );
        let mut f = Frontend::tcpip(false, tcpip_port());
        f.warlock = super::warlock_dialog::State::bound(profile);
        f.apply_reply(super::Reply::Characters(rows));
        f.busy = false;
        f.warlock_ready(1, Some(profile));
        // Let `draw_warlock_entry` own `CreateCharacter` just as in `--d2r` TCP/IP mode.
        f.select.tcpip_create = false;

        let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
        let layouts = &s.layouts;
        let mut create_btn = None;
        let mut dropdown_rect = None;
        let _ = s.overlay.custom(&idle, W, H, |ui| {
            create_btn = layouts.select.get("CreateCharacter").map(|n| tree::rect(ui, n, [0., 0.]));
            dropdown_rect = layouts.create.get("GameVersionDropdown").map(|n| tree::rect(ui, n, [0., 0.]));
            f.draw(ui, layouts, &[]);
        });
        if let Some(btn) = create_btn {
            let open_create = click([btn.x + btn.w * 0.5, btn.y + btn.h * 0.5]);
            s.frames(&mut f, &open_create);
        }
        if !f.warlock.open() {
            return Err("rotw-off-creator-dropdown: failed to open the native creator form".into());
        }
        let open_dd = dropdown_rect.map(|r| click([r.x + r.w * 0.5, r.y + r.h * 0.5]));
        let inputs: Vec<Input> = open_dd.iter().flatten().cloned().collect();
        s.shoot(&mut f, "rotw-off-creator-dropdown", &inputs)?;
        if let Some(c) = &open_dd {
            s.frames(&mut f, c);
        }
    }

    Ok(())
}

fn tcpip_port() -> u16 {
    super::tcpip::DEFAULT_PORT
}

fn click(at: [f32; 2]) -> [Input; 2] {
    [Input { cursor: at, down: true, pressed: true, dt: 1. / 60., ..Default::default() }, Input { cursor: at, released: true, dt: 1. / 60., ..Default::default() }]
}

/// lane lobby: `--prepare-stage` (module note): the stage open's CPU half for the fixture character.
#[cfg(d2r_world_host)]
fn prepare_stage(appearance: [u8; 11]) -> Result<(), String> {
    use d2r_render::world_host::frontend::specs::stage_specs_lobby;
    use d2r_render::world_host::frontend::FrontendScene;
    let row = fixture().rows[0].0.clone();
    let class = d2r_ui::frontend::stage3d::CLASSES.get(usize::from(row.class)).ok_or("fixture class")?.to_string();
    // the live list as StageState::want builds it (name, class, components, worn items, act)
    let live = vec![(row.name.clone(), class, appearance, Vec::new(), 0u8)];
    let root = std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from);
    // the game file mirror first (the stage specs read hero and item files through it, as the window's open does)
    d2r_assets::gamefiles::init_from_env().map_err(|e| e.0)?;
    let t0 = std::time::Instant::now();
    let (specs, _) = stage_specs_lobby(&root, false, false, true, Some(&live))?;
    let [stages, looks, items] = FrontendScene::prepare(&root, &specs)?;
    println!("lobby-shots: stage prepared on the CPU in {:.1} s: {stages} stages, {looks} looks, {items} item units", t0.elapsed().as_secs_f32());
    Ok(())
}

/// lane lobby: `08-stage` (module note): the window's lobby frame with the main portrait, headless.
#[cfg(d2r_world_host)]
fn stage_state(s: &mut Shots, appearance: [u8; 11]) -> Result<(), String> {
    use super::lobby_capture::{split_list, stage_views, views};
    use super::stage::{Shown, StageState};
    use std::time::{Duration, Instant};
    let mut f = fixture();
    let row = f.rows[0].0.clone();
    let mut stage = StageState::new();
    stage.want(&[super::worker::Look { name: row.name.clone(), class: row.class, appearance, colors: [0xFF; 11], worn: Vec::new(), native_terror: None, confirmed_act: None }], [W, H]);
    let t0 = Instant::now();
    while !stage.poll() {
        if t0.elapsed() > Duration::from_secs(40) {
            return Err("08-stage: the stage did not open in 40 s (see the stage lines above)".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let opened = t0.elapsed().as_secs_f32();
    let (_, device, queue, _) = stage.gpu().ok_or("08-stage: no stage device")?;
    // a new device epoch, as the window's stage adoption (`Gfx::with_stage`): the UI texture cache is keyed by it
    let mut renderer = d2r_ui::gpu::Renderer::with_epoch(&device, &queue, wgpu::TextureFormat::Rgba8Unorm, crate::ui::hud::next_device_epoch());
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
    let layouts = &s.layouts;
    let _ = s.overlay.custom(&idle, W, H, |ui| f.draw(ui, layouts, &[]));
    let _ = s.overlay.custom(&idle, W, H, |ui| f.draw(ui, layouts, &[]));
    let mut out = s.overlay.custom(&idle, W, H, |ui| f.draw(ui, layouts, &[]));
    let (split, views) = views(&f).ok_or("08-stage: no lobby views")?;
    // The existing portrait fixture supplies a roster look. Its member rows have no chat statstrings.
    let views = stage_views(views.into_iter().filter(|view| view.view == 0).collect());
    let rect = views.first().ok_or("08-stage: no main portrait")?.rect;
    let over = split_list(&mut out.list, split);
    let under = out.list;
    // the stage's frames: the capture of the last one is drawn (3 s, as realm's frontend-stage settles)
    let swap = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lobby-shots stage swap"),
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        texture_binding_view_dimension: None,
        view_formats: &[],
    });
    let (t1, mut frames) = (Instant::now(), 0u32);
    while t1.elapsed() < Duration::from_secs(3) {
        stage.frame(Shown::Lobby(&views), &swap);
        frames += 1;
    }
    let black: Vec<u8> = std::iter::repeat_n([0u8, 0, 0, 255], (W * H) as usize).flatten().collect();
    let a = renderer.composite_rgba(&device, &queue, &black, W, H, &under, s.overlay.glyphs())?;
    let mut drawn = false;
    let b = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &a, W, H, |_, target| {
        drawn = stage.frame(Shown::Lobby(&views), target.texture());
    })?;
    let c = renderer.composite_rgba(&device, &queue, &b, W, H, &over, s.overlay.glyphs())?;
    let portrait = a.chunks(4).zip(b.chunks(4)).filter(|(x, y)| x != y).count();
    stage.close_headless().map_err(|e| format!("08-stage: {e}"))?;
    let path = s.dir.join("08-stage.rgba");
    std::fs::write(&path, &c).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("lobby-shots: 08-stage: stage open in {opened:.1} s, {frames} stage frames, portrait drawn {drawn} at {rect:?} ({portrait} pixels changed), split {} + {} quads", under.quads.len(), over.quads.len());
    s.states.push(format!("{{\"state\":\"08-stage\",\"drawn\":{drawn},\"portrait_pixels\":{portrait},\"rect\":{rect:?},\"stage_frames\":{frames},\"open_s\":{opened:.1}}}"));
    if !drawn || portrait == 0 {
        return Err("08-stage: the main portrait was not drawn".into());
    }
    Ok(())
}

/// A SpA1 RGBA8 strip: `frames` frames of `frame_w` x `h`, each pixel from `pixel(x, y, frame)`.
pub(super) fn fixture_sprite(frame_w: u32, h: u32, frames: u32, pixel: impl Fn(u32, u32, u32) -> [u8; 4]) -> Vec<u8> {
    let strip_w = frame_w * frames;
    let mut out = Vec::with_capacity(40 + (strip_w * h * 4) as usize);
    out.extend(0x3141_7053u32.to_le_bytes());
    out.extend(31u16.to_le_bytes());
    out.extend((frame_w as u16).to_le_bytes());
    out.extend(strip_w.to_le_bytes());
    out.extend(h.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(frames.to_le_bytes());
    out.extend([0u8; 8]);
    out.extend((strip_w * h * 4).to_le_bytes());
    out.extend(4u32.to_le_bytes());
    for y in 0..h {
        for x in 0..strip_w {
            out.extend(pixel(x % frame_w, y, x / frame_w));
        }
    }
    out
}

/// Writes the `example-mod` brand fixture (a gradient backdrop and a framed logo, synthetic art) into `dir`.
fn write_brand_fixture(dir: &Path) -> Result<ModDir, String> {
    let write = |rel: &str, bytes: &[u8]| {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap_or(dir)).and_then(|()| std::fs::write(&path, bytes)).map_err(|e| format!("{}: {e}", path.display()))
    };
    write("art/login-backdrop.sprite", &fixture_sprite(192, 108, 1, |x, y, _| [(20 + x / 3) as u8, 30, (90 + y) as u8, 255]))?;
    write("art/login-logo.sprite", &fixture_sprite(480, 160, 1, |x, y, _| if x < 6 || y < 6 || x >= 474 || y >= 154 { [230, 190, 80, 255] } else { [150, 40, 40, 255] }))?;
    let client = r#"{"schemaVersion": 1, "login": {"backdrop": {"sprite": "art/login-backdrop.sprite", "fit": "cover"}, "logo": {"sprite": "art/login-logo.sprite"}}}"#;
    write("client.json", client.as_bytes())?;
    Ok(ModDir { id: "example-mod".into(), load_order: 0, dir: dir.to_owned() })
}

pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(args.first().ok_or(USAGE)?);
    // lane lobby: --only S[,S...] and --stage [HEX22] (module note)
    let mut only: Vec<String> = vec![];
    let mut stage: Option<[u8; 11]> = None;
    let mut prepare_only = false;
    let mut rest = args[1..].iter().peekable();
    while let Some(a) = rest.next() {
        match a.as_str() {
            "--only" => only = rest.next().ok_or("--only needs a value")?.split(',').map(str::to_string).collect(),
            "--stage" | "--prepare-stage" => {
                prepare_only |= a == "--prepare-stage";
                let mut look = [0xFFu8; 11];
                if let Some(hex) = rest.next_if(|h| !h.starts_with("--")) {
                    if hex.len() != 22 {
                        return Err(format!("--stage: {hex:?} is not 22 hex digits").into());
                    }
                    for (i, b) in look.iter_mut().enumerate() {
                        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?;
                    }
                }
                stage = Some(look);
            }
            other => return Err(format!("{USAGE}: unknown option {other}").into()),
        }
    }
    if prepare_only {
        #[cfg(d2r_world_host)]
        return prepare_stage(stage.unwrap_or([0xFF; 11])).map_err(Into::into);
        #[cfg(not(d2r_world_host))]
        return Err("--prepare-stage needs the feature world".into());
    }
    crate::play::open_assets()?;
    std::fs::create_dir_all(&dir)?;
    let example_mod = write_brand_fixture(&dir.join("brand-fixture/example-mod"))?;
    let (files, candidate) = login_brand::wrap_files_from_dirs(Box::new(GameReader::new()?), &[example_mod]);
    let mut overlay = Overlay::new(files, None)?;
    overlay.assets.set_large_font(false);
    let brand = login_brand::finalize_brand(candidate, &overlay.assets);
    let layouts = Layouts::load(&overlay.assets)?;
    let gpu = Gpu::new()?;
    println!("lobby-shots: adapter {}", gpu.adapter);
    let mut s = Shots { overlay, layouts, gpu, dir: dir.clone(), states: Vec::new(), only, brand };

    let mut f = fixture();
    s.shoot(&mut f, "08-lobby", &[])?;

    let mut f = fixture();
    f.lobby.friends.open = true;
    s.shoot(&mut f, "09-friends", &[])?;

    let mut f = fixture();
    f.lobby.gem = true;
    f.chat.push(ChatLine::Gem(true));
    f.lobby.chat.input.set_text("/");
    f.lobby.chat.focused = true;
    s.shoot(&mut f, "10-chat-gem-commands", &[])?;

    let mut f = fixture();
    f.lobby.search.set_text("baal");
    f.lobby.filter_difficulty = Some(2);
    let field = s.join_node_rect(&mut f, "DifficultyDropdown");
    let open = field.map(|r| click([r.x + r.w / 2., r.y + r.h / 2.]));
    // ref 11: the pointer rests on the Nightmare row
    let mut inputs: Vec<Input> = open.iter().flatten().cloned().collect();
    if let Some(r) = field {
        let row = d2r_ui::frontend::dropdown_list::row_rect(r, 1, 3, false);
        inputs.push(Input { cursor: [row.x + row.w / 2., row.y + row.h / 2.], dt: 1. / 60., ..Default::default() });
    }
    s.shoot(&mut f, "11-search-filter", &inputs)?;
    // closed again for the next states
    if let Some(c) = &open
        && !s.skip("11-search-filter")
    {
        s.frames(&mut f, c);
    }

    let mut f = fixture();
    f.lobby.selected = Some(f.games[4].name.clone());
    f.details = Some(details(&f.games[4].name));
    f.lobby.details_tab = 0;
    s.shoot(&mut f, "12-join-details", &[])?;

    f.lobby.details_tab = 1;
    s.shoot(&mut f, "13-join-players", &[])?;

    let mut f = fixture();
    f.lobby.tab = TAB_LADDER;
    f.lobby.ladder.kind = 1;
    f.ladder_choice = Some(LadderChoice { expansion: true, hardcore: true, class: None }); // MCP type 0x13
    f.ladder = ladder_rows();
    f.ladder_complete = true;
    s.shoot(&mut f, "14-ladder", &[])?;

    let mut f = fixture();
    f.lobby = Lobby::open(TAB_CREATE);
    f.lobby.game_name.set_text("asd");
    f.lobby.game_password.set_text("abc");
    f.lobby.description.set_text("asdasd");
    f.lobby.difficulty = 1;
    s.shoot(&mut f, "15-create-game", &[])?;

    let mut f = fixture();
    let m = f.lobby_ext.members[3].clone();
    f.lobby.members.menu = Some((m, [800., 1500.]));
    s.shoot(&mut f, "16-member-menu", &[])?;

    let mut f = fixture();
    f.lobby.chat.channels_open = true;
    // ref 17: the history filter is All
    f.lobby.chat.all = true;
    s.shoot(&mut f, "17-channel-filter", &[])?;

    game_chat_states(&mut s)?; // lane lobby: captures 31 to 36
    login_states(&mut s)?; // lane lobby: the sign-in screen and character select after it
    tcpip_states(&mut s)?; // tcpip-ui: the TCP/IP character select and join panel
    rotw_off_states(&mut s)?; // RotW-unavailable creator dropdown and locked roster states
    match stage {
        #[cfg(d2r_world_host)]
        Some(look) => stage_state(&mut s, look)?,
        #[cfg(not(d2r_world_host))]
        Some(_) => return Err("--stage needs the feature world".into()),
        None => {}
    }


    let json = format!("{{\"adapter\":{:?},\"width\":{W},\"height\":{H},\"states\":[{}]}}", s.gpu.adapter, s.states.join(","));
    std::fs::write(Path::new(&dir).join("lobby-shots.json"), json)?;
    println!("lobby-shots: {} states in {}", s.states.len(), dir.display());
    Ok(())
}

/// The 1920x1080 swap texture of the join-bench stage runs.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
#[cfg(d2r_world_host)]
fn bench_swap(device: &wgpu::Device) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("join-bench stage swap"),
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        texture_binding_view_dimension: None,
        view_formats: &[],
    })
}

/// `swap` (from [`bench_swap`]) as an RGB PNG at `path`.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
#[cfg(d2r_world_host)]
fn bench_dump(device: &wgpu::Device, queue: &wgpu::Queue, swap: &wgpu::Texture, path: &std::path::Path) -> Result<(), String> {
    use std::time::{Duration, Instant};
    let row = (W * 4).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("join-bench stage readback"), size: u64::from(row) * u64::from(H), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("join-bench stage readback") });
    encoder.copy_texture_to_buffer(
        swap.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(H) } },
        wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let _ = device.poll(wgpu::PollType::Poll);
        match rx.try_recv() {
            Ok(r) => {
                r.map_err(|e| e.to_string())?;
                break;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            Err(e) => return Err(format!("readback map: {e:?}")),
        }
    }
    let data = slice.get_mapped_range().map_err(|e| format!("read-back range: {e:?}"))?;
    let mut rgb = Vec::with_capacity((W * H * 3) as usize);
    for y in 0..H {
        for px in data[(y * row) as usize..][..(W * 4) as usize].chunks_exact(4) {
            rgb.extend([px[0], px[1], px[2]]);
        }
    }
    drop(data);
    buffer.unmap();
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), W, H);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut wr| wr.write_image_data(&rgb)).map_err(|e| e.to_string())
}

/// An open stage must still drain after a failed step. Keep the step context and any
/// frame, scene or plan errors together in the benchmark result.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
#[cfg(d2r_world_host)]
fn failed_step(stage: super::stage::StageState, why: String) -> String {
    match stage.close_headless() {
        Ok(()) => why,
        Err(e) => format!("{why}: {e}"),
    }
}

/// Character select with several characters on
/// one clock: the open, the first presented frame of the first character's act, the frames after it, then a visit of
/// every other character, the create screen and a second visit of the first two. Per step: milliseconds to the first
/// presented frame, the slowest of the frames after it, and with `out` a PNG of the last frame.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
#[cfg(d2r_world_host)]
pub fn stage_roster_bench(appearance: [u8; 11], roster: &[(u8, Option<u8>)], limit: std::time::Duration, out: Option<&std::path::Path>) -> Result<serde_json::Value, String> {
    use super::preview_act::ConfirmedAct;
    use super::stage::{Shown, StageState};
    use std::time::{Duration, Instant};
    const AFTER: u32 = 12;
    let looks: Vec<super::worker::Look> = roster.iter().enumerate()
        .map(|(i, &(class, act))| super::worker::Look { name: format!("Bench{i}"), class, appearance, colors: [0xFF; 11], worn: Vec::new(), native_terror: None, confirmed_act: act.and_then(ConfirmedAct::from_world_index) })
        .collect();
    let first = looks.first().ok_or("an empty roster")?;
    let mut stage = StageState::new();
    let t0 = Instant::now();
    stage.first_shown(first.confirmed_act);
    stage.want(&looks, [W, H]);
    while !stage.poll() {
        if t0.elapsed() > limit {
            // The stage thread may be stuck: the bench reports and exits without joining it.
            std::mem::forget(stage);
            return Err(format!("the stage did not open in {limit:?}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let opened = t0.elapsed().as_secs_f32();
    let (_, device, queue, _) = stage.gpu().ok_or("no stage device")?;
    let swap = bench_swap(&device);
    let dump = |path: &std::path::Path| bench_dump(&device, &queue, &swap, path);
    // None: the create screen; Some(i): character i selected.
    let mut steps: Vec<(String, Option<usize>)> = vec![("first".into(), Some(0))];
    steps.extend((1..looks.len()).map(|i| (format!("visit-{i}"), Some(i))));
    steps.push(("create".into(), None));
    steps.extend((0..looks.len().min(2)).map(|i| (format!("again-{i}"), Some(i))));
    let mut rows = Vec::new();
    for (n, (label, who)) in steps.iter().enumerate() {
        let shown = || match who {
            Some(i) => Shown::Select(Some((looks[*i].name.as_str(), looks[*i].confirmed_act))),
            None => Shown::Create(None),
        };
        let at = t0.elapsed().as_secs_f32();
        let t = Instant::now();
        let mut tries = 0u32;
        loop {
            tries += 1;
            if stage.frame(shown(), &swap) {
                break;
            }
            if t0.elapsed() > limit {
                return Err(failed_step(stage, format!("step {label}: no presented frame before the limit ({tries} frames tried)")));
            }
        }
        let first_ms = t.elapsed().as_secs_f64() * 1e3;
        let (mut slowest, mut sum) = (0f64, 0f64);
        for _ in 0..AFTER {
            let t = Instant::now();
            stage.frame(shown(), &swap);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            (slowest, sum) = (slowest.max(ms), sum + ms);
        }
        // `D2R_BENCH_STAGE_SETTLE_MS=N`: after the first step, N ms of frames at a 60 Hz pace before the first
        // visit, as a player who looks at the screen before the first click. Without it the first visit follows the
        // first frame after about 0.1 s of frames, before the other stages' windows and heroes can be ready.
        let mut settle = serde_json::Value::Null;
        let settle_ms = std::env::var("D2R_BENCH_STAGE_SETTLE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
        if n == 0 && settle_ms > 0 {
            let pace = Duration::from_micros(16_667);
            let began = Instant::now();
            let (mut frames, mut slowest, mut over, mut over_ms, mut last_over) = (0u32, 0f64, 0u32, 0f64, 0f64);
            while began.elapsed() < Duration::from_millis(settle_ms) {
                let t = Instant::now();
                let cpu0 = cpu_marks();
                stage.frame(shown(), &swap);
                let took = t.elapsed();
                let cpu1 = cpu_marks();
                let ms = took.as_secs_f64() * 1e3;
                frames += 1;
                slowest = slowest.max(ms);
                if ms > 25. {
                    (over, over_ms, last_over) = (over + 1, over_ms + ms, began.elapsed().as_secs_f64() * 1e3);
                    println!("JOINBENCH stage settle frame {frames} took {ms:.0} ms (ended {last_over:.0} ms after the settle began, at t {:.0} ms)", d2r_render::world_limits::t_ms());
                    // Where the frame's time went: a frame thread that ran for little of it either waited for
                    // something or was not given a CPU (the host's busy share tells which).
                    let total = cpu1[3] - cpu0[3];
                    println!("JOINBENCH stage settle frame {frames}: the frame thread ran {:.0} ms of it, this process's threads {:.0} CPU-ms, the host's CPUs {:.0} % busy ({:.0} CPU-ms of {total:.0})",
                        cpu1[0] - cpu0[0], cpu1[1] - cpu0[1], if total > 0. { 100. * (1. - (cpu1[2] - cpu0[2]) / total) } else { 0. }, total - (cpu1[2] - cpu0[2]));
                }
                if took < pace {
                    std::thread::sleep(pace - took);
                }
            }
            println!("JOINBENCH stage settle after the first step: {frames} frames in {settle_ms} ms at a 60 Hz pace, slowest {slowest:.0} ms, {over} frames over 25 ms ({over_ms:.0} ms in them, the last ended {last_over:.0} ms after the settle began)");
            settle = serde_json::json!({ "ms": settle_ms, "frames": frames, "slowest_ms": slowest, "over_25ms": over, "over_25ms_sum": over_ms, "last_over_at_ms": last_over });
        }
        let act = who.map(|i| roster[i].1.map_or(1, |a| a + 1));
        println!("JOINBENCH stage step {n} {label} at {at:.3} s: first presented frame after {first_ms:.0} ms ({tries} calls), the {AFTER} frames after it {sum:.0} ms in all, slowest {slowest:.0} ms{}",
            act.map_or(String::new(), |a| format!(" (act {a})")));
        let mut png = None;
        if let Some(dir) = out {
            let path = dir.join(format!("stage-{n}-{label}.png"));
            match dump(&path) {
                Ok(()) => png = Some(path.display().to_string()),
                Err(e) => println!("JOINBENCH stage step {label}: frame dump failed: {e}"),
            }
        }
        rows.push(serde_json::json!({ "step": label, "act": act, "at_s": at, "first_ms": first_ms, "calls": tries, "after_frames": AFTER, "after_ms": sum, "slowest_after_ms": slowest, "png": png, "settle": settle }));
    }
    let first_frame_s = rows.first().map_or(0.0, |r| r["at_s"].as_f64().unwrap_or(0.0) + r["first_ms"].as_f64().unwrap_or(0.0) / 1e3);
    let t1 = Instant::now();
    stage.close_headless()?;
    Ok(serde_json::json!({ "open_s": opened, "first_frame_s": first_frame_s, "close_s": t1.elapsed().as_secs_f32(), "roster": roster.iter().map(|r| serde_json::json!([r.0, r.1])).collect::<Vec<_>>(), "steps": rows }))
}

/// `d2r-client join-bench --stage --late` starts with an empty PvPGN roster, then adds a Sorceress
/// (class 1, flags 0x61 and 0xFF in all 11 appearance and colour slots). Wait for the hero to draw
/// at character select before the lobby captures it. All stages must present without faults. Save PNGs
/// `late-<n>-<step>.png` at 1920x1080 in `out`.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
#[cfg(d2r_world_host)]
pub fn stage_late_bench(limit: std::time::Duration, out: &std::path::Path) -> Result<serde_json::Value, String> {
    use super::stage::{LobbyView, LobbyWho, Shown, StageState};
    use std::time::{Duration, Instant};
    const NAME: &str = "PleaseWork";
    const AFTER: u32 = 30;
    let mut stage = StageState::new();
    let t0 = Instant::now();
    stage.first_shown(None);
    stage.want(&[], [W, H]);
    while !stage.poll() {
        if t0.elapsed() > limit {
            std::mem::forget(stage);
            return Err(format!("the stage did not open in {limit:?}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let opened = t0.elapsed().as_secs_f32();
    let (_, device, queue, _) = stage.gpu().ok_or("no stage device")?;
    let swap = bench_swap(&device);
    let new = super::worker::Look { name: NAME.into(), class: 1, appearance: [0xFF; 11], colors: [0xFF; 11], worn: Vec::new(), native_terror: None, confirmed_act: None };
    let lobby_views = [LobbyView { view: 0, rect: [160., 140., 420., 760.], who: LobbyWho::Own(NAME) }];
    let mut rows = vec![];
    for (n, label) in ["create", "select", "lobby", "select-again"].into_iter().enumerate() {
        if label == "select" {
            // The realm's character list after the create (MCP_CHARLIST2 with the d2cs statstring).
            stage.sync_lobby_roster(std::slice::from_ref(&new));
        }
        let shown = || match label {
            "create" => Shown::Create(Some(1)),
            "lobby" => Shown::Lobby(&lobby_views),
            _ => Shown::Select(Some((NAME, None))),
        };
        let t = Instant::now();
        let (mut frames, mut presented, mut hero_frames) = (0u32, 0u32, 0u32);
        loop {
            frames += 1;
            let drawn = stage.frame(shown(), &swap);
            if stage.content_fault().is_some() {
                return Err(failed_step(stage, format!("step {label}: stage content fault after {frames} frames")));
            }
            presented += u32::from(drawn);
            let hero = !label.starts_with("select") || stage.select_hero().is_some();
            hero_frames += u32::from(drawn && hero);
            if hero_frames > AFTER {
                break;
            }
            if t.elapsed() > limit {
                return Err(failed_step(stage, format!("step {label}: {presented} presented frames, {hero_frames} with the hero, in {frames} frames before the limit")));
            }
            if !drawn {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let path = out.join(format!("late-{n}-{label}.png"));
        let png = match bench_dump(&device, &queue, &swap, &path) {
            Ok(()) => Some(path.display().to_string()),
            Err(e) => {
                println!("JOINBENCH late step {label}: frame dump failed: {e}");
                None
            }
        };
        let ms = t.elapsed().as_secs_f64() * 1e3;
        println!("JOINBENCH late step {n} {label}: {frames} frames ({presented} presented, {hero_frames} with the hero) in {ms:.0} ms, no stage fault, hero slot {:?}", stage.select_hero());
        rows.push(serde_json::json!({ "step": label, "frames": frames, "presented": presented, "hero_frames": hero_frames, "ms": ms, "hero_slot": stage.select_hero(), "png": png }));
    }
    stage.close_headless()?;
    Ok(serde_json::json!({ "open_s": opened, "character": { "name": NAME, "class": 1, "flags": "0x61", "appearance": "ff x11", "colors": "ff x11" }, "steps": rows, "content_fault": serde_json::Value::Null }))
}

/// Character select of the fixture Sorceress on the shared app
/// device, as the realm window holds it when the player clicks Play.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
#[cfg(d2r_world_host)]
pub struct WarmStage {
    stage: super::stage::BenchStage,
    swap: wgpu::Texture,
    name: String,
    /// The fixture character's MCP class.
    pub class: u8,
}

#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
#[cfg(d2r_world_host)]
impl WarmStage {
    pub fn open(
        appearance: [u8; 11],
        gpu: &std::sync::Arc<d2r_render::world_host::app_device::AppGpu>,
        retained: &std::sync::Arc<d2r_render::world_host::app_device::ImmutableRetention>,
    ) -> Result<Self, String> {
        let row = fixture().rows[0].0.clone();
        let look = super::worker::Look { name: row.name.clone(), class: row.class, appearance, colors: [0xFF; 11], worn: Vec::new(), native_terror: None, confirmed_act: None };
        let stage = super::stage::BenchStage::open(&[look], [W, H], gpu, retained)?;
        let swap = gpu.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("join-bench warm stage swap"),
            size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        Ok(Self { stage, swap, name: row.name, class: row.class })
    }

    /// One character select frame; true when it was presented.
    pub fn frame(&mut self) -> Result<bool, String> {
        self.stage.frame(&self.name, &self.swap)
    }

    pub fn close(
        self,
        gpu: &std::sync::Arc<d2r_render::world_host::app_device::AppGpu>,
        retained: &std::sync::Arc<d2r_render::world_host::app_device::ImmutableRetention>,
    ) -> Result<(), String> {
        let Self { stage, swap, .. } = self;
        drop(swap);
        stage.close(gpu, retained)
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> isize;
    fn GetCurrentProcess() -> isize;
    fn GetThreadTimes(t: isize, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetProcessTimes(p: isize, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetSystemTimes(idle: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
}

/// CPU time so far in ms: this thread, this process, the host's idle time and the host's
/// total (all CPUs, idle included). Without the Win32 clocks (not Windows) every mark is zero, so the bench
/// reports no CPU share.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
#[cfg(not(windows))]
fn cpu_marks() -> [f64; 4] {
    [0.0; 4]
}

/// CPU time so far in ms: this thread, this process, the host's idle time and the host's
/// total (all CPUs, idle included).
#[cfg(windows)]
fn cpu_marks() -> [f64; 4] {
    let (mut c, mut e, mut tk, mut tu, mut pk, mut pu, mut idle, mut sk, mut su) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    // SAFETY: documented kernel32 calls on the current thread and process; a FILETIME is two little-endian u32 (one
    // u64 here). The host's kernel time includes its idle time.
    unsafe {
        GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut tk, &mut tu);
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut pk, &mut pu);
        GetSystemTimes(&mut idle, &mut sk, &mut su);
    }
    [(tk + tu) as f64 / 1e4, (pk + pu) as f64 / 1e4, idle as f64 / 1e4, (sk + su) as f64 / 1e4]
}
