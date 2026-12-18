//! Headless client plus in-process server end-to-end of the seven builtin feature packages over real `0xEC` frames.

#![cfg(feature = "world")]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use d2_items::items::{decode_item_packet, ItemAction, ItemFlags};
use d2_mod::hooks::{InputAction, InputActionPayload};
use d2_mod::net::builtin_wire::combat_telemetry::{
    encode_buff_chunks, encode_buff_timers, encode_damage_batches, HitEvent, HOOK_BUFF_DIFF, HOOK_BUFF_TIMERS, HOOK_DAMAGE, STREAM_ALL,
    STREAM_BUFFS, STREAM_MONSTER,
};
use d2_mod::net::builtin_wire::{belt_refill as belt_wire, combat_telemetry as telemetry_wire, dev_menu as dev_wire};
use d2_mod::net::builtin_wire::{pages, stash_send as send_wire, stash_tabs as tabs_wire, vendor_refresh as vendor_wire};
use d2_mod::net::StateTimer;
use d2_mod::ui_abi::{PanelEvent, PanelEventKind};
use d2_mod::{
    HookFlow, HookRegistry, LifecycleWorldEnter, LifecycleWorldEnterPayload, LifecycleWorldLeave, LifecycleWorldLeavePayload, ModChannelMap,
    ModManager, ModPlugin, Phase, SessionPolicy, VendorRerollOutcome,
};
use d2r_client_core::live_items::{self, Place};
use d2r_client_core::mods::belt_refill::{self, BeltRefillPlugin};
use d2r_client_core::mods::combat_telemetry::{CombatTelemetryPlugin, TelemetryHandle};
use d2r_client_core::mods::dev_menu::{self, DevMenu, DevMenuError, DevMenuPlugin, Severity};
use d2r_client_core::mods::player_pages::{self, MoveError, PlayerPagesHandle, PlayerPagesPlugin};
use d2r_client_core::mods::stash_send::{self, SendError, StashSend};
use d2r_client_core::mods::stash_tabs::{self, RequestError, StashTabsHandle, StashTabsPlugin};
use d2r_client_core::mods::vendor_refresh::{self, RerollError, RerollStatus, VendorRefreshPlugin};
use d2r_client_core::play::mod_net::{ClientModNetSender, ModNetSessionGuard};
use d2r_client_core::ui::mod_panel_bridge::PanelHost;
use d2r_client_core::wire::mod_protocol::{decode_inbound_mod_message, encode_outbound_mod_message};

const WORLD_ENTER: LifecycleWorldEnterPayload = LifecycleWorldEnterPayload { area_id: 1, act: 0, difficulty: 0 };

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("builtins-e2e-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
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

/// LSB-first bit writer matching the item bitstream the server sends.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    pos: usize,
}

impl Bits {
    fn put(&mut self, value: u32, bits: usize) -> &mut Self {
        for i in 0..bits {
            if self.pos % 8 == 0 {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= (((value >> i) & 1) as u8) << (self.pos % 8);
            self.pos += 1;
        }
        self
    }
}

/// A server `0x9C PutInContainer` of item `guid` stored at cell `x`, `y` of wire page `page_id` (0 backpack, 5 and 6 extra pages).
fn put_in_container(guid: u32, page_id: u32, x: u32, y: u32) -> Vec<u8> {
    let mut w = Bits::default();
    w.put(ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED, 32).put(101, 10).put(0, 3).put(0, 4);
    w.put(x, 4).put(y, 4).put(page_id + 1, 3).put(u32::from_le_bytes(*b"cap "), 32);
    let action = (0..=u8::MAX).find(|&raw| ItemAction::from_raw(raw) == ItemAction::PutInContainer).expect("PutInContainer has a wire value");
    let mut packet = vec![0x9C, action, (8 + w.bytes.len()) as u8, 0];
    packet.extend_from_slice(&guid.to_le_bytes());
    packet.extend_from_slice(&w.bytes);
    packet
}

fn apply_item_packet(items: &mut live_items::LiveItems, bytes: &[u8]) {
    let (packet, used) = decode_item_packet(bytes).expect("a valid item packet").expect("a complete item packet");
    assert_eq!(used, bytes.len());
    assert_eq!(packet.action, ItemAction::PutInContainer);
    items.apply(&packet);
}

/// What the in-process servers record for the tests to read back.
#[derive(Clone, Default)]
struct Probe {
    d2gs: Arc<Mutex<Vec<Vec<u8>>>>,
    dev: Arc<Mutex<Vec<dev_wire::Request>>>,
    streams: Arc<Mutex<Vec<u8>>>,
}

trait ServerMod: Send {
    fn on_frame(&mut self, payload: &[u8]) -> Vec<Vec<u8>>;
}

struct PagesServer {
    pages: Vec<pages::PageEntry>,
    verdict: pages::Verdict,
    items: Vec<u32>,
    probe: Probe,
}

impl ServerMod for PagesServer {
    fn on_frame(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        match pages::decode_request(payload) {
            pages::Decoded::Request(pages::Request::Hello(protocol)) => {
                let accepted = self.verdict == pages::Verdict::Accepted && protocol == pages::PROTOCOL;
                let frames = if accepted { pages::layout_frames(&self.pages.iter().map(pages::encode_page).collect::<Vec<_>>()) } else { Vec::new() };
                let verdict = if protocol == pages::PROTOCOL { self.verdict } else { pages::Verdict::ProtocolMismatch };
                let mut out = vec![pages::encode_welcome(verdict, frames.len() as u8, "1.0.0")];
                out.extend(frames);
                out
            }
            pages::Decoded::Request(pages::Request::Move(msg)) => {
                let result = match self.pages.iter().find(|p| p.id == msg.slot) {
                    None => pages::MoveResult::UnknownSlot,
                    Some(page) if msg.x >= page.cols || msg.y >= page.rows => pages::MoveResult::OutOfBounds,
                    Some(_) if !self.items.contains(&msg.guid) => pages::MoveResult::NotFound,
                    Some(_) => pages::MoveResult::Moved,
                };
                if result == pages::MoveResult::Moved {
                    let packet = put_in_container(msg.guid, u32::from(msg.slot), u32::from(msg.x), u32::from(msg.y));
                    self.probe.d2gs.lock().unwrap().push(packet);
                }
                vec![pages::encode_move_done(&msg, result)]
            }
            _ => Vec::new(),
        }
    }
}

struct TabsServer {
    tabs: Vec<tabs_wire::Tab>,
    item_types: HashMap<u32, &'static str>,
    active: u8,
}

impl ServerMod for TabsServer {
    fn on_frame(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        match tabs_wire::decode_request(payload) {
            Ok(tabs_wire::Request::Hello(_)) => {
                let entries: Vec<Vec<u8>> = self.tabs.iter().enumerate().map(|(i, tab)| tabs_wire::encode_tab(i as u8, i as u8 + 1, tab)).collect();
                let frames = pages::layout_frames(&entries);
                let mut out = vec![pages::encode_welcome(pages::Verdict::Accepted, frames.len() as u8, "1.0.0")];
                out.extend(frames);
                out
            }
            Ok(tabs_wire::Request::Switch(tab)) => {
                let known = usize::from(tab) < self.tabs.len();
                if known {
                    self.active = tab;
                }
                vec![tabs_wire::encode_switch_done(tab, if known { pages::MoveResult::Moved } else { pages::MoveResult::UnknownSlot })]
            }
            Ok(tabs_wire::Request::Move(msg)) => {
                let result = match self.tabs.get(usize::from(msg.slot)) {
                    None => pages::MoveResult::UnknownSlot,
                    Some(tab) if msg.x >= tab.width || msg.y >= tab.height => pages::MoveResult::OutOfBounds,
                    Some(tab) => {
                        let kind = self.item_types.get(&msg.guid).copied().unwrap_or("");
                        let listed = |text: &str| text.split(',').any(|code| code == kind);
                        if (!tab.allow.is_empty() && !listed(&tab.allow)) || listed(&tab.deny) {
                            pages::MoveResult::Denied
                        } else {
                            pages::MoveResult::Moved
                        }
                    }
                };
                vec![pages::encode_move_done(&msg, result)]
            }
            Err(_) => Vec::new(),
        }
    }
}

struct SendServer {
    tabs: u8,
}

impl ServerMod for SendServer {
    fn on_frame(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        let Some(request) = send_wire::parse_request(payload) else { return Vec::new() };
        let status = match request.guid {
            _ if request.tab >= self.tabs => send_wire::SendStatus::BadTab,
            1 => send_wire::SendStatus::Sent,
            2 => send_wire::SendStatus::NotInBackpack,
            3 => send_wire::SendStatus::PageFull,
            _ => send_wire::SendStatus::UnknownItem,
        };
        vec![send_wire::encode_reply(status, request)]
    }
}

struct BeltServer {
    opted_in: bool,
}

impl ServerMod for BeltServer {
    fn on_frame(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        match belt_wire::decode_request(payload) {
            Some(belt_wire::Request::Set(on)) => self.opted_in = on,
            Some(belt_wire::Request::Query) => {}
            None => return Vec::new(),
        }
        vec![belt_wire::encode_status(self.opted_in)]
    }
}

struct VendorServer {
    generation: u32,
    items: u16,
}

impl ServerMod for VendorServer {
    fn on_frame(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        let Some(npc) = vendor_wire::decode_request(payload) else { return Vec::new() };
        let none = VendorRerollOutcome::default();
        if npc == 404 {
            return vec![vendor_wire::encode_reply(vendor_wire::STATUS_UNKNOWN_UNIT, npc, none, "no such vendor")];
        }
        if npc == 405 {
            return vec![vendor_wire::encode_reply(vendor_wire::STATUS_RATE_LIMITED, npc, none, "slow down")];
        }
        self.generation += 1;
        self.items += 2;
        vec![vendor_wire::encode_reply(vendor_wire::STATUS_OK, npc, VendorRerollOutcome { item_count: self.items, generation: self.generation }, "")]
    }
}

struct DevServer {
    policy: SessionPolicy,
    probe: Probe,
}

impl ServerMod for DevServer {
    fn on_frame(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        let request = match dev_wire::decode_request(payload) {
            Ok(request) => request,
            Err(error) => return vec![dev_wire::encode_reply(payload.first().copied().unwrap_or(0), error.status(), "")],
        };
        let op = payload[0];
        if !self.policy.is_player_owned() {
            return vec![dev_wire::encode_reply(op, dev_wire::STATUS_NOT_HOST, "")];
        }
        self.probe.dev.lock().unwrap().push(request);
        vec![dev_wire::encode_reply(op, dev_wire::STATUS_OK, "done on the host")]
    }
}

struct TelemetryServer {
    probe: Probe,
}

impl ServerMod for TelemetryServer {
    fn on_frame(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        if let Some(telemetry_wire::ClientMessage::Subscribe(streams)) = telemetry_wire::decode_client_message(payload) {
            self.probe.streams.lock().unwrap().push(streams);
        }
        Vec::new()
    }
}

struct Package {
    id: &'static str,
    /// The builtin the manifest names; a package is named like its builtin unless it says otherwise.
    builtin: &'static str,
    files: Vec<(&'static str, String)>,
}

impl Package {
    fn new(id: &'static str) -> Self {
        Self { id, builtin: id, files: Vec::new() }
    }

    fn running(mut self, builtin: &'static str) -> Self {
        self.builtin = builtin;
        self
    }

    fn with_file(mut self, path: &'static str, text: impl Into<String>) -> Self {
        self.files.push((path, text.into()));
        self
    }
}

type Factory = Box<dyn Fn() -> Box<dyn ModPlugin> + Send + Sync>;

/// One in-process client session: a `ModManager` over generic packages, the isolated `0xEC` sender and the matching servers.
struct Rig {
    hooks: Arc<HookRegistry>,
    manager: ModManager,
    sender: Arc<ClientModNetSender>,
    _session: ModNetSessionGuard,
    channels: BTreeMap<String, u16>,
    servers: BTreeMap<String, Box<dyn ServerMod>>,
    received: Vec<(String, Vec<u8>)>,
    _root: TempDir,
}

impl Rig {
    fn new(tag: &str, packages: Vec<Package>, builtins: Vec<(&'static str, Factory)>, servers: Vec<(&'static str, Box<dyn ServerMod>)>) -> Self {
        let root = TempDir::new(tag);
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(Arc::clone(&hooks));
        for (id, factory) in builtins {
            manager.builtins_mut().register(id, factory);
        }
        let mut channels = ModChannelMap::new();
        for package in &packages {
            let dir = root.path().join(package.id);
            fs::create_dir_all(&dir).unwrap();
            let manifest = format!("id = \"{id}\"\nname = \"Feature {id}\"\nversion = \"1.0.0\"\nrequired = false\nbuiltin_plugin = \"{builtin}\"\n", id = package.id, builtin = package.builtin);
            fs::write(dir.join("mod.toml"), manifest).unwrap();
            for (path, text) in &package.files {
                let file = dir.join(path);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            channels.assign(package.id).expect("a channel per package");
        }
        let by_name: BTreeMap<String, u16> = packages.iter().map(|p| (p.id.to_owned(), channels.channel_for(p.id).unwrap())).collect();
        let (session, sender) = ModNetSessionGuard::activate_isolated(&mut manager, channels);
        let found = manager.discover_dir(root.path()).expect("the packages parse");
        assert_eq!(found.len(), packages.len());
        manager.enable_all().expect("the builtin packages enable");
        for package in &packages {
            assert!(manager.is_enabled(package.id), "{} is enabled", package.id);
        }
        let servers = servers.into_iter().map(|(id, server)| (id.to_owned(), server)).collect();
        Self { hooks, manager, sender, _session: session, channels: by_name, servers, received: Vec::new(), _root: root }
    }

    fn channel(&self, id: &str) -> u16 {
        self.channels[id]
    }

    fn enter_world(&self) {
        self.hooks.dispatch::<LifecycleWorldEnter>(&mut WORLD_ENTER.clone());
    }

    fn leave_world(&self) {
        self.hooks.dispatch::<LifecycleWorldLeave>(&mut LifecycleWorldLeavePayload { area_id: 1 });
    }

    /// Delivers one S2C payload of `id` as a real `0xEC` wire frame.
    fn push(&mut self, id: &str, payload: &[u8]) -> Result<Option<String>, String> {
        let frame = encode_outbound_mod_message(self.channel(id), payload).expect("a valid 0xEC frame");
        assert_eq!(frame[0], 0xEC, "ModMessage opcode");
        self.sender.dispatch_s2c_frame_on(&mut self.manager, &frame)
    }

    /// Moves every queued client frame through the 0xEC codec to its server and every reply back, until the line is quiet.
    fn pump(&mut self) -> usize {
        let mut handled = 0;
        loop {
            let frames = self.sender.drain_encoded_frames();
            if frames.is_empty() {
                return handled;
            }
            for frame in frames {
                let (channel, raw) = frame.expect("the client only sends valid frames");
                let (wire_channel, payload) = decode_inbound_mod_message(&raw).expect("the server decodes the client frame");
                assert_eq!(wire_channel, channel);
                let id = self.channels.iter().find(|&(_, &c)| c == channel).map(|(id, _)| id.clone()).expect("a mapped channel");
                self.received.push((id.clone(), payload.clone()));
                handled += 1;
                let replies = self.servers.get_mut(&id).map(|server| server.on_frame(&payload)).unwrap_or_default();
                for reply in replies {
                    self.push(&id, &reply).unwrap_or_else(|e| panic!("{id}: {e}")).unwrap_or_else(|| panic!("{id} is not active"));
                }
            }
        }
    }

    fn received_for(&self, id: &str) -> Vec<Vec<u8>> {
        self.received.iter().filter(|(who, _)| who == id).map(|(_, payload)| payload.clone()).collect()
    }
}

fn once(plugin: impl ModPlugin + 'static) -> Factory {
    let cell: Mutex<Option<Box<dyn ModPlugin>>> = Mutex::new(Some(Box::new(plugin)));
    Box::new(move || cell.lock().unwrap().take().expect("the manager creates each builtin once"))
}

fn page(id: u8, cols: u8, rows: u8, name: &str) -> pages::PageEntry {
    pages::PageEntry { id, cols, rows, name: name.to_owned(), rects: if id == 6 { vec![[0, 0, 1, 2]] } else { Vec::new() } }
}

#[test]
fn player_pages_handshake_layout_and_move_land_on_the_extra_page_not_the_backpack() {
    let handle = PlayerPagesHandle::new();
    let probe = Probe::default();
    let server = PagesServer { pages: vec![page(5, 10, 4, "Satchel"), page(6, 8, 3, "Tools")], verdict: pages::Verdict::Accepted, items: vec![77], probe: probe.clone() };
    let plugin = PlayerPagesPlugin::with_handle(handle.clone());
    let mut rig = Rig::new("pages", vec![Package::new(player_pages::MOD_ID)], vec![(player_pages::MOD_ID, once(plugin))], vec![(player_pages::MOD_ID, Box::new(server))]);

    assert!(rig.received.is_empty(), "no Hello before a world is entered");
    rig.enter_world();
    assert_eq!(rig.pump(), 1);
    let hello = rig.received_for(player_pages::MOD_ID).remove(0);
    assert_eq!(&hello[..2], &pages::MSG_HELLO.to_le_bytes());
    assert_eq!(pages::decode_hello(pages::Reader::new(&hello[2..])), Some((pages::PROTOCOL, env!("CARGO_PKG_VERSION").to_owned())));
    assert!(handle.is_accepted());
    assert_eq!(handle.verdict(), Some(pages::Verdict::Accepted));
    let layout = handle.pages();
    assert_eq!(layout.iter().map(|p| (p.page, p.cols, p.rows, p.name.as_str())).collect::<Vec<_>>(), [(5, 10, 4, "Satchel"), (6, 8, 3, "Tools")]);
    assert!(layout[1].is_charm_cell(0, 1) && !layout[0].is_charm_cell(0, 1), "only the Tools page has a charm rectangle");

    let mut items = live_items::tests::live();
    apply_item_packet(&mut items, &put_in_container(77, 0, 3, 2));
    assert_eq!(items.get(77).unwrap().place, Place::Bag { x: 3, y: 2 }, "the item starts in the backpack");

    let seq = handle.request_move(77, 6, 4, 1).expect("the move leaves the client");
    assert_eq!(rig.pump(), 1);
    let sent = rig.received_for(player_pages::MOD_ID).pop().unwrap();
    assert_eq!(pages::decode_request(&sent), pages::Decoded::Request(pages::Request::Move(pages::MoveMsg { seq, guid: 77, slot: 6, x: 4, y: 1 })));
    assert_eq!(handle.take_messages(), vec!["Moved the item to \"Tools\" (4, 1).".to_owned()]);
    let packets = std::mem::take(&mut *probe.d2gs.lock().unwrap());
    assert_eq!(packets.len(), 1, "the server confirms with one item packet");
    apply_item_packet(&mut items, &packets[0]);
    assert_eq!(items.get(77).unwrap().place, Place::Extra { page: 6, x: 4, y: 1 });
    assert!(!matches!(items.get(77).unwrap().place, Place::Bag { .. }), "an extra page is not the backpack");

    handle.request_move(77, 5, 9, 3).unwrap();
    rig.pump();
    apply_item_packet(&mut items, &std::mem::take(&mut *probe.d2gs.lock().unwrap())[0]);
    assert_eq!(items.get(77).unwrap().place, Place::Extra { page: 5, x: 9, y: 3 }, "page 5 maps to its own extra page");
    handle.take_messages();

    for (guid, slot, x, y, line) in [
        (77, 9, 0, 0, "There is no such inventory page: page 9."),
        (77, 6, 9, 9, "(9, 9) is outside \"Tools\"."),
        (123, 6, 0, 0, "That item can no longer be found."),
    ] {
        handle.request_move(guid, slot, x, y).unwrap();
        rig.pump();
        assert_eq!(handle.take_messages(), vec![line.to_owned()]);
    }
    assert!(probe.d2gs.lock().unwrap().is_empty(), "a refused move produces no item packet");
    assert_eq!(items.get(77).unwrap().place, Place::Extra { page: 5, x: 9, y: 3 });

    rig.leave_world();
    assert!(!handle.is_accepted() && handle.pages().is_empty(), "leaving the world drops the session");
    assert_eq!(handle.request_move(77, 6, 0, 0), Err(MoveError::NotAccepted));
    rig.enter_world();
    assert_eq!(rig.pump(), 1, "a new world says Hello again");
    assert!(handle.is_accepted());
}

#[test]
fn player_pages_refusals_and_a_detached_channel_are_reported() {
    let handle = PlayerPagesHandle::new();
    let server = PagesServer { pages: Vec::new(), verdict: pages::Verdict::NoStash, items: Vec::new(), probe: Probe::default() };
    let mut rig = Rig::new("pages-no", vec![Package::new(player_pages::MOD_ID)], vec![(player_pages::MOD_ID, once(PlayerPagesPlugin::with_handle(handle.clone())))], vec![(player_pages::MOD_ID, Box::new(server))]);
    rig.enter_world();
    rig.pump();
    assert_eq!(handle.verdict(), Some(pages::Verdict::NoStash));
    assert!(!handle.is_accepted());
    assert_eq!(handle.take_messages().len(), 1, "the refusal reads as one message-log line");
    assert_eq!(handle.request_move(1, 5, 0, 0), Err(MoveError::NotAccepted));
    assert_eq!(rig.pump(), 0, "no frame leaves while the server refused");
    let channel = rig.channel(player_pages::MOD_ID);
    assert!(rig.sender.mod_for_channel(channel).is_some());
}

fn stash_tab(name: &str, width: u8, height: u8, allow: &str, deny: &str) -> tabs_wire::Tab {
    tabs_wire::Tab { name: name.to_owned(), width, height, allow: allow.to_owned(), deny: deny.to_owned() }
}

#[test]
fn stash_tabs_handshake_switch_and_move_onto_a_named_tab() {
    let handle = StashTabsHandle::new();
    let server = TabsServer {
        tabs: vec![stash_tab("Gear", 10, 8, "", ""), stash_tab("Gems", 10, 4, "gem,rune", ""), stash_tab("Spare", 6, 4, "", "junk")],
        item_types: HashMap::from([(1, "gem"), (2, "axe"), (3, "junk")]),
        active: 0,
    };
    let mut rig = Rig::new("tabs", vec![Package::new(stash_tabs::MOD_ID)], vec![(stash_tabs::MOD_ID, once(StashTabsPlugin::new(handle.clone())))], vec![(stash_tabs::MOD_ID, Box::new(server))]);

    assert_eq!(handle.active_tab(), None, "nothing is known before the handshake");
    rig.enter_world();
    rig.pump();
    assert!(handle.is_accepted());
    let tabs = handle.tabs();
    assert_eq!(tabs.iter().map(|t| (t.tab, t.page, t.name.as_str(), t.w, t.h)).collect::<Vec<_>>(), [(0, 1, "Gear", 10, 8), (1, 2, "Gems", 10, 4), (2, 3, "Spare", 6, 4)]);
    assert_eq!((tabs[1].allow.clone(), tabs[2].deny.clone()), (vec!["gem".to_owned(), "rune".to_owned()], vec!["junk".to_owned()]));
    assert!(stash_tabs::tab_permits(&tabs[1], &["gem"]) && !stash_tabs::tab_permits(&tabs[1], &["axe"]), "the filter text reaches the UI hint");
    assert_eq!(handle.active_tab(), Some(0));

    handle.switch(1).unwrap();
    rig.pump();
    assert_eq!(handle.active_tab(), Some(1), "SwitchDone makes the tab active");
    assert_eq!(handle.switch(9), Err(RequestError::UnknownTab(9)), "an unknown tab never leaves the client");
    assert_eq!(rig.pump(), 0);

    let seq = handle.request_move(1, 1, 2, 1).unwrap();
    assert_eq!(seq, 1);
    rig.pump();
    let sent = rig.received_for(stash_tabs::MOD_ID).pop().unwrap();
    assert_eq!(tabs_wire::decode_request(&sent), Ok(tabs_wire::Request::Move(pages::MoveMsg { seq, guid: 1, slot: 1, x: 2, y: 1 })));
    assert_eq!(handle.take_messages(), vec!["Item moved to Gems (2, 1).".to_owned()]);

    handle.request_move(2, 1, 0, 0).unwrap();
    handle.request_move(3, 2, 0, 0).unwrap();
    handle.request_move(1, 1, 9, 9).unwrap();
    rig.pump();
    assert_eq!(
        handle.take_messages(),
        [
            "Cannot move the item to Gems: the tab does not accept that item.",
            "Cannot move the item to Spare: the tab does not accept that item.",
            "Cannot move the item to Gems: it does not fit there.",
        ]
    );
    assert_eq!(handle.active_tab(), Some(1));

    rig.leave_world();
    assert!(!handle.is_accepted() && handle.tabs().is_empty());
    assert_eq!(handle.request_move(1, 0, 0, 0), Err(RequestError::NotAccepted));
}

#[test]
fn stash_send_routes_the_server_status_to_the_message_log_and_rate_limits() {
    let send = StashSend::new();
    let factory: Factory = {
        let send = send.clone();
        Box::new(move || send.plugin())
    };
    let mut rig = Rig::new("send", vec![Package::new(stash_send::MOD_ID)], vec![(stash_send::MOD_ID, factory)], vec![(stash_send::MOD_ID, Box::new(SendServer { tabs: 3 }))]);
    assert!(send.available());
    rig.enter_world();
    let t0 = Instant::now();

    for (guid, tab, text) in [(1, 0, "Sent."), (2, 1, "The item is not in the backpack."), (3, 2, "The tab is full."), (1, 7, "That stash tab is not available."), (9, 0, "No such item.")] {
        send.send_at(guid, tab, t0).unwrap();
        rig.pump();
        assert_eq!(send.take_messages(), vec![text.to_owned()], "guid {guid} tab {tab}");
    }
    let frame = rig.received_for(stash_send::MOD_ID).remove(0);
    assert_eq!(send_wire::parse_request(&frame), Some(send_wire::Request { guid: 1, tab: 0 }));

    // Five requests used up so far; the rest of the burst fits and the next is refused locally.
    let remaining = stash_send::BURST as usize - 5;
    for _ in 0..remaining {
        send.send_at(1, 0, t0).unwrap();
    }
    assert_eq!(send.send_at(1, 0, t0), Err(SendError::RateLimited));
    let sent_before = rig.received.len();
    assert_eq!(rig.pump(), remaining, "the refused request never reaches the wire");
    assert_eq!(rig.received.len(), sent_before + remaining);
    send.take_messages();
    let later = t0 + stash_send::REFILL * 2;
    send.send_at(1, 0, later).unwrap();
    send.send_at(1, 0, later).unwrap();
    assert_eq!(send.send_at(1, 0, later), Err(SendError::RateLimited), "two refill periods earn exactly two requests");
    assert_eq!(rig.pump(), 2);

    let garbled = [send_wire::OP_REPLY, 0xEE, 0, 0];
    let error = rig.push(stash_send::MOD_ID, &garbled).unwrap_err();
    assert!(error.contains("malformed reply"), "{error}");
    send.detach();
    assert_eq!(send.send(1, 0), Err(SendError::Unavailable), "a detached sender is unavailable");
}

fn belt_rig(tag: &str, state: &Path, opted_in: bool) -> (Rig, BeltRefillPlugin) {
    let plugin = BeltRefillPlugin::new(Some(state.to_path_buf()));
    let rig = Rig::new(tag, vec![Package::new(belt_refill::MOD_ID)], vec![(belt_refill::MOD_ID, once(plugin.clone()))], vec![(belt_refill::MOD_ID, Box::new(BeltServer { opted_in }))]);
    (rig, plugin)
}

fn toggle_key(rig: &Rig, mod_id: &str, action: &str, pressed: bool) -> bool {
    let mut payload = InputActionPayload { mod_id: Some(mod_id.to_owned()), action: action.to_owned(), pressed, consumed: false };
    rig.hooks.dispatch::<InputAction>(&mut payload);
    payload.consumed
}

#[test]
fn belt_refill_query_status_toggle_set_and_the_choice_survives_a_restart() {
    let dir = TempDir::new("belt-state");
    let state = dir.path().join(belt_refill::STATE_FILE);
    let (mut rig, belt) = belt_rig("belt-a", &state, false);
    belt.set_character(Some("Hero"));

    rig.enter_world();
    rig.pump();
    assert_eq!(rig.received_for(belt_refill::MOD_ID), vec![belt_wire::encode_request(belt_wire::Request::Query)], "a world entry asks for the status first");
    assert!(!belt.enabled() && belt.wanted().is_none(), "the server reports opted out and the character never chose");

    assert!(!toggle_key(&rig, "some-other-package", belt_refill::ACTION_TOGGLE, true), "another package's key is not ours");
    assert!(!toggle_key(&rig, belt_refill::MOD_ID, "unrelated", true));
    assert!(toggle_key(&rig, belt_refill::MOD_ID, belt_refill::ACTION_TOGGLE, true), "the toggle key is consumed");
    assert_eq!(rig.pump(), 1);
    assert_eq!(rig.received_for(belt_refill::MOD_ID).pop().unwrap(), vec![belt_wire::OP_SET, 1]);
    assert!(belt.enabled() && belt.wanted() == Some(true), "OP_STATUS 1 turns the indicator on");
    assert_eq!(belt.take_messages(), vec!["Belt refill: on".to_owned()]);
    assert!(fs::read_to_string(&state).unwrap().contains("\"Hero\": true"), "the choice is saved per character");

    assert!(toggle_key(&rig, belt_refill::MOD_ID, belt_refill::ACTION_TOGGLE, false), "the key release is consumed without toggling");
    assert_eq!(rig.pump(), 0);
    assert!(belt.enabled());

    toggle_key(&rig, belt_refill::MOD_ID, belt_refill::ACTION_TOGGLE, true);
    rig.pump();
    assert!(!belt.enabled() && belt.wanted() == Some(false));
    toggle_key(&rig, belt_refill::MOD_ID, belt_refill::ACTION_TOGGLE, true);
    rig.pump();
    assert!(belt.enabled());

    let delivered = rig.push(belt_refill::MOD_ID, &[belt_wire::OP_STATUS, 7]).expect("a garbled status is only logged");
    assert_eq!(delivered.as_deref(), Some(belt_refill::MOD_ID));
    assert!(belt.enabled(), "a malformed status changes nothing");

    rig.leave_world();
    assert!(!belt.enabled(), "the indicator clears with the world");
    drop(rig);

    let (mut again, restarted) = belt_rig("belt-b", &state, false);
    restarted.set_character(Some("Hero"));
    assert_eq!(restarted.wanted(), Some(true), "a new process reads the saved choice");
    again.enter_world();
    again.pump();
    assert_eq!(again.received_for(belt_refill::MOD_ID), vec![belt_wire::encode_request(belt_wire::Request::Query), belt_wire::encode_request(belt_wire::Request::Set(true))]);
    assert!(restarted.enabled(), "the saved opt-in is re-sent on world entry and the fresh server follows it");
}

#[test]
fn vendor_refresh_reroll_reply_store_update_and_cooldown_gating() {
    let (plugin, handle) = VendorRefreshPlugin::new();
    let mut rig = Rig::new(
        "vendor",
        vec![Package::new(vendor_refresh::MOD_ID)],
        vec![(vendor_refresh::MOD_ID, once(plugin))],
        vec![(vendor_refresh::MOD_ID, Box::new(VendorServer { generation: 0, items: 10 }))],
    );
    let t0 = Instant::now();
    assert!(handle.can_reroll_at(t0));

    handle.request_reroll_at(5, t0).unwrap();
    assert_eq!(rig.pump(), 1);
    assert_eq!(vendor_wire::decode_request(&rig.received_for(vendor_refresh::MOD_ID)[0]), Some(5));
    let first = handle.latest_reply(5).expect("the reply is stored per vendor");
    assert_eq!((first.status, first.item_count, first.generation, first.message.as_str()), (RerollStatus::Ok, 12, 1, ""));
    assert_eq!(handle.take_messages(), vec!["Vendor stock refreshed (12 items).".to_owned()]);

    let half = Duration::from_millis(1000);
    let Err(RerollError::Cooldown { remaining }) = handle.request_reroll_at(5, t0 + half) else { panic!("the cooldown must gate the second request") };
    assert_eq!(remaining, vendor_refresh::COOLDOWN - half);
    assert_eq!(handle.cooldown_remaining_at(t0 + half), remaining);
    assert!(!handle.can_reroll_at(t0 + half));
    assert_eq!(rig.pump(), 0, "a gated request never reaches the wire");

    let after = t0 + vendor_refresh::COOLDOWN;
    assert!(handle.can_reroll_at(after));
    handle.request_reroll_at(5, after).unwrap();
    rig.pump();
    let second = handle.latest_reply(5).unwrap();
    assert_eq!((second.item_count, second.generation), (14, 2), "a second reroll refreshes the stored stock facts");
    handle.take_messages();

    let later = after + vendor_refresh::COOLDOWN;
    handle.request_reroll_at(404, later).unwrap();
    rig.pump();
    let unknown = handle.latest_reply(404).unwrap();
    assert_eq!((unknown.status, unknown.item_count, unknown.generation), (RerollStatus::UnknownUnit, 0, 0));
    assert_eq!(handle.take_messages(), vec!["Vendor refresh failed: unknown vendor: no such vendor".to_owned()]);

    handle.request_reroll_at(405, later + vendor_refresh::COOLDOWN).unwrap();
    rig.pump();
    assert_eq!(handle.latest_reply(405).unwrap().status, RerollStatus::RateLimited);
    assert!(handle.cooldown_remaining() > Duration::ZERO, "a server rate limit restarts the local cooldown");
    assert_eq!(handle.take_messages(), vec!["Vendor refresh is on cooldown: slow down".to_owned()]);
    assert_eq!(handle.latest_reply(5).unwrap().generation, 2, "other vendors keep their own state");

    rig.leave_world();
    assert!(handle.latest_reply(5).is_none() && handle.can_reroll_at(t0), "leaving the world drops replies and the cooldown");
    let garbled = rig.push(vendor_refresh::MOD_ID, &[vendor_wire::SUB_OP_REROLL_REPLY, 1]).expect("a garbled reply is only logged");
    assert_eq!(garbled.as_deref(), Some(vendor_refresh::MOD_ID));

    rig.manager.disable_mod(vendor_refresh::MOD_ID).unwrap();
    assert_eq!(handle.request_reroll_at(5, t0), Err(RerollError::NotConnected));
}

const CATALOG: &str = "#devmenu\t4\tfixture-hash\t-1\n\
I\tU\thax\t7\t0\t0\tTest Axe\tuniq\n\
I\tC\tcap\t2\t1\t0\tTest Charm\n\
I\tB\tbas\t2\t2\t3\tTest Base\n\
K\tbas\t3\tel,eld,tir\tTest Word\n\
L\t1\t0\t0\t255\tTest Town\n\
L\t2\t0\t0\t255\tTest Field\n\
L\t3\t0\t1\t255\tHidden Quest Area\n\
L\t4\t0\t2\t255\tSecret Meadow\n\
U\t3\t2\t1\tHidden Arena\n";

fn dev_rig(tag: &str, server_policy: SessionPolicy, catalog: bool) -> (Rig, DevMenu, PanelHost, Probe) {
    let panels = PanelHost::new();
    let probe = Probe::default();
    let plugin = DevMenuPlugin::new(panels.clone());
    let menu = plugin.menu();
    let mut package = Package::new(dev_menu::MOD_ID);
    if catalog {
        package = package.with_file("data/devmenu/catalog.tsv", CATALOG);
    }
    let server = DevServer { policy: server_policy, probe: probe.clone() };
    let rig = Rig::new(tag, vec![package], vec![(dev_menu::MOD_ID, once(plugin))], vec![(dev_menu::MOD_ID, Box::new(server))]);
    (rig, menu, panels, probe)
}

fn panel_event(panels: &PanelHost, rig: &Rig, kind: PanelEventKind) {
    assert!(panels.dispatch_event(&rig.hooks, PanelEvent { panel_id: dev_menu::PANEL_ID.to_owned(), kind }), "the dev menu consumes its own panel events");
}

fn rows(panels: &PanelHost, list_id: &str) -> usize {
    panels.with_panel(dev_menu::PANEL_ID, |view| view.row_count(list_id)).expect("the panel is open")
}

fn row_texts(panels: &PanelHost, list_id: &str) -> Vec<String> {
    panels
        .with_panel(dev_menu::PANEL_ID, |view| {
            let n = view.row_count(list_id) as u32;
            view.rows(list_id, 0..n).map(|r| r.text.clone()).collect()
        })
        .expect("the panel is open")
}

#[test]
fn dev_menu_catalog_panel_spawn_and_travel_are_encoded_and_sent_for_the_host() {
    let (mut rig, menu, panels, probe) = dev_rig("dev-host", SessionPolicy::SinglePlayer, true);
    menu.set_session_policy(SessionPolicy::SinglePlayer);
    assert!(menu.is_available() && !menu.is_open());
    menu.open().unwrap();
    assert!(panels.is_open(dev_menu::PANEL_ID) && panels.owner_of(dev_menu::PANEL_ID).as_deref() == Some(dev_menu::MOD_ID));
    assert_eq!(rows(&panels, dev_menu::ITEMS_LIST_ID), 4, "All shows three items plus one runeword kit");

    panel_event(&panels, &rig, PanelEventKind::SearchChange { node_id: dev_menu::ITEMS_LIST_ID.to_owned(), text: "charm".to_owned() });
    assert_eq!(rows(&panels, dev_menu::ITEMS_LIST_ID), 1);
    panel_event(&panels, &rig, PanelEventKind::ListSelect { node_id: dev_menu::ITEMS_LIST_ID.to_owned(), index: 0 });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::RUN_ID.to_owned() });
    assert_eq!(rig.pump(), 1);
    assert_eq!(rig.received_for(dev_menu::MOD_ID)[0], dev_wire::encode_request(dev_wire::Request::Spawn { kind: 0, index: 1 }));

    panel_event(&panels, &rig, PanelEventKind::SearchChange { node_id: dev_menu::ITEMS_LIST_ID.to_owned(), text: String::new() });
    panel_event(&panels, &rig, PanelEventKind::TabSelect { node_id: dev_menu::CATEGORIES_ID.to_owned(), index: 6 });
    assert_eq!(row_texts(&panels, dev_menu::ITEMS_LIST_ID), ["[Kit] Test Word: Test Base + 3 runes, socket in order"]);
    panel_event(&panels, &rig, PanelEventKind::ListSelect { node_id: dev_menu::ITEMS_LIST_ID.to_owned(), index: 0 });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::RUN_ID.to_owned() });
    rig.pump();

    panel_event(&panels, &rig, PanelEventKind::TabSelect { node_id: dev_menu::TABS_ID.to_owned(), index: 1 });
    let travel = row_texts(&panels, dev_menu::TRAVEL_LIST_ID);
    assert_eq!(travel[0], dev_menu::TRAVEL_UBERS_HEADING);
    assert_eq!(travel[1], "Hidden Arena (Test Field portal)");
    assert_eq!(travel[2], dev_menu::TRAVEL_AREAS_HEADING);
    assert_eq!(travel[4], "Test Field (Act 1)");
    assert_eq!(travel[5], "Hidden Quest Area (Act 1) [map only, the fight needs its normal summon]");
    assert_eq!(travel[6], "Secret Meadow (Act 1) [portal area]");

    // Heading click is not selectable; uber row sends OP_TRAVEL_UBER; area row sends OP_TRAVEL.
    panel_event(&panels, &rig, PanelEventKind::ListSelect { node_id: dev_menu::TRAVEL_LIST_ID.to_owned(), index: 0 });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::RUN_ID.to_owned() });
    assert_eq!(rig.pump(), 0);

    panel_event(&panels, &rig, PanelEventKind::ListSelect { node_id: dev_menu::TRAVEL_LIST_ID.to_owned(), index: 1 });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::RUN_ID.to_owned() });
    rig.pump();

    panel_event(&panels, &rig, PanelEventKind::ListSelect { node_id: dev_menu::TRAVEL_LIST_ID.to_owned(), index: 4 });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::RUN_ID.to_owned() });
    rig.pump();

    // Character tab: invalid input stays local; valid input sends OP_SET_LEVEL.
    panel_event(&panels, &rig, PanelEventKind::TabSelect { node_id: dev_menu::TABS_ID.to_owned(), index: 2 });
    panel_event(&panels, &rig, PanelEventKind::TextChange { node_id: dev_menu::LEVEL_INPUT_ID.to_owned(), text: "999".to_owned() });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::RAISE_ID.to_owned() });
    assert_eq!(rig.pump(), 0);
    panel_event(&panels, &rig, PanelEventKind::TextChange { node_id: dev_menu::LEVEL_INPUT_ID.to_owned(), text: "45".to_owned() });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::RAISE_ID.to_owned() });
    rig.pump();

    // Unlocks tab: sends OP_UNLOCK_WAYPOINTS.
    panel_event(&panels, &rig, PanelEventKind::TabSelect { node_id: dev_menu::TABS_ID.to_owned(), index: 3 });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::UNLOCK_ID.to_owned() });
    rig.pump();

    // Quests tab: 2-step arm -> confirm sends OP_COMPLETE_QUESTS.
    panel_event(&panels, &rig, PanelEventKind::TabSelect { node_id: dev_menu::TABS_ID.to_owned(), index: 4 });
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::QUESTS_ARM_ID.to_owned() });
    assert_eq!(rig.pump(), 0, "arming does not send");
    panel_event(&panels, &rig, PanelEventKind::ButtonClick { node_id: dev_menu::QUESTS_CONFIRM_ID.to_owned() });
    rig.pump();

    assert_eq!(
        *probe.dev.lock().unwrap(),
        vec![
            dev_wire::Request::Spawn { kind: 0, index: 1 },
            dev_wire::Request::Spawn { kind: 1, index: 0 },
            dev_wire::Request::TravelUber { index: 0 },
            dev_wire::Request::Travel { level: 2 },
            dev_wire::Request::SetLevel { target: 45 },
            dev_wire::Request::UnlockWaypoints,
            dev_wire::Request::CompleteQuests,
        ]
    );
    let frames = rig.received_for(dev_menu::MOD_ID);
    assert_eq!(frames[2], dev_wire::encode_request(dev_wire::Request::TravelUber { index: 0 }));
    assert_eq!(frames[2][0], dev_wire::OP_TRAVEL_UBER);
    assert_eq!(frames[3], dev_wire::encode_request(dev_wire::Request::Travel { level: 2 }));
    assert_eq!(frames[3][0], dev_wire::OP_TRAVEL);
    assert_eq!(frames[4], dev_wire::encode_request(dev_wire::Request::SetLevel { target: 45 }));
    assert_eq!(frames[5], dev_wire::encode_request(dev_wire::Request::UnlockWaypoints));
    assert_eq!(frames[6], dev_wire::encode_request(dev_wire::Request::CompleteQuests));
    let log = menu.messages();
    assert!(log.iter().any(|entry| entry.severity == Severity::Ok && entry.text == "Travel: done on the host"), "{log:?}");
    assert!(log.iter().any(|entry| entry.severity == Severity::Ok && entry.text == "Spawn: done on the host"), "{log:?}");
    assert!(log.iter().any(|entry| entry.severity == Severity::Ok && entry.text == "Unlock waypoints: done on the host"), "{log:?}");
    assert!(log.iter().any(|entry| entry.severity == Severity::Ok && entry.text == "Complete quests: done on the host"), "{log:?}");

    assert!(menu.close().unwrap() && !menu.is_open());
    assert!(toggle_key(&rig, dev_menu::MOD_ID, dev_menu::TOGGLE_ACTION, true) && menu.is_open(), "the hotkey opens the menu and is consumed");
    assert!(toggle_key(&rig, dev_menu::MOD_ID, dev_menu::TOGGLE_ACTION, true) && !menu.is_open(), "and closes it again");

    rig.manager.disable_mod(dev_menu::MOD_ID).unwrap();
    assert!(!panels.is_open(dev_menu::PANEL_ID));
    assert!(matches!(menu.send(dev_wire::Request::SetLevel { target: 9 }), Err(DevMenuError::NoSender)), "a disabled package has no sender");
}

#[test]
fn dev_menu_gate_refuses_a_lan_joiner_and_a_server_managed_seat_and_accepts_the_host() {
    let (mut joiner, menu, panels, probe) = dev_rig("dev-joiner", SessionPolicy::ServerManaged, true);
    assert_eq!(menu.session_policy(), SessionPolicy::ServerManaged, "a seat is server managed until the host says otherwise");
    assert!(!menu.is_available());
    assert!(matches!(menu.open(), Err(DevMenuError::NotHost)));
    assert!(!panels.is_open(dev_menu::PANEL_ID));
    assert!(matches!(menu.send(dev_wire::Request::SetLevel { target: 5 }), Err(DevMenuError::NotHost)));
    assert_eq!(joiner.pump(), 0, "the gate stops the request before the wire");
    assert!(!toggle_key(&joiner, dev_menu::MOD_ID, dev_menu::TOGGLE_ACTION, true), "the hotkey stays unconsumed on a joiner");
    assert!(menu.messages().iter().all(|entry| entry.severity == Severity::Refused), "{:?}", menu.messages());
    assert!(probe.dev.lock().unwrap().is_empty());

    menu.set_session_policy(SessionPolicy::SinglePlayer);
    menu.open().unwrap();
    menu.set_session_policy(SessionPolicy::ServerManaged);
    assert!(!menu.is_open(), "losing the host seat closes the open panel");

    // A patched client that still sends: the server answers NOT_HOST and the log says so.
    menu.set_session_policy(SessionPolicy::LanHost);
    menu.clear_messages();
    menu.send(dev_wire::Request::Spawn { kind: 0, index: 0 }).unwrap();
    assert_eq!(joiner.pump(), 1);
    let latest = menu.latest_message().expect("the reply is logged");
    assert_eq!(latest.severity, Severity::Refused);
    assert_eq!(latest.text, "Spawn refused, you are not the host of this game");
    assert!(probe.dev.lock().unwrap().is_empty(), "the server did not carry the request out");

    let (mut host, lan_menu, _panels, lan_probe) = dev_rig("dev-lan", SessionPolicy::LanHost, true);
    lan_menu.set_session_policy(SessionPolicy::LanHost);
    lan_menu.send(dev_wire::Request::SetStat { stat: 14, value: 1000 }).unwrap();
    assert_eq!(host.pump(), 1);
    assert_eq!(*lan_probe.dev.lock().unwrap(), vec![dev_wire::Request::SetStat { stat: 14, value: 1000 }]);
    assert_eq!(lan_menu.latest_message().unwrap().text, "Set stat: done on the host");

    host.push(dev_menu::MOD_ID, &dev_wire::encode_reply(dev_wire::OP_SPAWN, dev_wire::STATUS_NO_CATALOG, "")).unwrap();
    assert_eq!(lan_menu.latest_message().unwrap().severity, Severity::Error);
    host.push(dev_menu::MOD_ID, &[dev_wire::OP_REPLY, 1]).unwrap();
    assert_eq!(lan_menu.latest_message().unwrap().text, "malformed reply from the server");
}

/// The exported feature packages are `median-xl-2012-<name>` and name their builtin with `builtin_plugin`.
const PREFIXED: &str = "median-xl-2012-";

#[test]
fn feature_packages_with_their_own_ids_reach_their_server_channel_keys_and_overlay_handles() {
    let dev_id: &'static str = "median-xl-2012-dev-menu";
    let panels = PanelHost::new();
    let probe = Probe::default();
    let plugin = DevMenuPlugin::new(panels.clone());
    let menu = plugin.menu();
    let package = Package::new(dev_id).running(dev_menu::MOD_ID).with_file("data/devmenu/catalog.tsv", CATALOG);
    let server = DevServer { policy: SessionPolicy::SinglePlayer, probe: probe.clone() };
    let mut rig = Rig::new("dev-prefixed", vec![package], vec![(dev_menu::MOD_ID, once(plugin))], vec![(dev_id, Box::new(server))]);
    assert!(dev_id.starts_with(PREFIXED) && menu.is_enabled(), "the overlay handle sees the package enabled under its manifest id");
    menu.set_session_policy(SessionPolicy::SinglePlayer);
    assert!(!toggle_key(&rig, dev_menu::MOD_ID, dev_menu::TOGGLE_ACTION, true), "the builtin's own name is not a package id");
    assert!(toggle_key(&rig, dev_id, dev_menu::TOGGLE_ACTION, true) && menu.is_open(), "the package's F12 key opens the menu");
    assert_eq!(panels.owner_of(dev_menu::PANEL_ID).as_deref(), Some(dev_id));
    menu.send(dev_wire::Request::Travel { level: 2 }).unwrap();
    assert_eq!(rig.pump(), 1, "the request leaves over the channel the server assigned to the package");
    assert_eq!(*probe.dev.lock().unwrap(), vec![dev_wire::Request::Travel { level: 2 }]);
    rig.manager.disable_mod(dev_id).unwrap();
    assert!(!menu.is_enabled() && !panels.is_open(dev_menu::PANEL_ID));

    let belt_id: &'static str = "median-xl-2012-belt-refill";
    let state = TempDir::new("belt-prefixed");
    let belt = BeltRefillPlugin::new(Some(state.path().join(belt_refill::STATE_FILE)));
    let mut rig = Rig::new("belt-prefixed", vec![Package::new(belt_id).running(belt_refill::MOD_ID)], vec![(belt_refill::MOD_ID, once(belt.clone()))], vec![(belt_id, Box::new(BeltServer { opted_in: false }))]);
    assert!(belt.is_enabled());
    rig.enter_world();
    rig.pump();
    assert_eq!(rig.received_for(belt_id), vec![belt_wire::encode_request(belt_wire::Request::Query)], "a world entry asks the package's channel for the status");
    assert!(toggle_key(&rig, belt_id, belt_refill::ACTION_TOGGLE, true) && !toggle_key(&rig, belt_refill::MOD_ID, belt_refill::ACTION_TOGGLE, true));
    rig.pump();
    assert!(belt.enabled(), "the server's status reply reaches the plugin");

    let pages_id: &'static str = "median-xl-2012-player-pages";
    let handle = PlayerPagesHandle::new();
    let server = PagesServer { pages: vec![page(5, 10, 4, "Satchel")], verdict: pages::Verdict::Accepted, items: Vec::new(), probe: Probe::default() };
    let mut rig = Rig::new("pages-prefixed", vec![Package::new(pages_id).running(player_pages::MOD_ID)], vec![(player_pages::MOD_ID, once(PlayerPagesPlugin::with_handle(handle.clone())))], vec![(pages_id, Box::new(server))]);
    rig.enter_world();
    assert_eq!(rig.pump(), 1);
    assert!(handle.is_accepted(), "the Hello went to the package's channel and the Welcome came back");
}

#[test]
fn dev_menu_without_a_catalog_reports_the_reason() {
    let (_rig, menu, _panels, _probe) = dev_rig("dev-nocatalog", SessionPolicy::SinglePlayer, false);
    let first = menu.messages().into_iter().next().expect("the load failure is logged");
    assert_eq!(first.severity, Severity::Error);
    assert!(first.text.starts_with("dev menu catalog unavailable: cannot read catalog"), "{}", first.text);
    assert!(dev_menu::read_catalog(Path::new("does-not-exist")).error.contains("cannot read catalog"));
}

fn recorder(rig: &Rig, hook: &str) -> Arc<Mutex<Vec<serde_json::Value>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    rig.hooks.register_json(hook, "probe", Phase::After, 0, move |value| {
        sink.lock().unwrap().push(value.clone());
        HookFlow::Continue
    });
    seen
}

const TELEMETRY: &str = "combat-telemetry";

fn telemetry_rig(tag: &str, handle: &TelemetryHandle, probe: &Probe) -> Rig {
    Rig::new(
        tag,
        vec![Package::new(TELEMETRY)],
        vec![(TELEMETRY, once(CombatTelemetryPlugin::with_handle(handle.clone())))],
        vec![(TELEMETRY, Box::new(TelemetryServer { probe: probe.clone() }))],
    )
}

#[test]
fn combat_telemetry_subscription_frames_streams_and_hook_redispatch() {
    let probe = Probe::default();
    let handle = TelemetryHandle::default();
    let mut rig = telemetry_rig("telemetry", &handle, &probe);
    rig.enter_world();
    let (timers, damage, diff) = (recorder(&rig, HOOK_BUFF_TIMERS), recorder(&rig, HOOK_DAMAGE), recorder(&rig, HOOK_BUFF_DIFF));

    let timer_frame = &encode_buff_timers(5, &[StateTimer { state: 9, remaining_frames: 100 }])[0];
    rig.push(TELEMETRY, timer_frame).unwrap();
    assert!(timers.lock().unwrap().is_empty(), "with no subscriber the client drops every telemetry frame");

    assert_eq!(handle.set_subscriber("probe", STREAM_ALL), Ok(STREAM_ALL));
    rig.pump();
    assert_eq!(*probe.streams.lock().unwrap(), vec![STREAM_ALL], "the union reaches the server as one Subscribe");
    assert_eq!(rig.received_for(TELEMETRY)[0], vec![telemetry_wire::SUB_SUBSCRIBE, STREAM_ALL]);

    rig.push(TELEMETRY, timer_frame).unwrap();
    let hit = HitEvent { victim_guid: 5, phys: 12, fire: 3, hit_flags: 0x20, ..HitEvent::default() };
    rig.push(TELEMETRY, &encode_damage_batches(&[&hit])[0]).unwrap();
    rig.push(TELEMETRY, &encode_buff_chunks(8, &[3, 4], &[9])[0]).unwrap();
    assert_eq!(*timers.lock().unwrap(), vec![serde_json::json!({"unit": 5, "timers": [{"state": 9, "remaining_frames": 100}]})]);
    assert_eq!(*damage.lock().unwrap(), vec![serde_json::json!({"victim": 5, "hit_flags": 32, "physical": 12, "magic": 0, "fire": 3, "cold": 0, "lightning": 0, "poison": 0})]);
    assert_eq!(*diff.lock().unwrap(), vec![serde_json::json!({"unit": 8, "added": [3, 4], "removed": [9]})]);
    assert_eq!(handle.latest_timers()[&5], vec![StateTimer { state: 9, remaining_frames: 100 }]);
    assert_eq!(handle.latest_buffs()[&8].iter().copied().collect::<Vec<_>>(), vec![3, 4]);

    let delivered = rig.push(TELEMETRY, &[telemetry_wire::SUB_DAMAGE, 9]).unwrap();
    assert_eq!(delivered.as_deref(), Some(TELEMETRY), "a truncated damage frame is dropped, not fatal");
    assert_eq!(damage.lock().unwrap().len(), 1);

    {
        let _caller = d2_mod::hooks::enter_dispatch_caller("probe-b");
        let mut request = vec![telemetry_wire::SUB_SUBSCRIBE, STREAM_BUFFS];
        let report = rig.hooks.dispatch_serialized(d2r_client_core::mods::combat_telemetry::SERVICE_SUBSCRIBE, &mut request);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    assert_eq!(rig.pump(), 0, "a union that did not change is not sent again");
    assert_eq!(handle.remove_subscriber("probe"), STREAM_BUFFS, "the service caller keeps its own subscription");
    rig.pump();
    assert_eq!(probe.streams.lock().unwrap().last(), Some(&STREAM_BUFFS));
    rig.push(TELEMETRY, &encode_damage_batches(&[&hit])[0]).unwrap();
    assert_eq!(damage.lock().unwrap().len(), 1, "damage is off once only the buff stream remains");
    assert_eq!(handle.remove_subscriber("probe-b"), 0);
    rig.pump();
    assert_eq!(probe.streams.lock().unwrap().last(), Some(&0));
}

#[test]
fn combat_telemetry_hover_requests_are_rate_limited_per_window() {
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(10_000));
    let reader = Arc::clone(&clock);
    let handle = TelemetryHandle::with_clock(Box::new(move || reader.load(Ordering::SeqCst)));
    let mut rig = telemetry_rig("hover", &handle, &Probe::default());
    assert!(!handle.hover(1), "hover needs the monster stream");
    handle.set_subscriber("probe", STREAM_MONSTER).unwrap();
    for unit in 0..8 {
        assert!(handle.hover(unit), "hover {unit} is inside the burst");
    }
    assert!(!handle.hover(9), "the ninth hover in one window is dropped");
    clock.fetch_add(1000, Ordering::SeqCst);
    assert!(handle.hover(9), "a new window allows hovers again");
    rig.pump();
    let frames: Vec<_> = rig.received_for(TELEMETRY).into_iter().filter_map(|f| telemetry_wire::decode_client_message(&f)).collect();
    assert_eq!(frames.len(), 1 + 9, "one Subscribe and nine accepted hovers reached the server");
    assert_eq!(frames[9], telemetry_wire::ClientMessage::Hover { unit: 9 });
}

#[test]
fn zero_x_ec_framing_and_channel_routing_reject_what_does_not_belong() {
    let dir = TempDir::new("framing-state");
    let (mut rig, _belt) = belt_rig("framing", &dir.path().join("state.json"), false);
    let channel = rig.channel(belt_refill::MOD_ID);
    let too_big = vec![0u8; d2_gs::d2r::MAX_MOD_MESSAGE_PAYLOAD + 1];

    let unmapped = encode_outbound_mod_message(60_000, &[belt_wire::OP_STATUS, 1]).unwrap();
    assert_eq!(rig.sender.dispatch_s2c_frame_on(&mut rig.manager, &unmapped), Ok(None), "an unmapped channel is ignored");
    assert!(rig.sender.dispatch_s2c_frame_on(&mut rig.manager, &[0x01, 0x02, 0x03]).unwrap_err().contains("failed to decode 0xEC"));
    assert!(encode_outbound_mod_message(0, &[1]).is_err(), "channel 0 is reserved");
    assert!(encode_outbound_mod_message(channel, &too_big).is_err(), "the payload cap is enforced when framing");

    let sender: Arc<dyn d2_mod::ModNetSender> = rig.sender.clone();
    assert!(sender.send_mod_message(d2_mod::ModNetTarget::Broadcast, channel, &[1]).is_err(), "a client only talks to the server");
    assert!(sender.send_mod_message(d2_mod::ModNetTarget::Server, 60_000, &[1]).is_err(), "a channel the manifest never assigned is refused");
    assert!(sender.send_mod_message(d2_mod::ModNetTarget::Server, channel, &too_big).is_err());
    assert_eq!(sender.channel_for_mod(belt_refill::MOD_ID), Some(channel));
    assert_eq!(rig.sender.mod_for_channel(channel).as_deref(), Some(belt_refill::MOD_ID));

    rig.manager.disable_mod(belt_refill::MOD_ID).unwrap();
    assert_eq!(rig.push(belt_refill::MOD_ID, &[belt_wire::OP_STATUS, 1]), Ok(None), "a disabled package receives nothing");
    rig.sender.detach();
    assert!(sender.send_mod_message(d2_mod::ModNetTarget::Server, channel, &[1]).unwrap_err().contains("no active D2R mod network session"));
}

const BUILTIN_IDS: [&str; 7] = [player_pages::MOD_ID, stash_tabs::MOD_ID, stash_send::MOD_ID, belt_refill::MOD_ID, vendor_refresh::MOD_ID, dev_menu::MOD_ID, TELEMETRY];

#[test]
fn the_client_registers_every_builtin_feature_package() {
    let mut manager = ModManager::new(Arc::new(HookRegistry::new()));
    d2r_client_core::mods::register_client_builtins(&mut manager);
    let names = manager.builtins_mut().names().into_iter().map(str::to_owned).collect::<Vec<_>>();
    for id in BUILTIN_IDS {
        assert!(names.iter().any(|name| name == id), "{id} is registered: {names:?}");
    }
    assert_eq!(d2r_client_core::mods::combat_telemetry::MOD_ID, TELEMETRY);
}

/// Live negotiation against an already running `d2-server`; the Windows test process cannot spawn the Linux binary itself.
#[test]
fn live_d2_server_negotiates_the_builtin_feature_channels_when_an_address_is_provided() {
    use d2_gs::d2r::{Profile, ALL_CAPABILITIES};
    use d2_tables::DataProfile;
    use d2r_client_core::wire::mod_protocol::{installed_client_mods, probe_open_d2r_with_mods};

    let Some(address) = std::env::var("D2_SERVER_ADDR").ok().and_then(|text| text.parse().ok()) else {
        eprintln!("E2E SKIP live-d2-server: set D2_SERVER_ADDR=<loopback ip:port of a running d2-server --d2r serve-*> to run the live 0xE9 negotiation");
        return;
    };
    let dir = TempDir::new("live");
    let mut manager = ModManager::new(Arc::new(HookRegistry::new()));
    d2r_client_core::mods::register_client_builtins(&mut manager);
    for id in BUILTIN_IDS {
        let package = dir.path().join(id);
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join("mod.toml"), format!("id = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\nrequired = false\nbuiltin_plugin = \"{id}\"\n")).unwrap();
    }
    manager.discover_dir(dir.path()).unwrap();
    manager.enable_all().unwrap();
    let installed = installed_client_mods(&manager);
    assert_eq!(installed.len(), BUILTIN_IDS.len());

    let profile = Profile::for_data_profile(95032, ALL_CAPABILITIES, DataProfile::D2r34Extended);
    let (manifest, channels) = probe_open_d2r_with_mods(address, Duration::from_secs(10), profile, &installed).unwrap_or_else(|e| panic!("live negotiation failed: {e:?}"));
    eprintln!("E2E LIVE d2-server manifest: {:?}", manifest.mods.iter().map(|m| (&m.mod_id, m.channel_id)).collect::<Vec<_>>());
    for entry in &manifest.mods {
        assert_eq!(channels.channel_for(&entry.mod_id), Some(entry.channel_id), "{} keeps the channel the server assigned", entry.mod_id);
    }
    assert!(!manifest.mods.is_empty(), "the server advertises at least one feature package");
}
