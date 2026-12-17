//! Headless end-to-end of a hand-built Wasm module driving the HUD, panel and telemetry services without a window.

#![cfg(feature = "world")]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use d2_mod::hooks::enter_dispatch_caller;
use d2_mod::net::builtin_wire::combat_telemetry::{encode_buff_timers, encode_damage_batches, HitEvent, STREAM_BUFFS, STREAM_DAMAGE};
use d2_mod::net::StateTimer;
use d2_mod::plugin::{CAP_HUD, CAP_PANEL, CAP_TELEMETRY, SIDE_CLIENT};
use d2_mod::ui_abi::{
    Anchor, AnchoredPos, ClearLayer, ClosePanel, FloatAnchor, FloatText, HudCommand, OpenPanel, PanelEvent, PanelEventKind, PanelNode, PanelRow,
    SetLayer, SetPanelRows, SetPanelTree, SpawnFloats, TextAlign, UiAbiCodec, SVC_HUD_CLEAR_LAYER, SVC_HUD_SET_LAYER, SVC_HUD_SPAWN_FLOAT,
    SVC_UI_PANEL_CLOSE, SVC_UI_PANEL_SET_ROWS,
};
use d2_mod::{HookFlow, LifecycleWorldEnter, LifecycleWorldEnterPayload, ModChannelMap, Phase, SerializedHookOutcome};
use d2r_client_core::hero_speech::hooked_subtitle;
use d2r_client_core::mods::combat_telemetry::TelemetryHandle;
use d2r_client_core::mods::{self, ModsStartupConfig};
use d2r_client_core::play::mod_net::{self, ModNetSessionGuard};
use d2r_client_core::ui::mod_hud_bridge::{global_host, HudFrame, HudHost, UNATTRIBUTED_PLUGIN_ID};
use d2r_client_core::ui::mod_panel_bridge::PanelHost;
use d2r_ui::assets::Assets;
use d2r_ui::draw::raster;
use d2r_ui::mod_hud::AnchorRects;
use d2r_ui::text::Fonts;
use d2r_ui::ui::{Input, Ui, UiState};

const TELEMETRY_CHANNEL: u16 = 1;
const WASM_CHANNEL: u16 = 2;
const NOTE: &[u8] = b"mod local data";
const PANEL: &str = "probe.panel";
const WINDOW: (u32, u32) = (1920, 1080);

const REWRITE: &str = r#"{"voice_key":null,"text":"[rewritten]","speaker":null,"duration_ms":0,"suppress":false}"#;
const SUPPRESS: &str = r#"{"voice_key":null,"text":"[hidden]","speaker":null,"duration_ms":0,"suppress":true}"#;

/// The hook-and-service state is process-wide, so the tests of this file take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn sleb(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0) {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn name(out: &mut Vec<u8>, text: &str) {
    uleb(out, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
}

fn section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    uleb(out, body.len() as u64);
    out.extend_from_slice(body);
}

/// One instruction sequence of the guest, built by chaining.
#[derive(Clone, Default)]
struct Code(Vec<u8>);

#[derive(Clone, Copy)]
enum Arg {
    Const(i32),
    Local(u8),
}

impl Code {
    fn i32c(mut self, value: i32) -> Self {
        self.0.push(0x41);
        sleb(&mut self.0, i64::from(value));
        self
    }

    fn i64c(mut self, value: i64) -> Self {
        self.0.push(0x42);
        sleb(&mut self.0, value);
        self
    }

    fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    fn call(mut self, func: u32) -> Self {
        self.0.push(0x10);
        uleb(&mut self.0, u64::from(func));
        self
    }

    fn arg(self, arg: Arg) -> Self {
        match arg {
            Arg::Const(value) => self.i32c(value),
            Arg::Local(index) => self.raw(&[0x20, index]),
        }
    }

    fn then(mut self, other: Code) -> Self {
        self.0.extend(other.0);
        self
    }
}

const REGISTER_HOOK: u32 = 0;
const DISPATCH_HOOK: u32 = 1;
const HOST_INFO: u32 = 2;
const READ_MOD_FILE: u32 = 3;
const AFTER: i32 = 2;
const BEFORE: i32 = 0;
const STORE32: [u8; 3] = [0x36, 0x02, 0x00];
const DROP: [u8; 1] = [0x1A];

/// Read-only data segment of the guest, addressed from `DATA_BASE`.
struct Data(Vec<u8>);

const DATA_BASE: usize = 0x2000;

impl Data {
    fn add(&mut self, bytes: &[u8]) -> (i32, i32) {
        let at = DATA_BASE + self.0.len();
        self.0.extend_from_slice(bytes);
        (at as i32, bytes.len() as i32)
    }
}

fn register(hook: (i32, i32), phase: i32, callback: i32) -> Code {
    Code::default().i32c(hook.0).i32c(hook.1).i32c(phase).i32c(0).i32c(callback).call(REGISTER_HOOK).raw(&DROP)
}

fn dispatch(hook: (i32, i32), payload: (Arg, Arg)) -> Code {
    Code::default().i32c(hook.0).i32c(hook.1).arg(payload.0).arg(payload.1).i32c(0).i32c(0).call(DISPATCH_HOOK).raw(&DROP)
}

/// `callback == id` selects `body`, which leaves an `i64` result; the last arm answers `0` (payload unchanged).
fn select(arms: &[(i32, Code)]) -> Code {
    match arms.split_first() {
        None => Code::default().i64c(0),
        Some(((id, body), rest)) => Code::default()
            .raw(&[0x20, 0])
            .i32c(*id)
            .raw(&[0x46, 0x04, 0x7E])
            .then(body.clone())
            .raw(&[0x05])
            .then(select(rest))
            .raw(&[0x0B]),
    }
}

fn function(code: Code) -> Vec<u8> {
    let mut body = vec![0x00];
    body.extend(code.0);
    body.push(0x0B);
    let mut out = Vec::new();
    uleb(&mut out, body.len() as u64);
    out.extend(body);
    out
}

fn layer_request() -> Vec<u8> {
    let rect = HudCommand::Rect { pos: AnchoredPos::new(Anchor::TopLeft, 10.0, 10.0), w: 100.0, h: 50.0, fill: 0xFF00_00FF, border: 0, border_width: 0.0 };
    let text = HudCommand::Text { pos: AnchoredPos::new(Anchor::TopLeft, 12.0, 12.0), text: "BUFFS".to_owned(), rgba: 0xFFFF_FFFF, pt: 24.0, align: TextAlign::Left };
    SetLayer { layer_id: "buffs".to_owned(), commands: vec![rect, text] }.encode().unwrap()
}

fn float_request() -> Vec<u8> {
    let float = FloatText { anchor: FloatAnchor::World { x: 3.0, y: 4.0 }, text: "-12".to_owned(), rgba: 0xFFFF_00FF, pt: 24.0, ttl_ms: 1000, rise: 20.0 };
    SpawnFloats::single(float).encode().unwrap()
}

fn panel_tree() -> SetPanelTree {
    SetPanelTree {
        panel_id: PANEL.to_owned(),
        root: PanelNode::Window {
            id: "w".to_owned(),
            title: "Probe".to_owned(),
            w: 300.0,
            h: 200.0,
            children: vec![
                PanelNode::List { id: "l".to_owned(), virtual_count: 2, search: false, row_height: 16.0 },
                PanelNode::Button { id: "b".to_owned(), label: "Go".to_owned(), enabled: true },
            ],
        },
    }
}

fn panel_rows() -> SetPanelRows {
    let row = |index, text: &str| PanelRow { index, text: text.to_owned(), sprite: None, rgba: 0xFFFF_FFFF };
    SetPanelRows { panel_id: PANEL.to_owned(), list_id: "l".to_owned(), rows: vec![row(0, "first"), row(1, "second")] }
}

/// The guest module: hooks telemetry, panel and subtitle events, reports host results to probes and drives the HUD and panel services.
fn guest(subtitle_reply: &str) -> Vec<u8> {
    let mut data = Data(Vec::new());
    let timers_hook = data.add(b"mod:combat-telemetry.buff_timers");
    let damage_hook = data.add(b"mod:combat-telemetry.damage");
    let panel_event_hook = data.add(b"ui.panel.event");
    let subtitle_hook = data.add(b"ui.subtitle");
    let drive_hook = data.add(b"mod:probe.drive");
    let probe_info = data.add(b"mod:probe.host_info");
    let probe_info_net = data.add(b"mod:probe.host_info_net");
    let probe_read_ok = data.add(b"mod:probe.read_ok");
    let probe_read_err = data.add(b"mod:probe.read_err");
    let probe_timers = data.add(b"mod:probe.timers");
    let probe_damage = data.add(b"mod:probe.damage");
    let probe_panel_event = data.add(b"mod:probe.panel_event");
    let (set_layer, spawn_float) = (data.add(SVC_HUD_SET_LAYER.as_bytes()), data.add(SVC_HUD_SPAWN_FLOAT.as_bytes()));
    let (panel_open, panel_tree_svc) = (data.add(b"mod:ui.panel.open"), data.add(b"mod:ui.panel.set_tree"));
    let (panel_rows_svc, panel_close) = (data.add(b"mod:ui.panel.set_rows"), data.add(b"mod:ui.panel.close"));
    let subscribe_hook = data.add(b"mod:combat-telemetry.subscribe");
    let subscribe = data.add(&[1, STREAM_BUFFS | STREAM_DAMAGE]);
    let layer = data.add(&layer_request());
    let float = data.add(&float_request());
    let open = data.add(&OpenPanel { panel_id: PANEL.to_owned() }.encode().unwrap());
    let tree = data.add(&panel_tree().encode().unwrap());
    let rows = data.add(&panel_rows().encode().unwrap());
    let close = data.add(&ClosePanel { panel_id: PANEL.to_owned() }.encode().unwrap());
    let note_path = data.add(b"data/note.txt");
    let bad_paths = [data.add(b"../secret.txt"), data.add(b"data/../../secret.txt"), data.add(b"data/missing.txt"), data.add(b"data\\note.txt"), data.add(b"/etc/passwd")];
    let subtitle = data.add(subtitle_reply.as_bytes());

    let konst = |(ptr, len): (i32, i32)| (Arg::Const(ptr), Arg::Const(len));
    let mut init = Code::default();
    for (hook, phase, id) in [(timers_hook, AFTER, 1), (damage_hook, AFTER, 2), (panel_event_hook, AFTER, 3), (subtitle_hook, BEFORE, 4), (drive_hook, AFTER, 5)] {
        init = init.then(register(hook, phase, id));
    }
    init = init.i32c(0x110).i32c(0x100).i32c(14).call(HOST_INFO).raw(&STORE32);
    init = init.then(dispatch(probe_info, (Arg::Const(0x100), Arg::Const(20))));
    init = init.i32c(0x300).i32c(note_path.0).i32c(note_path.1).i32c(0x304).i32c(64).call(READ_MOD_FILE).raw(&STORE32);
    init = init.then(dispatch(probe_read_ok, (Arg::Const(0x300), Arg::Const(4 + NOTE.len() as i32))));
    for (index, path) in bad_paths.iter().enumerate() {
        init = init.i32c(0x400 + 4 * index as i32).i32c(path.0).i32c(path.1).i32c(0x500).i32c(64).call(READ_MOD_FILE).raw(&STORE32);
    }
    init = init.then(dispatch(probe_read_err, (Arg::Const(0x400), Arg::Const(4 * bad_paths.len() as i32))));
    init = init.then(dispatch(subscribe_hook, konst(subscribe)));

    let echo = |probe| dispatch(probe, (Arg::Local(1), Arg::Local(2)));
    let drive = Code::default()
        .raw(&[0x20, 1, 0x2D, 0x00, 0x00, 0x45, 0x04, 0x7E])
        .then(dispatch(panel_open, konst(open)))
        .then(dispatch(panel_tree_svc, konst(tree)))
        .then(dispatch(panel_rows_svc, konst(rows)))
        .i64c(0)
        .raw(&[0x05])
        .then(dispatch(panel_close, konst(close)))
        .i64c(0)
        .raw(&[0x0B]);
    let invoke = select(&[
        (1, echo(probe_timers).then(dispatch(set_layer, konst(layer))).i64c(0)),
        (2, echo(probe_damage).then(dispatch(spawn_float, konst(float))).i64c(0)),
        (3, echo(probe_panel_event).i64c(0)),
        (4, Code::default().i64c((i64::from(subtitle.0) << 32) | i64::from(subtitle.1))),
        (5, drive),
    ]);
    let net = Code::default()
        .i32c(0x610)
        .i32c(0x600)
        .i32c(14)
        .call(HOST_INFO)
        .raw(&STORE32)
        .then(dispatch(probe_info_net, (Arg::Const(0x600), Arg::Const(20))))
        .i32c(0);

    let mut wasm = b"\0asm\x01\0\0\0".to_vec();
    let mut types = vec![8];
    types.extend_from_slice(&[0x60, 5, 0x7F, 0x7F, 0x7F, 0x7F, 0x7F, 1, 0x7E]);
    types.extend_from_slice(&[0x60, 6, 0x7F, 0x7F, 0x7F, 0x7F, 0x7F, 0x7F, 1, 0x7F]);
    types.extend_from_slice(&[0x60, 2, 0x7F, 0x7F, 1, 0x7F]);
    types.extend_from_slice(&[0x60, 4, 0x7F, 0x7F, 0x7F, 0x7F, 1, 0x7F]);
    types.extend_from_slice(&[0x60, 1, 0x7F, 1, 0x7F]);
    types.extend_from_slice(&[0x60, 0, 0]);
    types.extend_from_slice(&[0x60, 3, 0x7F, 0x7F, 0x7F, 1, 0x7E]);
    types.extend_from_slice(&[0x60, 4, 0x7F, 0x7F, 0x7F, 0x7F, 1, 0x7F]);
    section(&mut wasm, 1, &types);
    let mut imports = vec![4];
    for (import, ty) in [("register_hook", 0u8), ("dispatch_hook", 1), ("host_info", 2), ("read_mod_file", 3)] {
        name(&mut imports, "d2r_host");
        name(&mut imports, import);
        imports.extend_from_slice(&[0x00, ty]);
    }
    section(&mut wasm, 2, &imports);
    section(&mut wasm, 3, &[4, 4, 5, 6, 7]);
    section(&mut wasm, 5, &[1, 0x00, 2]);
    let mut exports = vec![5];
    name(&mut exports, "memory");
    exports.extend_from_slice(&[0x02, 0]);
    for (export, index) in [("d2r_mod_alloc", 4u8), ("d2r_mod_init", 5), ("d2r_mod_invoke", 6), ("d2r_mod_on_net_message", 7)] {
        name(&mut exports, export);
        exports.extend_from_slice(&[0x00, index]);
    }
    section(&mut wasm, 7, &exports);
    let mut code = vec![4];
    for body in [Code::default().i32c(0x8000), init, invoke, net] {
        code.extend(function(body));
    }
    section(&mut wasm, 10, &code);
    let mut segment = vec![1, 0x00, 0x41];
    sleb(&mut segment, DATA_BASE as i64);
    segment.push(0x0B);
    uleb(&mut segment, data.0.len() as u64);
    segment.extend_from_slice(&data.0);
    section(&mut wasm, 11, &segment);
    wasm
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("hud-e2e-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Seen = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// One client mod startup over a generic mods directory: `combat-telemetry` plus the hand-built guest `plugin`.
struct Env {
    _serial: MutexGuard<'static, ()>,
    _session: ModNetSessionGuard,
    root: TempDir,
    plugin: &'static str,
    seen: Seen,
}

const PROBES: [&str; 7] = ["host_info", "host_info_net", "read_ok", "read_err", "timers", "damage", "panel_event"];

impl Env {
    fn start(plugin: &'static str, subtitle_reply: &str) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        mods::shutdown("previous test");
        let root = TempDir::new();
        let telemetry = root.path().join("combat-telemetry");
        fs::create_dir_all(&telemetry).unwrap();
        fs::write(telemetry.join("mod.toml"), "id = \"combat-telemetry\"\nname = \"Telemetry\"\nversion = \"1.0.0\"\nrequired = false\nbuiltin_plugin = \"combat-telemetry\"\n").unwrap();
        let package = root.path().join(plugin);
        fs::create_dir_all(package.join("data")).unwrap();
        let manifest = format!(
            "id = \"{plugin}\"\nname = \"Probe {plugin}\"\nversion = \"1.0.0\"\nrequired = false\nwasm_module = \"client.wasm\"\ndependencies = [\"combat-telemetry\"]\ncapabilities = [\"hud\", \"panel\", \"telemetry\"]\n"
        );
        fs::write(package.join("mod.toml"), manifest).unwrap();
        fs::write(package.join("client.wasm"), guest(subtitle_reply)).unwrap();
        fs::write(package.join("data/note.txt"), NOTE).unwrap();
        fs::write(root.path().join("secret.txt"), b"outside the mod directory").unwrap();

        let mut channels = ModChannelMap::new();
        channels.insert_exact(TELEMETRY_CHANNEL, "combat-telemetry").unwrap();
        channels.insert_exact(WASM_CHANNEL, plugin).unwrap();
        let session = ModNetSessionGuard::activate(channels);

        let seen: Seen = Arc::default();
        let hooks = d2_mod::global_hooks();
        hooks.deregister_plugin("e2e-probe");
        for probe in PROBES {
            let sink = Arc::clone(&seen);
            hooks.register_serialized(format!("mod:probe.{probe}"), "e2e-probe", Phase::Replace, 0, move |bytes| {
                sink.lock().unwrap().push((probe.to_owned(), bytes.to_vec()));
                Ok(SerializedHookOutcome::Unchanged(HookFlow::Continue))
            });
        }

        let enabled = mods::initialize(&ModsStartupConfig { dir: Some(root.path().to_path_buf()), disabled: false }).expect("the mods start");
        let diagnostics = mods::diagnostics_snapshot();
        assert!(diagnostics.load_errors.is_empty(), "no mod failed to load: {:?}", diagnostics.load_errors);
        assert!(diagnostics.runtime_errors.is_empty(), "no mod failed at run time: {:?}", diagnostics.runtime_errors);
        let enabled: Vec<&str> = enabled.iter().map(|id| id.as_str()).collect();
        assert!(enabled.contains(&"combat-telemetry") && enabled.contains(&plugin), "{enabled:?}");
        Self { _serial: serial, _session: session, root, plugin, seen }
    }

    fn seen(&self, probe: &str) -> Vec<Vec<u8>> {
        self.seen.lock().unwrap().iter().filter(|(name, _)| name == probe).map(|(_, bytes)| bytes.clone()).collect()
    }

    fn json(&self, probe: &str) -> Vec<serde_json::Value> {
        self.seen(probe).iter().map(|bytes| serde_json::from_slice(bytes).expect("a JSON hook payload")).collect()
    }

    fn enter_world(&self) {
        d2_mod::global_hooks().dispatch::<LifecycleWorldEnter>(&mut LifecycleWorldEnterPayload { area_id: 1, act: 0, difficulty: 0 });
    }

    /// Delivers one server telemetry payload through the same router the live session uses.
    fn server_frame(&self, payload: &[u8]) {
        mod_net::dispatch_s2c_message(TELEMETRY_CHANNEL, payload);
    }

    fn outbound_on(&self, channel: u16) -> Vec<Vec<u8>> {
        mod_net::drain_outbound_messages().into_iter().filter(|m| m.channel_id == channel).map(|m| m.payload).collect()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        mods::shutdown("hud e2e");
        for id in [self.plugin, "combat-telemetry", UNATTRIBUTED_PLUGIN_ID, "other-plugin"] {
            mods::teardown_plugin(id);
        }
        d2_mod::global_hooks().deregister_plugin("e2e-probe");
        mod_net::drain_outbound_messages();
    }
}

fn timers_frame() -> Vec<u8> {
    encode_buff_timers(5, &[StateTimer { state: 9, remaining_frames: 100 }]).remove(0)
}

fn damage_frame() -> Vec<u8> {
    let hit = HitEvent { victim_guid: 5, phys: 12, fire: 3, hit_flags: 0x20, ..HitEvent::default() };
    encode_damage_batches(&[&hit]).remove(0)
}

fn call(service: &str, request: &mut Vec<u8>) -> Result<(), String> {
    let report = d2_mod::global_hooks().dispatch_serialized(service, request);
    report.errors.first().map_or(Ok(()), |error| Err(error.message.clone()))
}

fn drive(step: u8) {
    d2_mod::global_hooks().dispatch_serialized("mod:probe.drive", &mut vec![step]);
}

/// A CPU render target for `HudHost::draw` with a synthetic one-glyph font, so no game files are needed.
struct Gfx {
    assets: Assets,
    fonts: Fonts,
}

const BACKDROP: [u8; 4] = [40, 40, 40, 255];

impl Gfx {
    fn new() -> Self {
        let assets = Assets::synthetic(Default::default(), vec![box_font()], HashMap::new());
        let fonts = Fonts::new(&assets).expect("the synthetic font loads");
        Self { assets, fonts }
    }

    fn render(&mut self, host: &HudHost, now_ms: u64) -> Vec<u8> {
        let (w, h) = WINDOW;
        let input = Input::default();
        let mut state = UiState::default();
        let list = {
            let mut ui = Ui::new(&self.assets, &mut self.fonts, &input, &mut state, w, h);
            assert_eq!(ui.scale, 0.5, "layout units are half pixels at 1920x1080");
            let anchors = AnchorRects::for_ui(&ui);
            host.draw(&mut ui, &anchors, &|x, y| Some([x * 100.0, y * 100.0]), now_ms);
            ui.finish().0
        };
        let mut pixels = BACKDROP.repeat((w * h) as usize);
        raster(&list, &self.fonts.atlas, &mut pixels, w, h);
        pixels
    }
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * WINDOW.0 + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

fn changed_in(pixels: &[u8], x: std::ops::Range<u32>, y: std::ops::Range<u32>) -> usize {
    x.flat_map(|x| y.clone().map(move |y| (x, y))).filter(|&(x, y)| pixel(pixels, x, y) != BACKDROP).count()
}

fn box_font() -> Vec<u8> {
    fn be16(v: &mut Vec<u8>, x: u16) {
        v.extend(x.to_be_bytes());
    }
    fn be32(v: &mut Vec<u8>, x: u32) {
        v.extend(x.to_be_bytes());
    }
    let mut glyf = Vec::new();
    for x in [1u16, 100, 0, 600, 700, 3, 0] {
        be16(&mut glyf, x);
    }
    glyf.extend([1u8; 4]);
    for x in [100i16, 0, 500, 0, 0, 700, 0, -700] {
        be16(&mut glyf, x as u16);
    }
    let mut loca = Vec::new();
    for x in [0u16, 0, (glyf.len() / 2) as u16] {
        be16(&mut loca, x);
    }
    let mut head = Vec::new();
    for x in [0x0001_0000u32, 0, 0, 0x5F0F_3CF5] {
        be32(&mut head, x);
    }
    for x in [0u16, 1000] {
        be16(&mut head, x);
    }
    head.extend([0u8; 16]);
    for x in [100i16, 0, 600, 700] {
        be16(&mut head, x as u16);
    }
    for x in [0u16, 8, 2, 0, 0] {
        be16(&mut head, x);
    }
    let mut hhea = Vec::new();
    be32(&mut hhea, 0x0001_0000);
    for x in [800i16, -200, 0, 700, 0, 0, 600, 1, 0, 0, 0, 0, 0, 0, 0, 2] {
        be16(&mut hhea, x as u16);
    }
    let mut hmtx = Vec::new();
    for x in [700u16, 0, 700, 100] {
        be16(&mut hmtx, x);
    }
    let mut maxp = Vec::new();
    be32(&mut maxp, 0x0001_0000);
    for x in [2u16, 4, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0] {
        be16(&mut maxp, x);
    }
    let mut cmap = Vec::new();
    for x in [0u16, 1, 3, 1] {
        be16(&mut cmap, x);
    }
    be32(&mut cmap, 12);
    for x in [4u16, 222, 0, 4, 4, 1, 0, 0x7E, 0xFFFF, 0, 0x20, 0xFFFF, 0, 1, 4, 0] {
        be16(&mut cmap, x);
    }
    for _ in 0x20..=0x7E {
        be16(&mut cmap, 1);
    }
    let tables: [(&[u8; 4], Vec<u8>); 7] = [(b"cmap", cmap), (b"glyf", glyf), (b"head", head), (b"hhea", hhea), (b"hmtx", hmtx), (b"loca", loca), (b"maxp", maxp)];
    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000);
    for x in [7u16, 64, 2, 48] {
        be16(&mut out, x);
    }
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        out.extend(*tag);
        be32(&mut out, 0);
        be32(&mut out, offset as u32);
        be32(&mut out, data.len() as u32);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

#[test]
fn host_info_is_the_exact_descriptor_and_read_mod_file_rejects_every_escape() {
    let env = Env::start("probe-hud", REWRITE);
    let expected_caps = CAP_HUD | CAP_PANEL | CAP_TELEMETRY;
    let descriptor = |frame: u64| {
        let mut bytes = vec![1, SIDE_CLIENT];
        bytes.extend_from_slice(&expected_caps.to_le_bytes());
        bytes.extend_from_slice(&frame.to_le_bytes());
        bytes
    };

    let info = &env.seen("host_info")[0];
    assert_eq!(info.len(), 20);
    assert_eq!(info[..14], descriptor(0)[..], "abi, side=client, the manifest capability bitmask and frame 0 at enable");
    assert_eq!(i32::from_le_bytes(info[16..20].try_into().unwrap()), 14, "host_info returns the 14 descriptor bytes");

    let ok = &env.seen("read_ok")[0];
    assert_eq!(i32::from_le_bytes(ok[..4].try_into().unwrap()), NOTE.len() as i32);
    assert_eq!(&ok[4..], NOTE, "a mod-local file is read whole");
    let codes: Vec<i32> = env.seen("read_err")[0].chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect();
    assert_eq!(codes, [-4, -4, -1, -4, -4], "`..`, nested `..`, backslash and absolute paths are rejected, a missing file is -1");
    assert!(env.root.path().join("secret.txt").is_file(), "the escape target exists, so only the guard stopped it");

    assert_eq!(mods::with_manager(|manager| manager.set_frame(777)), Some(()));
    mods::with_manager(|manager| manager.dispatch_net_message("probe-hud", 0, WASM_CHANNEL, &[])).unwrap().unwrap();
    let refreshed = &env.seen("host_info_net")[0];
    assert_eq!(refreshed[..14], descriptor(777)[..], "side and frame refresh on every inbound call");
}

#[test]
fn telemetry_frames_drive_wasm_hud_layers_and_floats_that_render_under_the_authenticated_plugin_id() {
    let env = Env::start("probe-hud", REWRITE);
    let host = global_host();
    env.enter_world();
    let subscribe = env.outbound_on(TELEMETRY_CHANNEL);
    assert!(subscribe.contains(&vec![1, STREAM_BUFFS | STREAM_DAMAGE]), "the guest's subscription reaches the server: {subscribe:?}");
    host.tick(1_000, std::time::Duration::from_millis(16), HudFrame::default());
    assert_eq!(host.layer_count(), 0);

    env.server_frame(&timers_frame());
    env.server_frame(&damage_frame());
    assert_eq!(env.json("timers"), vec![serde_json::json!({"unit": 5, "timers": [{"state": 9, "remaining_frames": 100}]})], "the guest received the re-dispatched buff timers");
    assert_eq!(
        env.json("damage"),
        vec![serde_json::json!({"victim": 5, "hit_flags": 32, "physical": 12, "magic": 0, "fire": 3, "cold": 0, "lightning": 0, "poison": 0})]
    );

    let layers = host.layers();
    assert_eq!(layers.len(), 1);
    assert_eq!((layers[0].plugin_id.as_str(), layers[0].layer_id.as_str()), ("probe-hud", "buffs"), "the layer belongs to the authenticated Wasm id, not the telemetry builtin");
    assert_eq!(host.plugin_float_count("probe-hud"), 1);
    assert_eq!(host.plugin_float_count("combat-telemetry"), 0);
    assert_eq!(host.float_count(), 1);

    let mut gfx = Gfx::new();
    let shown = gfx.render(host, 1_100);
    assert_eq!(pixel(&shown, 52, 27), [255, 0, 0, 255], "the retained rectangle layer is drawn");
    assert_eq!(pixel(&shown, 400, 300), BACKDROP, "and nothing else");
    assert!(changed_in(&shown, 250..360, 330..420) > 0, "the damage float rises from its world anchor");
    let later = gfx.render(host, 1_000 + 1_000 + 50);
    assert_eq!(changed_in(&later, 250..360, 300..420), 0, "the float is gone once its lifetime ended");
    assert_eq!(pixel(&later, 52, 27), [255, 0, 0, 255], "the layer stays");
    assert_eq!(host.float_count(), 0);

    let native_layer = || {
        let rect = HudCommand::Rect { pos: AnchoredPos::new(Anchor::TopLeft, 0.0, 0.0), w: 4.0, h: 4.0, fill: 0x00FF_00FF, border: 0, border_width: 0.0 };
        SetLayer { layer_id: "native".to_owned(), commands: vec![rect] }.encode().unwrap()
    };
    call(SVC_HUD_SET_LAYER, &mut native_layer()).unwrap();
    {
        let _caller = enter_dispatch_caller("other-plugin");
        call(SVC_HUD_SET_LAYER, &mut native_layer()).unwrap();
        let mut clear = ClearLayer { layer_id: "buffs".to_owned() }.encode().unwrap();
        call(SVC_HUD_CLEAR_LAYER, &mut clear).unwrap();
    }
    let owners: Vec<(String, String)> = host.layers().into_iter().map(|l| (l.plugin_id, l.layer_id)).collect();
    assert!(owners.contains(&(UNATTRIBUTED_PLUGIN_ID.to_owned(), "native".to_owned())), "a call outside any caller scope is unattributed: {owners:?}");
    assert!(owners.contains(&("other-plugin".to_owned(), "native".to_owned())));
    assert!(owners.contains(&("probe-hud".to_owned(), "buffs".to_owned())), "another plugin cannot clear the guest's layer");
}

#[test]
fn panel_services_ui_events_and_close_round_trip_under_the_wasm_owner() {
    let env = Env::start("probe-hud", REWRITE);
    let panels = mods::panel_host();
    assert!(!panels.is_open(PANEL));

    drive(0);
    assert!(panels.is_open(PANEL));
    assert_eq!(panels.owner_of(PANEL).as_deref(), Some("probe-hud"), "the panel is owned by the authenticated Wasm id");
    assert_eq!(panels.open_panels("probe-hud"), vec![PANEL.to_owned()]);
    let shown = panels
        .with_panel(PANEL, |view| (view.owner().to_owned(), view.tree().cloned(), view.row_count("l"), view.rows("l", 0..2).map(|r| r.text.clone()).collect::<Vec<_>>()))
        .expect("the panel exists");
    assert_eq!(shown.0, "probe-hud");
    assert_eq!(shown.1.as_ref(), Some(&panel_tree().root));
    assert_eq!((shown.2, shown.3), (2, vec!["first".to_owned(), "second".to_owned()]));

    let hooks = d2_mod::global_hooks();
    let click = PanelEvent { panel_id: PANEL.to_owned(), kind: PanelEventKind::ButtonClick { node_id: "b".to_owned() } };
    assert!(panels.dispatch_event(hooks, click), "the guest handles its own panel event");
    assert_eq!(
        env.json("panel_event"),
        vec![serde_json::json!({"event": {"panel_id": PANEL, "kind": {"type": "button_click", "node_id": "b"}}})],
        "ui.panel.event reaches the owning Wasm plugin"
    );
    assert!(!panels.dispatch_event(hooks, PanelEvent { panel_id: "unknown.panel".to_owned(), kind: PanelEventKind::Close }), "an event for a panel that is not open is not consumed");

    let mut intrusion = panel_rows().encode().unwrap();
    assert!(call(SVC_UI_PANEL_SET_ROWS, &mut intrusion).is_err(), "a call with no authenticated caller cannot touch a panel");
    {
        let _caller = enter_dispatch_caller("other-plugin");
        let mut close = ClosePanel { panel_id: PANEL.to_owned() }.encode().unwrap();
        assert!(call(SVC_UI_PANEL_CLOSE, &mut close).is_err(), "another plugin cannot close the guest's panel");
    }
    assert_eq!(panels.owner_of(PANEL).as_deref(), Some("probe-hud"));

    drive(1);
    assert!(!panels.is_open(PANEL), "the guest closes its own panel");
    drive(0);
    assert!(panels.dispatch_event(hooks, PanelEvent { panel_id: PANEL.to_owned(), kind: PanelEventKind::Close }));
    assert!(!panels.is_open(PANEL), "a Close event closes the panel before it is delivered");
    assert_eq!(env.json("panel_event").len(), 2);
}

#[test]
fn disabling_the_wasm_plugin_tears_down_layers_floats_panels_and_the_telemetry_subscription() {
    let env = Env::start("probe-hud", REWRITE);
    let (host, panels, telemetry) = (global_host(), mods::panel_host(), mods::telemetry_handle());
    env.enter_world();
    env.outbound_on(TELEMETRY_CHANNEL);
    let _ = (mods::reap_disabled_plugins(), mods::reap_disabled_plugins());

    env.server_frame(&timers_frame());
    env.server_frame(&damage_frame());
    drive(0);
    assert_eq!((host.layer_count(), host.plugin_float_count("probe-hud"), panels.is_open(PANEL)), (1, 1, true));
    assert_eq!(telemetry.active_streams(), STREAM_BUFFS | STREAM_DAMAGE);
    assert_eq!(telemetry.remove_subscriber("service"), STREAM_BUFFS | STREAM_DAMAGE, "the guest subscribed under its own id, not the anonymous service key");

    let generation = mods::mod_state_generation();
    mods::with_manager(|manager| manager.disable_mod("probe-hud")).unwrap().expect("the guest disables cleanly");
    assert!(mods::mod_state_generation() > generation, "the disable is a counted transition");
    assert!(mods::reap_disabled_plugins().is_empty(), "the disable already tore the plugin down, the frame reap finds nothing left");
    assert_eq!((host.layer_count(), host.float_count(), panels.is_open(PANEL)), (0, 0, false), "layers, floats and panels are gone");
    assert!(panels.open_panels("probe-hud").is_empty());
    assert_eq!(telemetry.active_streams(), 0, "the telemetry subscription is dropped");
    assert!(env.outbound_on(TELEMETRY_CHANNEL).contains(&vec![1, 0]), "and the server is told to stop streaming");
    assert!(!d2_mod::global_hooks().has_hooks("mod:combat-telemetry.buff_timers"), "the guest's hooks are deregistered");

    let seen = env.seen("timers").len();
    env.server_frame(&timers_frame());
    env.server_frame(&damage_frame());
    assert_eq!((env.seen("timers").len(), host.layer_count(), host.float_count()), (seen, 0, 0), "later telemetry reaches nobody");
}

fn show_everything(env: &Env) -> (&'static HudHost, PanelHost, TelemetryHandle) {
    let (host, panels, telemetry) = (global_host(), mods::panel_host(), mods::telemetry_handle());
    env.enter_world();
    env.outbound_on(TELEMETRY_CHANNEL);
    env.server_frame(&timers_frame());
    env.server_frame(&damage_frame());
    drive(0);
    assert_eq!((host.layer_count(), host.plugin_float_count("probe-hud"), panels.is_open(PANEL)), (1, 1, true));
    assert_eq!(telemetry.active_streams(), STREAM_BUFFS | STREAM_DAMAGE);
    (host, panels, telemetry)
}

#[test]
fn disabling_the_last_enabled_plugin_tears_everything_down_before_the_next_frame() {
    let env = Env::start("probe-hud", REWRITE);
    let (host, panels, telemetry) = show_everything(&env);
    let generation = mods::mod_state_generation();

    mods::with_manager(|manager| manager.disable_all()).unwrap();
    assert!(!mods::has_active_mods(), "no plugin is enabled any more");
    assert!(mods::mod_state_generation() > generation, "1 -> 0 is a counted transition the window syncs on");
    assert_eq!((host.layer_count(), host.float_count(), panels.is_open(PANEL)), (0, 0, false), "layers, floats and panels are gone at once");
    assert!(panels.open_panels("probe-hud").is_empty());
    assert_eq!(telemetry.active_streams(), 0, "the telemetry subscription is dropped with the last plugin");
    assert!(mods::reap_disabled_plugins().is_empty(), "nothing is left for a later frame to reap");
}

#[test]
fn a_disable_and_re_enable_between_two_frames_does_not_keep_the_old_state() {
    let env = Env::start("probe-hud", REWRITE);
    let (host, panels, _telemetry) = show_everything(&env);
    let _ = mods::take_pending_keybind_resets();
    let generation = mods::mod_state_generation();

    mods::with_manager(|manager| manager.disable_mod("probe-hud")).unwrap().expect("disable");
    mods::with_manager(|manager| manager.enable_mod("probe-hud")).unwrap().expect("re-enable");
    assert!(mods::package_enabled("probe-hud"), "the plugin is enabled again when the frame comes");
    assert!(mods::mod_state_generation() >= generation + 2, "both transitions were counted, so the window cannot miss the cycle");
    assert!(mods::take_pending_keybind_resets().contains("probe-hud"), "the disable transition is queued for keybind reset");
    assert_eq!((host.layer_count(), host.plugin_float_count("probe-hud"), panels.is_open(PANEL)), (0, 0, false), "the earlier layers, floats and panel did not survive");
    assert!(panels.open_panels("probe-hud").is_empty());
}

#[test]
fn a_disable_and_re_enable_inside_one_manager_closure_still_tears_down_and_resets_keys() {
    let env = Env::start("probe-hud", REWRITE);
    let (host, panels, telemetry) = show_everything(&env);
    let _ = mods::take_pending_keybind_resets();
    let generation = mods::mod_state_generation();

    mods::with_manager(|manager| {
        manager.disable_mod("probe-hud").expect("disable");
        manager.enable_mod("probe-hud").expect("re-enable");
    })
    .unwrap();
    assert!(mods::package_enabled("probe-hud"), "the plugin is enabled again");
    assert!(mods::mod_state_generation() > generation, "even a same-closure cycle bumps generation");
    assert!(mods::take_pending_keybind_resets().contains("probe-hud"), "the disable transition is queued for keybind reset");
    assert_eq!((host.layer_count(), host.plugin_float_count("probe-hud"), panels.is_open(PANEL)), (0, 0, false), "old state was torn down despite matching enabled-set fingerprints");
    assert!(panels.open_panels("probe-hud").is_empty());
    assert_eq!(telemetry.active_streams(), STREAM_BUFFS | STREAM_DAMAGE, "the replacement instance's on_enable telemetry subscription survived");

    // Verify the replacement instance still receives live telemetry and renders new HUD state.
    env.server_frame(&timers_frame());
    env.server_frame(&damage_frame());
    drive(1);
    assert_eq!((host.layer_count(), host.plugin_float_count("probe-hud")), (1, 1), "replacement instance actively handles post-reload telemetry");
}

#[test]
fn the_ui_subtitle_hook_rewrites_a_line_and_another_guest_suppresses_it() {
    {
        let _env = Env::start("probe-hud", REWRITE);
        let shown = hooked_subtitle(d2_mod::global_hooks(), "vo_key", "Speaker", "Hello there".to_owned());
        assert_eq!(shown.as_deref(), Some("[rewritten]"), "the guest rewrites the subtitle text");
    }
    {
        let _env = Env::start("probe-sub", SUPPRESS);
        assert_eq!(hooked_subtitle(d2_mod::global_hooks(), "vo_key", "Speaker", "Hello there".to_owned()), None, "the guest suppresses the line");
    }
    assert_eq!(hooked_subtitle(d2_mod::global_hooks(), "vo_key", "Speaker", "Hello there".to_owned()).as_deref(), Some("Hello there"), "with the guest gone the line is untouched");
}
