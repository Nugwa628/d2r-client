//! Client side of the `stash-tabs` feature package: named shared stash tabs over a dedicated mod channel.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use d2_mod::net::builtin_wire::pages::{
    decode_move_done, decode_welcome, encode_hello, encode_move, MoveDone, MoveMsg, MoveResult, Reader, Verdict, Welcome,
    MSG_LAYOUT, MSG_MOVE_DONE, MSG_WELCOME, PROTOCOL,
};
use d2_mod::net::builtin_wire::stash_tabs::{decode_switch_done, decode_tab_list, encode_switch, SwitchDone, TabEntry, TabList, MSG_SWITCH_DONE};
use d2_mod::{
    HookFlow, LifecycleFrameTick, LifecycleWorldEnter, LifecycleWorldLeave, LogLevel, ModContext, ModNetSender, ModNetTarget, ModPlugin,
    ModResult, Phase, PluginMetadata,
};
use d2r_ui::stash_tabs::NamedTab;

use super::package::PackageId;

/// Built-in plugin name shared with the server side of the same package.
pub const MOD_ID: &str = "stash-tabs";

/// Plugin version text sent in `Hello`.
pub const PLUGIN_VERSION: &str = "1.0.0";

const MAX_MESSAGES: usize = 32;

/// Splits the wire filter text (comma separated type codes) into trimmed, non-empty codes.
pub fn split_filter(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|code| !code.is_empty()).map(str::to_owned).collect()
}

fn type_code(code: &str) -> &str {
    code.trim_matches(|c: char| c == ' ' || c == '\0')
}

fn listed(codes: &[String]) -> impl Iterator<Item = &str> {
    codes.iter().map(|code| type_code(code)).filter(|code| !code.is_empty())
}

fn names_any(codes: &[String], item_types: &[&str]) -> bool {
    listed(codes).any(|code| item_types.iter().any(|t| type_code(t) == code))
}

/// UI hint only, the server stays authoritative: empty allow admits all, deny wins, codes match exactly (case-sensitive, no wildcards) against the item's type and its ancestors.
pub fn filter_permits(allow: &[String], deny: &[String], item_types: &[&str]) -> bool {
    (listed(allow).next().is_none() || names_any(allow, item_types)) && !names_any(deny, item_types)
}

/// UI hint only, the server stays authoritative: whether `tab`'s allow and deny lists admit an item of `item_types`.
pub fn tab_permits(tab: &NamedTab, item_types: &[&str]) -> bool {
    filter_permits(&tab.allow, &tab.deny, item_types)
}

fn named_tab(entry: &TabEntry) -> NamedTab {
    NamedTab {
        tab: u16::from(entry.index),
        page: u16::from(entry.page),
        w: entry.tab.width,
        h: entry.tab.height,
        name: entry.tab.name.clone(),
        allow: split_filter(&entry.tab.allow),
        deny: split_filter(&entry.tab.deny),
    }
}

/// Why a switch or move request was not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// The server has not accepted the handshake (or the session was reset).
    NotAccepted,
    /// The tab number is not in the server's tab list.
    UnknownTab(u8),
    /// The mod network sender refused the frame.
    Send(String),
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAccepted => f.write_str("stash tabs are not available on this server"),
            Self::UnknownTab(tab) => write!(f, "unknown stash tab {tab}"),
            Self::Send(reason) => write!(f, "could not send the stash tabs request: {reason}"),
        }
    }
}

impl std::error::Error for RequestError {}

fn refusal(result: MoveResult) -> &'static str {
    match result {
        MoveResult::NotWelcome => "the stash tabs handshake is not complete",
        MoveResult::UnknownSlot => "no such stash tab",
        MoveResult::NotFound => "the item was not found",
        MoveResult::OutOfBounds => "it does not fit there",
        MoveResult::Denied => "the tab does not accept that item",
        MoveResult::RateLimited => "too many requests, try again shortly",
        MoveResult::Unsupported => "the server does not support stash tabs here",
        MoveResult::Moved | MoveResult::Swapped => "unexpected reply",
    }
}

fn tab_label(tabs: &[NamedTab], tab: u8) -> String {
    tabs.iter().find(|t| t.tab == u16::from(tab)).map_or_else(|| format!("tab {tab}"), |t| t.name.clone())
}

#[derive(Default)]
struct Session {
    accepted: bool,
    active_tab: u8,
    expected_frames: u8,
    frames: BTreeMap<u8, Vec<TabEntry>>,
    tabs: Vec<NamedTab>,
    next_seq: u32,
}

#[derive(Default)]
struct State {
    package: PackageId,
    sender: Option<Arc<dyn ModNetSender>>,
    world_active: bool,
    channel: Option<u16>,
    hello_sent: bool,
    session: Session,
    messages: VecDeque<String>,
}

impl State {
    fn push_message(&mut self, text: String) {
        if self.messages.len() >= MAX_MESSAGES {
            self.messages.pop_front();
        }
        self.messages.push_back(text);
    }

    fn clear_session(&mut self) {
        self.session = Session::default();
        self.messages.clear();
        self.hello_sent = false;
    }

    fn send(&self, payload: &[u8]) -> Result<(), RequestError> {
        let sender = self.sender.as_ref().ok_or_else(|| RequestError::Send("no mod network sender".into()))?;
        let channel = sender.channel_for_mod(MOD_ID).ok_or_else(|| RequestError::Send("channel not attached".into()))?;
        sender.send_mod_message(ModNetTarget::Server, channel, payload).map_err(RequestError::Send)
    }

    // Follows channel attach and detach, and sends the pending `Hello` once a world is entered and the channel exists.
    fn sync(&mut self) {
        let current = self.sender.as_ref().and_then(|s| s.channel_for_mod(MOD_ID));
        if current != self.channel {
            self.clear_session();
            self.channel = current;
        }
        if self.world_active && !self.hello_sent && current.is_some() && self.send(&encode_hello(PROTOCOL, PLUGIN_VERSION)).is_ok() {
            self.hello_sent = true;
        }
    }

    fn enter_world(&mut self) {
        self.world_active = true;
        self.clear_session();
        self.sync();
    }

    fn leave_world(&mut self) {
        self.world_active = false;
        self.clear_session();
    }

    fn handle_frame(&mut self, payload: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(payload);
        match r.u16().ok_or("frame shorter than its message id")? {
            MSG_WELCOME => self.on_welcome(decode_welcome(r).ok_or("malformed Welcome frame")?),
            MSG_LAYOUT => self.on_tab_list(decode_tab_list(r).ok_or("malformed TabList frame")?)?,
            MSG_SWITCH_DONE => self.on_switch_done(decode_switch_done(r).ok_or("malformed SwitchDone frame")?),
            MSG_MOVE_DONE => self.on_move_done(decode_move_done(r).ok_or("malformed MoveDone frame")?),
            id => return Err(format!("unknown message id {id}")),
        }
        Ok(())
    }

    fn on_welcome(&mut self, welcome: Welcome) {
        self.session = Session::default();
        let verdict = if welcome.protocol == PROTOCOL { welcome.verdict } else { Verdict::ProtocolMismatch };
        match verdict {
            Verdict::Accepted => {
                self.session.accepted = true;
                self.session.expected_frames = welcome.layout_frames;
            }
            Verdict::ProtocolMismatch => self.push_message("Stash tabs unavailable: the server speaks a different protocol version.".into()),
            Verdict::NoStash => self.push_message("Stash tabs unavailable: there is no shared stash for this character.".into()),
        }
    }

    fn on_tab_list(&mut self, list: TabList) -> Result<(), String> {
        let session = &mut self.session;
        if !session.accepted || session.expected_frames == 0 {
            return Err("TabList frame outside an accepted handshake".into());
        }
        if list.total != session.expected_frames || list.index >= list.total {
            return Err(format!("TabList frame {} of {} does not match the {} announced", list.index, list.total, session.expected_frames));
        }
        session.frames.insert(list.index, list.tabs);
        if session.frames.len() == usize::from(session.expected_frames) {
            let mut tabs: Vec<NamedTab> = std::mem::take(&mut session.frames).values().flatten().map(named_tab).collect();
            tabs.sort_by_key(|t| t.tab);
            session.tabs = tabs;
        }
        Ok(())
    }

    fn on_switch_done(&mut self, done: SwitchDone) {
        if done.result == MoveResult::Moved {
            if self.session.accepted {
                self.session.active_tab = done.tab;
            }
            return;
        }
        let label = tab_label(&self.session.tabs, done.tab);
        self.push_message(format!("Cannot switch to {label}: {}.", refusal(done.result)));
    }

    fn on_move_done(&mut self, done: MoveDone) {
        let (slot, x, y) = (done.msg.slot, done.msg.x, done.msg.y);
        let label = tab_label(&self.session.tabs, slot);
        let text = match done.result {
            MoveResult::Moved => format!("Item moved to {label} ({x}, {y})."),
            MoveResult::Swapped => format!("Item moved to {label} ({x}, {y}); the item that was there is now on your cursor."),
            refused => format!("Cannot move the item to {label}: {}.", refusal(refused)),
        };
        self.push_message(text);
    }
}

/// Shared view of the plugin's session: clones share one state, so the plugin and the client UI can both hold one.
#[derive(Clone, Default)]
pub struct StashTabsHandle {
    state: Arc<Mutex<State>>,
}

impl StashTabsHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// The process-wide handle used by [`StashTabsPlugin::default`].
    pub fn global() -> Self {
        static GLOBAL: OnceLock<StashTabsHandle> = OnceLock::new();
        GLOBAL.get_or_init(StashTabsHandle::new).clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The server's tab list, published whole once every `TabList` frame arrived (empty before).
    pub fn tabs(&self) -> Vec<NamedTab> {
        self.lock().session.tabs.clone()
    }

    /// The server-confirmed active tab; `None` until the handshake is accepted.
    pub fn active_tab(&self) -> Option<u8> {
        let state = self.lock();
        state.session.accepted.then_some(state.session.active_tab)
    }

    /// Whether the server accepted the `Hello` handshake of this session.
    pub fn is_accepted(&self) -> bool {
        self.lock().session.accepted
    }

    /// Drains the queued message-log lines in arrival order.
    pub fn take_messages(&self) -> Vec<String> {
        self.lock().messages.drain(..).collect()
    }

    /// Follows channel attach and detach and sends a pending `Hello`; the plugin also calls it on every frame tick.
    pub fn sync(&self) {
        self.lock().sync();
    }

    /// Asks the server to make `tab` active; the answer arrives as `SwitchDone`.
    pub fn switch(&self, tab: u8) -> Result<(), RequestError> {
        let mut state = self.lock();
        state.sync();
        if !state.session.accepted {
            return Err(RequestError::NotAccepted);
        }
        if !state.session.tabs.iter().any(|t| t.tab == u16::from(tab)) {
            return Err(RequestError::UnknownTab(tab));
        }
        state.send(&encode_switch(tab))
    }

    /// Asks the server to move item `guid` to cell (`x`, `y`) of `tab`; returns the request's sequence number, the answer arrives as `MoveDone`.
    pub fn request_move(&self, guid: u32, tab: u8, x: u8, y: u8) -> Result<u32, RequestError> {
        let mut state = self.lock();
        state.sync();
        if !state.session.accepted {
            return Err(RequestError::NotAccepted);
        }
        if !state.session.tabs.iter().any(|t| t.tab == u16::from(tab)) {
            return Err(RequestError::UnknownTab(tab));
        }
        let seq = state.session.next_seq.wrapping_add(1);
        state.send(&encode_move(&MoveMsg { seq, guid, slot: tab, x, y }))?;
        state.session.next_seq = seq;
        Ok(seq)
    }
}

/// Client plugin of the `stash-tabs` package; drive and read it through its [`StashTabsHandle`].
pub struct StashTabsPlugin {
    handle: StashTabsHandle,
}

impl StashTabsPlugin {
    pub fn new(handle: StashTabsHandle) -> Self {
        Self { handle }
    }
}

impl Default for StashTabsPlugin {
    fn default() -> Self {
        Self::new(StashTabsHandle::global())
    }
}

impl ModPlugin for StashTabsPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(MOD_ID, "Stash Tabs", PLUGIN_VERSION);
        meta.required = false;
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        {
            let mut state = self.handle.lock();
            state.package.bind(ctx);
            let sender = ctx.net_sender().map(|sender| state.package.sender(MOD_ID, sender));
            state.sender = sender;
            state.sync();
        }
        let handle = self.handle.clone();
        ctx.register_hook::<LifecycleWorldEnter, _>(Phase::After, 0, move |_| {
            handle.lock().enter_world();
            HookFlow::Continue
        });
        let handle = self.handle.clone();
        ctx.register_hook::<LifecycleWorldLeave, _>(Phase::After, 0, move |_| {
            handle.lock().leave_world();
            HookFlow::Continue
        });
        let handle = self.handle.clone();
        ctx.register_hook::<LifecycleFrameTick, _>(Phase::After, 0, move |_| {
            handle.lock().sync();
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_disable(&mut self, _: &mut ModContext) -> ModResult<()> {
        let mut state = self.handle.lock();
        state.leave_world();
        state.sender = None;
        state.channel = None;
        state.package.unbind();
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, _sender_id: u32, _channel_id: u16, payload: &[u8]) -> ModResult<()> {
        let outcome = self.handle.lock().handle_frame(payload);
        if let Err(reason) = outcome {
            ctx.log(LogLevel::Warn, &format!("ignored a stash tabs frame: {reason}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use d2_mod::net::builtin_wire::pages::{encode_move_done, encode_welcome, layout_frames};
    use d2_mod::net::builtin_wire::stash_tabs::{encode_switch_done, encode_tab, Tab};
    use d2_mod::{HookRegistry, LifecycleFrameTickPayload, LifecycleWorldEnterPayload, LifecycleWorldLeavePayload, ModManager};

    use super::*;

    const CHANNEL: u16 = 7;

    #[derive(Default)]
    struct RecordingSender {
        channel: Mutex<Option<u16>>,
        sent: Mutex<Vec<(ModNetTarget, u16, Vec<u8>)>>,
    }

    impl RecordingSender {
        fn attach(&self) {
            *self.channel.lock().unwrap() = Some(CHANNEL);
        }

        fn detach(&self) {
            *self.channel.lock().unwrap() = None;
        }

        fn sent(&self) -> Vec<(ModNetTarget, u16, Vec<u8>)> {
            self.sent.lock().unwrap().clone()
        }

        fn payloads(&self) -> Vec<Vec<u8>> {
            self.sent().into_iter().map(|(_, _, p)| p).collect()
        }
    }

    impl ModNetSender for RecordingSender {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.sent.lock().unwrap().push((target, channel_id, payload.to_vec()));
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            (mod_id == MOD_ID).then(|| *self.channel.lock().unwrap()).flatten()
        }
    }

    struct Rig {
        hooks: Arc<HookRegistry>,
        manager: ModManager,
        sender: Arc<RecordingSender>,
        handle: StashTabsHandle,
    }

    impl Rig {
        fn new(attached: bool) -> Self {
            let hooks = Arc::new(HookRegistry::new());
            let mut manager = ModManager::new(Arc::clone(&hooks));
            let sender = Arc::new(RecordingSender::default());
            if attached {
                sender.attach();
            }
            manager.set_net_sender(sender.clone());
            let handle = StashTabsHandle::new();
            manager.register_plugin(Box::new(StashTabsPlugin::new(handle.clone()))).unwrap();
            manager.enable_all().unwrap();
            Self { hooks, manager, sender, handle }
        }

        fn enter(&self) {
            self.hooks.dispatch::<LifecycleWorldEnter>(&mut LifecycleWorldEnterPayload { area_id: 1, act: 0, difficulty: 0 });
        }

        fn leave(&self) {
            self.hooks.dispatch::<LifecycleWorldLeave>(&mut LifecycleWorldLeavePayload { area_id: 1 });
        }

        fn tick(&self) {
            self.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: 1, dt_seconds: 0.016 });
        }

        fn recv(&mut self, frame: &[u8]) {
            assert!(self.manager.dispatch_net_message(MOD_ID, 0, CHANNEL, frame).unwrap());
        }

        fn accept(&mut self, tabs: &[Tab]) {
            self.recv(&encode_welcome(Verdict::Accepted, tab_frames(tabs).len() as u8, "1.0.0"));
            for frame in tab_frames(tabs) {
                self.recv(&frame);
            }
        }
    }

    fn tab(name: &str, allow: &str, deny: &str) -> Tab {
        Tab { name: name.into(), width: 10, height: 4, allow: allow.into(), deny: deny.into() }
    }

    fn tab_frames(tabs: &[Tab]) -> Vec<Vec<u8>> {
        let entries: Vec<Vec<u8>> = tabs.iter().enumerate().map(|(i, t)| encode_tab(i as u8, 3 + i as u8, t)).collect();
        layout_frames(&entries)
    }

    fn hello_frame() -> Vec<u8> {
        let mut expected = vec![1, 0, 1, 0];
        expected.extend_from_slice(b"1.0.0");
        expected.resize(20, 0);
        expected
    }

    fn two_tabs() -> [Tab; 2] {
        [tab("Gems", "gem,rune", ""), tab("Charms", "", "key")]
    }

    #[test]
    fn world_enter_sends_hello_to_the_server_on_the_channel() {
        let rig = Rig::new(true);
        assert!(rig.sender.sent().is_empty());
        rig.enter();
        assert_eq!(rig.sender.sent(), vec![(ModNetTarget::Server, CHANNEL, hello_frame())]);
        assert_eq!(rig.sender.payloads()[0], encode_hello(PROTOCOL, PLUGIN_VERSION));
        rig.tick();
        assert_eq!(rig.sender.sent().len(), 1, "Hello is sent once per world enter");
    }

    #[test]
    fn hello_waits_for_a_channel_attached_after_world_enter() {
        let rig = Rig::new(false);
        rig.enter();
        rig.tick();
        assert!(rig.sender.sent().is_empty());
        rig.sender.attach();
        rig.tick();
        rig.tick();
        assert_eq!(rig.sender.payloads(), vec![hello_frame()]);
    }

    #[test]
    fn welcome_and_chunked_tab_list_assemble_into_named_tabs() {
        let mut rig = Rig::new(true);
        rig.enter();
        let tabs: Vec<Tab> = (0..40)
            .map(|i| Tab { name: format!("Named tab number {i:02}"), width: 16, height: 16, allow: "weap,armo,misc,gem,rune,char".into(), deny: "tpot,key".into() })
            .collect();
        let frames = tab_frames(&tabs);
        assert!(frames.len() > 1);
        rig.recv(&encode_welcome(Verdict::Accepted, frames.len() as u8, "1.0.0"));
        assert!(rig.handle.is_accepted());
        assert_eq!(rig.handle.active_tab(), Some(0));
        for frame in frames.iter().skip(1) {
            rig.recv(frame);
        }
        assert!(rig.handle.tabs().is_empty(), "a partial list is never published");
        rig.recv(&frames[0]);
        let named = rig.handle.tabs();
        assert_eq!(named.len(), 40);
        assert_eq!(
            named[5],
            NamedTab {
                tab: 5,
                page: 8,
                w: 16,
                h: 16,
                name: "Named tab number 05".into(),
                allow: ["weap", "armo", "misc", "gem", "rune", "char"].map(String::from).to_vec(),
                deny: ["tpot", "key"].map(String::from).to_vec(),
            }
        );
        assert!(named.windows(2).all(|w| w[0].tab < w[1].tab));
    }

    #[test]
    fn empty_filters_map_to_unrestricted_named_tabs() {
        let mut rig = Rig::new(true);
        rig.accept(&[tab("Open", "", "")]);
        let named = rig.handle.tabs();
        assert_eq!((named[0].allow.is_empty(), named[0].deny.is_empty(), named[0].hover_hint()), (true, true, None));
    }

    #[test]
    fn refused_welcomes_stay_unaccepted_and_log_a_message() {
        let mut rig = Rig::new(true);
        rig.recv(&encode_welcome(Verdict::NoStash, 0, "1.0.0"));
        assert!(!rig.handle.is_accepted());
        assert_eq!(rig.handle.active_tab(), None);
        assert_eq!(rig.handle.take_messages(), vec!["Stash tabs unavailable: there is no shared stash for this character."]);
        rig.recv(&encode_welcome(Verdict::ProtocolMismatch, 0, "1.0.0"));
        assert_eq!(rig.handle.take_messages(), vec!["Stash tabs unavailable: the server speaks a different protocol version."]);
        let mut foreign = encode_welcome(Verdict::Accepted, 1, "1.0.0");
        foreign[2..4].copy_from_slice(&(PROTOCOL + 1).to_le_bytes());
        rig.recv(&foreign);
        assert!(!rig.handle.is_accepted(), "a foreign protocol is never accepted");
        assert_eq!(rig.handle.take_messages().len(), 1);
    }

    #[test]
    fn switch_sends_the_frame_and_switch_done_updates_the_active_tab() {
        let mut rig = Rig::new(true);
        assert_eq!(rig.handle.switch(1), Err(RequestError::NotAccepted));
        rig.enter();
        rig.accept(&two_tabs());
        assert_eq!(rig.handle.switch(9), Err(RequestError::UnknownTab(9)));
        rig.handle.switch(1).unwrap();
        assert_eq!(rig.sender.payloads().last().unwrap(), &[3, 0, 1]);
        assert_eq!(rig.handle.active_tab(), Some(0), "the server's SwitchDone decides");
        rig.recv(&encode_switch_done(1, MoveResult::Moved));
        assert_eq!(rig.handle.active_tab(), Some(1));
        assert!(rig.handle.take_messages().is_empty());
    }

    #[test]
    fn failed_switch_done_keeps_the_active_tab_and_logs_the_reason() {
        let mut rig = Rig::new(true);
        rig.accept(&two_tabs());
        rig.recv(&encode_switch_done(1, MoveResult::Moved));
        rig.recv(&encode_switch_done(0, MoveResult::RateLimited));
        rig.recv(&encode_switch_done(9, MoveResult::UnknownSlot));
        assert_eq!(rig.handle.active_tab(), Some(1));
        assert_eq!(
            rig.handle.take_messages(),
            vec!["Cannot switch to Gems: too many requests, try again shortly.", "Cannot switch to tab 9: no such stash tab."]
        );
    }

    #[test]
    fn request_move_sends_golden_bytes_with_increasing_sequence_numbers() {
        let mut rig = Rig::new(true);
        assert_eq!(rig.handle.request_move(10, 0, 1, 2), Err(RequestError::NotAccepted));
        rig.enter();
        rig.accept(&two_tabs());
        assert_eq!(rig.handle.request_move(10, 1, 2, 3), Ok(1));
        assert_eq!(rig.handle.request_move(0x0102_0304, 0, 4, 5), Ok(2));
        assert_eq!(rig.handle.request_move(10, 5, 0, 0), Err(RequestError::UnknownTab(5)));
        let payloads = rig.sender.payloads();
        assert_eq!(payloads[1], [2, 0, 1, 0, 0, 0, 10, 0, 0, 0, 1, 2, 3]);
        assert_eq!(payloads[2], [2, 0, 2, 0, 0, 0, 4, 3, 2, 1, 0, 4, 5]);
        assert_eq!(payloads.len(), 3, "a refused request sends nothing");
    }

    #[test]
    fn every_move_result_is_formatted_for_the_message_log() {
        let mut rig = Rig::new(true);
        rig.accept(&two_tabs());
        let msg = MoveMsg { seq: 1, guid: 10, slot: 0, x: 2, y: 3 };
        let cases = [
            (MoveResult::Moved, "Item moved to Gems (2, 3)."),
            (MoveResult::Swapped, "Item moved to Gems (2, 3); the item that was there is now on your cursor."),
            (MoveResult::NotWelcome, "Cannot move the item to Gems: the stash tabs handshake is not complete."),
            (MoveResult::UnknownSlot, "Cannot move the item to Gems: no such stash tab."),
            (MoveResult::NotFound, "Cannot move the item to Gems: the item was not found."),
            (MoveResult::OutOfBounds, "Cannot move the item to Gems: it does not fit there."),
            (MoveResult::Denied, "Cannot move the item to Gems: the tab does not accept that item."),
            (MoveResult::RateLimited, "Cannot move the item to Gems: too many requests, try again shortly."),
            (MoveResult::Unsupported, "Cannot move the item to Gems: the server does not support stash tabs here."),
        ];
        for (result, expected) in cases {
            rig.recv(&encode_move_done(&msg, result));
            assert_eq!(rig.handle.take_messages(), vec![expected], "{result:?}");
        }
        rig.recv(&encode_move_done(&MoveMsg { slot: 8, ..msg }, MoveResult::UnknownSlot));
        assert_eq!(rig.handle.take_messages(), vec!["Cannot move the item to tab 8: no such stash tab."]);
    }

    #[test]
    fn message_log_is_bounded_and_drops_the_oldest() {
        let mut rig = Rig::new(true);
        rig.accept(&two_tabs());
        for x in 0..40 {
            rig.recv(&encode_move_done(&MoveMsg { seq: 1, guid: 1, slot: 0, x, y: 0 }, MoveResult::Moved));
        }
        let messages = rig.handle.take_messages();
        assert_eq!((messages.len(), messages[0].as_str()), (MAX_MESSAGES, "Item moved to Gems (8, 0)."));
    }

    #[test]
    fn malformed_and_unknown_frames_leave_the_session_untouched() {
        let mut rig = Rig::new(true);
        rig.accept(&two_tabs());
        for frame in [&[][..], &[1][..], &[0x55, 0x55][..], &[104, 0, 1][..], &[102, 0, 1, 2][..], &[101, 0][..]] {
            rig.recv(frame);
        }
        assert!(rig.handle.is_accepted());
        assert_eq!(rig.handle.tabs().len(), 2);
        assert!(rig.handle.take_messages().is_empty());
        let stray = &tab_frames(&two_tabs())[0];
        let mut wrong_total = stray.clone();
        wrong_total[3] = 9;
        rig.recv(&wrong_total);
        assert_eq!(rig.handle.tabs().len(), 2);
    }

    #[test]
    fn world_leave_clears_every_piece_of_session_state() {
        let mut rig = Rig::new(true);
        rig.enter();
        rig.accept(&two_tabs());
        rig.recv(&encode_switch_done(1, MoveResult::Moved));
        rig.recv(&encode_move_done(&MoveMsg { seq: 1, guid: 1, slot: 0, x: 0, y: 0 }, MoveResult::Denied));
        rig.leave();
        assert!(!rig.handle.is_accepted());
        assert_eq!((rig.handle.active_tab(), rig.handle.tabs(), rig.handle.take_messages()), (None, Vec::new(), Vec::new()));
        assert_eq!(rig.handle.request_move(1, 0, 0, 0), Err(RequestError::NotAccepted));
        rig.tick();
        assert_eq!(rig.sender.payloads().len(), 1, "no Hello outside a world");
        rig.enter();
        assert_eq!(rig.sender.payloads().len(), 2, "re-entering a world sends a fresh Hello");
    }

    #[test]
    fn channel_detach_clears_the_session_and_reattach_greets_again() {
        let mut rig = Rig::new(true);
        rig.enter();
        rig.accept(&two_tabs());
        rig.sender.detach();
        rig.tick();
        assert!(!rig.handle.is_accepted());
        assert!(rig.handle.tabs().is_empty());
        rig.sender.attach();
        rig.tick();
        assert_eq!(rig.sender.payloads(), vec![hello_frame(), hello_frame()]);
    }

    #[test]
    fn disabling_the_plugin_resets_state_and_removes_its_hooks() {
        let mut rig = Rig::new(true);
        rig.enter();
        rig.accept(&two_tabs());
        rig.manager.disable_all();
        assert!(!rig.hooks.has_any_hooks());
        assert!(!rig.handle.is_accepted());
        assert_eq!(rig.handle.switch(0), Err(RequestError::NotAccepted));
        rig.enter();
        assert_eq!(rig.sender.payloads().len(), 1);
    }

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn filter_text_splits_into_trimmed_codes() {
        assert_eq!(split_filter(" gem , rune,,"), types(&["gem", "rune"]));
        assert!(split_filter("").is_empty());
    }

    #[test]
    fn filter_allow_list_admits_only_named_types_or_their_descendants() {
        let allow = types(&["gem", "rune"]);
        assert!(filter_permits(&allow, &[], &["gema", "gem"]));
        assert!(filter_permits(&allow, &[], &["rune"]));
        assert!(!filter_permits(&allow, &[], &["weap", "sword"]));
        assert!(!filter_permits(&allow, &[], &[]));
    }

    #[test]
    fn filter_deny_list_wins_over_allow_and_applies_alone() {
        let (allow, deny) = (types(&["weap"]), types(&["sword"]));
        assert!(filter_permits(&allow, &deny, &["axe", "weap"]));
        assert!(!filter_permits(&allow, &deny, &["swor", "sword", "weap"]));
        assert!(filter_permits(&[], &deny, &["gem"]));
        assert!(!filter_permits(&[], &deny, &["sword"]));
    }

    #[test]
    fn filter_without_lists_is_unrestricted() {
        assert!(filter_permits(&[], &[], &["anything"]));
        assert!(filter_permits(&[], &[], &[]));
        assert!(filter_permits(&types(&["", " "]), &types(&[" "]), &["gem"]), "blank entries do not restrict");
    }

    #[test]
    fn filter_matching_is_case_sensitive_trimmed_and_has_no_wildcards() {
        let allow = types(&["gem"]);
        assert!(!filter_permits(&allow, &[], &["GEM"]));
        assert!(!filter_permits(&types(&["Gem"]), &[], &["gem"]));
        assert!(filter_permits(&allow, &[], &["gem "]));
        assert!(filter_permits(&allow, &[], &["gem\0"]));
        assert!(filter_permits(&types(&[" gem "]), &[], &["gem"]));
        assert!(!filter_permits(&types(&["*"]), &[], &["gem"]));
        assert!(!filter_permits(&types(&["ge*"]), &[], &["gem"]));
        assert!(filter_permits(&[], &types(&["*"]), &["gem"]));
    }

    #[test]
    fn tab_permits_uses_the_assembled_named_tab_lists() {
        let mut rig = Rig::new(true);
        rig.accept(&two_tabs());
        let tabs = rig.handle.tabs();
        assert!(tab_permits(&tabs[0], &["gema", "gem"]));
        assert!(!tab_permits(&tabs[0], &["weap"]));
        assert!(tab_permits(&tabs[1], &["weap"]));
        assert!(!tab_permits(&tabs[1], &["misc", "key"]));
    }
}
