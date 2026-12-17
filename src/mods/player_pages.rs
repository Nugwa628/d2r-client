//! Client side of the `player-pages` feature package: handshake, layout assembly and item moves for extra personal inventory pages.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use d2_mod::net::builtin_wire::pages::{
    self, Layout, MoveDone, MoveMsg, MoveResult, PageEntry, Reader, Verdict, Welcome,
};
use d2_mod::hooks::InputAction;
use d2_mod::{
    HookFlow, LifecycleFrameTick, LifecycleWorldEnter, LifecycleWorldLeave, ModContext, ModError,
    ModNetSender, ModNetTarget, ModPlugin, ModResult, Phase, PluginMetadata,
};
use d2r_ui::inventory_tabs::{CellRect, ExtraPageLayout};

use super::package::PackageId;

/// Built-in plugin name shared with the server side of the same package.
pub const MOD_ID: &str = "player-pages";
/// Manifest `[[keybinds]]` action id that toggles the auxiliary extra-page panel.
pub const OPEN_CHARM_TAB_ACTION: &str = "open-charm-tab";

const MAX_PENDING_MOVES: usize = 64;
const MAX_QUEUED_MESSAGES: usize = 64;

/// Why [`PlayerPagesHandle::request_move`] did not send a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveError {
    /// No mod channel is attached to this session.
    NotAttached,
    /// The server has not accepted extra pages for this session (no `Welcome` yet, or it refused).
    NotAccepted,
    /// Too many requests are still waiting for their `MoveDone`.
    TooManyPending,
    /// The channel refused the frame.
    SendFailed(String),
}

impl fmt::Display for MoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAttached => f.write_str("no mod channel is attached"),
            Self::NotAccepted => f.write_str("the server has not accepted extra pages"),
            Self::TooManyPending => f.write_str("too many item moves are still pending"),
            Self::SendFailed(why) => write!(f, "sending the move request failed: {why}"),
        }
    }
}

impl std::error::Error for MoveError {}

/// A chunked `Layout` sequence that is still arriving.
struct Assembly {
    total: u8,
    next: u8,
    pages: Vec<ExtraPageLayout>,
}

#[derive(Default)]
struct State {
    sender: Option<Arc<dyn ModNetSender>>,
    /// Last channel id seen for this mod; a change means the transport was re-bound.
    channel: Option<u16>,
    in_world: bool,
    hello_sent: bool,
    hello_error_reported: bool,
    welcome: Option<Welcome>,
    assembly: Option<Assembly>,
    pages: Vec<ExtraPageLayout>,
    next_seq: u32,
    pending: BTreeMap<u32, MoveMsg>,
    messages: Vec<String>,
    toggle_requested: bool,
    package: PackageId,
}

impl State {
    fn push_message(&mut self, text: String) {
        if self.messages.len() >= MAX_QUEUED_MESSAGES {
            self.messages.remove(0);
        }
        self.messages.push(text);
    }

    /// Drops everything learned from the server; queued messages stay so the UI can still show them.
    fn clear_session(&mut self) {
        self.in_world = false;
        self.hello_sent = false;
        self.hello_error_reported = false;
        self.welcome = None;
        self.assembly = None;
        self.pages.clear();
        self.pending.clear();
        self.toggle_requested = false;
    }

    /// Re-reads the channel id; a detach or re-bind ends the session.
    fn sync_channel(&mut self) -> Option<u16> {
        let now = self.sender.as_ref().and_then(|sender| sender.channel_for_mod(MOD_ID));
        if now != self.channel {
            let was_attached = self.channel.is_some();
            self.channel = now;
            if was_attached {
                self.clear_session();
            }
        }
        self.channel
    }

    fn send(&mut self, payload: &[u8]) -> Result<(), MoveError> {
        let channel = self.sync_channel().ok_or(MoveError::NotAttached)?;
        let sender = self.sender.as_ref().ok_or(MoveError::NotAttached)?;
        sender
            .send_mod_message(ModNetTarget::Server, channel, payload)
            .map_err(MoveError::SendFailed)
    }

    /// Sends `Hello` once per world session as soon as the channel is attached.
    fn poll(&mut self) {
        self.sync_channel();
        if !self.in_world || self.hello_sent {
            return;
        }
        match self.send(&pages::encode_hello(pages::PROTOCOL, env!("CARGO_PKG_VERSION"))) {
            Ok(()) => self.hello_sent = true,
            Err(MoveError::NotAttached) => {}
            Err(err) if !self.hello_error_reported => {
                self.hello_error_reported = true;
                self.push_message(format!("Extra inventory pages: could not reach the server ({err})."));
            }
            Err(_) => {}
        }
    }

    fn enter_world(&mut self) {
        self.clear_session();
        self.in_world = true;
        self.poll();
    }

    fn is_accepted(&self) -> bool {
        self.welcome.as_ref().is_some_and(|w| w.verdict == Verdict::Accepted)
    }

    fn request_move(&mut self, guid: u32, page: u8, x: u8, y: u8) -> Result<u32, MoveError> {
        self.sync_channel().ok_or(MoveError::NotAttached)?;
        if !self.is_accepted() {
            return Err(MoveError::NotAccepted);
        }
        if self.pending.len() >= MAX_PENDING_MOVES {
            return Err(MoveError::TooManyPending);
        }
        let msg = MoveMsg { seq: self.next_seq.max(1), guid, slot: page, x, y };
        self.send(&pages::encode_move(&msg))?;
        self.pending.insert(msg.seq, msg);
        self.next_seq = msg.seq.checked_add(1).unwrap_or(1);
        Ok(msg.seq)
    }

    fn on_frame(&mut self, payload: &[u8]) -> Result<(), String> {
        if payload.len() > pages::MAX_PAYLOAD {
            return Err(format!("frame of {} bytes exceeds the {} byte limit", payload.len(), pages::MAX_PAYLOAD));
        }
        let mut reader = Reader::new(payload);
        match reader.u16() {
            Some(pages::MSG_WELCOME) => {
                let welcome = pages::decode_welcome(reader).ok_or("malformed Welcome frame")?;
                self.on_welcome(welcome)
            }
            Some(pages::MSG_LAYOUT) => {
                let layout = pages::decode_layout(reader).ok_or("malformed Layout frame")?;
                self.on_layout(layout)
            }
            Some(pages::MSG_MOVE_DONE) => {
                let done = pages::decode_move_done(reader).ok_or("malformed MoveDone frame")?;
                self.on_move_done(done);
                Ok(())
            }
            Some(id) => Err(format!("unknown message id {id}")),
            None => Err("empty frame".to_owned()),
        }
    }

    fn on_welcome(&mut self, welcome: Welcome) -> Result<(), String> {
        if !self.hello_sent {
            return Err("Welcome without a Hello".to_owned());
        }
        self.assembly = None;
        self.pages.clear();
        let verdict = if welcome.verdict == Verdict::Accepted && welcome.protocol != pages::PROTOCOL {
            Verdict::ProtocolMismatch
        } else {
            welcome.verdict
        };
        if let Some(refusal) = refusal_text(verdict) {
            self.push_message(refusal.to_owned());
        }
        self.welcome = Some(Welcome { verdict, ..welcome });
        Ok(())
    }

    fn on_layout(&mut self, layout: Layout) -> Result<(), String> {
        let expected_total = match &self.welcome {
            Some(w) if w.verdict == Verdict::Accepted => w.layout_frames,
            _ => return Err("Layout before an accepted Welcome".to_owned()),
        };
        let Layout { index, total, pages } = layout;
        if total == 0 || index >= total {
            self.assembly = None;
            return Err(format!("Layout chunk {index} of {total} is out of range"));
        }
        if index == 0 {
            if total != expected_total {
                self.assembly = None;
                return Err(format!("Layout announces {total} chunks, Welcome announced {expected_total}"));
            }
            self.assembly = Some(Assembly { total, next: 0, pages: Vec::new() });
        }
        let Some(assembly) = self.assembly.as_mut() else {
            return Err(format!("Layout chunk {index} of {total} arrived without chunk 0"));
        };
        if assembly.total != total || assembly.next != index {
            let (want_total, want_index) = (assembly.total, assembly.next);
            self.assembly = None;
            return Err(format!(
                "Layout chunk {index} of {total} is out of order (expected {want_index} of {want_total})"
            ));
        }
        for entry in pages {
            if assembly.pages.iter().any(|existing| existing.page == entry.id) {
                let id = entry.id;
                self.assembly = None;
                return Err(format!("Layout repeats page {id}"));
            }
            assembly.pages.push(page_layout(entry));
        }
        assembly.next += 1;
        if assembly.next == assembly.total {
            self.pages = self.assembly.take().map(|a| a.pages).unwrap_or_default();
        }
        Ok(())
    }

    fn on_move_done(&mut self, done: MoveDone) {
        if self.pending.remove(&done.msg.seq).is_none() {
            return;
        }
        let text = describe_move(&done, &self.pages);
        self.push_message(text);
    }
}

fn refusal_text(verdict: Verdict) -> Option<&'static str> {
    match verdict {
        Verdict::Accepted => None,
        Verdict::ProtocolMismatch => Some("Extra inventory pages are unavailable: the server speaks a different protocol version."),
        Verdict::NoStash => Some("Extra inventory pages are unavailable: this game has no personal stash for them."),
    }
}

fn page_layout(entry: PageEntry) -> ExtraPageLayout {
    ExtraPageLayout {
        page: entry.id,
        cols: entry.cols,
        rows: entry.rows,
        name: entry.name,
        charm_rects: entry.rects.iter().map(|&[x, y, w, h]| CellRect::new(x, y, w, h)).collect(),
    }
}

/// The message-log line for one server verdict on a move request.
fn describe_move(done: &MoveDone, pages: &[ExtraPageLayout]) -> String {
    let MoveMsg { slot, x, y, .. } = done.msg;
    let page = pages
        .iter()
        .find(|p| p.page == slot)
        .map_or_else(|| format!("page {slot}"), |p| format!("\"{}\"", p.name));
    match done.result {
        MoveResult::Moved => format!("Moved the item to {page} ({x}, {y})."),
        MoveResult::Swapped => format!("Swapped the item with the one at {page} ({x}, {y})."),
        MoveResult::NotWelcome => "Extra inventory pages are not active in this game.".to_owned(),
        MoveResult::UnknownSlot => format!("There is no such inventory page: {page}."),
        MoveResult::NotFound => "That item can no longer be found.".to_owned(),
        MoveResult::OutOfBounds => format!("({x}, {y}) is outside {page}."),
        MoveResult::Denied => format!("The server refused to move the item to {page} ({x}, {y})."),
        MoveResult::RateLimited => "Moving items too quickly; try again in a moment.".to_owned(),
        MoveResult::Unsupported => "This server cannot move items between inventory pages.".to_owned(),
    }
}

/// Shared view of the `player-pages` session, held by the plugin (owned by the mod manager) and by the UI.
#[derive(Clone)]
pub struct PlayerPagesHandle(Arc<Mutex<State>>);

impl Default for PlayerPagesHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerPagesHandle {
    /// A handle with its own session state, detached from the process-wide one.
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(State::default())))
    }

    /// The process-wide handle that [`PlayerPagesPlugin::default`] and the window code share.
    pub fn global() -> Self {
        static GLOBAL: OnceLock<PlayerPagesHandle> = OnceLock::new();
        GLOBAL.get_or_init(Self::new).clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Binds the sink used for `Hello` and move requests (the plugin also adopts the one it is enabled with).
    pub fn set_net_sender(&self, sender: Arc<dyn ModNetSender>) {
        self.state().sender = Some(sender);
    }

    /// The assembled extra pages, empty until the server accepted this session and sent its layout.
    pub fn pages(&self) -> Vec<ExtraPageLayout> {
        let mut state = self.state();
        state.sync_channel();
        state.pages.clone()
    }

    /// Whether the server accepted extra pages for this world session.
    pub fn is_accepted(&self) -> bool {
        let mut state = self.state();
        state.sync_channel();
        state.is_accepted()
    }

    /// The server's handshake verdict, `None` until `Welcome` arrived.
    pub fn verdict(&self) -> Option<Verdict> {
        self.state().welcome.as_ref().map(|w| w.verdict)
    }

    /// Drains the lines queued for the client message log.
    pub fn take_messages(&self) -> Vec<String> {
        std::mem::take(&mut self.state().messages)
    }

    /// Drains a pending keybind toggle request emitted by the `open-charm-tab` action.
    pub fn take_toggle_request(&self) -> bool {
        std::mem::take(&mut self.state().toggle_requested)
    }

    /// Asks the server to move item `guid` to cell `x`, `y` of `page`; returns the request's `seq`.
    pub fn request_move(&self, guid: u32, page: u8, x: u8, y: u8) -> Result<u32, MoveError> {
        self.state().request_move(guid, page, x, y)
    }
}

/// The `player-pages` client plugin; all session state lives in its [`PlayerPagesHandle`].
pub struct PlayerPagesPlugin {
    handle: PlayerPagesHandle,
}

impl PlayerPagesPlugin {
    pub fn with_handle(handle: PlayerPagesHandle) -> Self {
        Self { handle }
    }

    pub fn handle(&self) -> PlayerPagesHandle {
        self.handle.clone()
    }
}

impl Default for PlayerPagesPlugin {
    fn default() -> Self {
        Self::with_handle(PlayerPagesHandle::global())
    }
}

impl PlayerPagesPlugin {
    fn adopt_sender(&self, ctx: &ModContext) {
        if let Some(sender) = ctx.net_sender() {
            let package = self.handle.state().package.clone();
            self.handle.set_net_sender(package.sender(MOD_ID, sender));
        }
    }
}

impl ModPlugin for PlayerPagesPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new(MOD_ID, "Player Pages", env!("CARGO_PKG_VERSION"))
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        self.handle.state().package.bind(ctx);
        self.adopt_sender(ctx);
        let handle = self.handle.clone();
        ctx.register_hook::<LifecycleWorldEnter, _>(Phase::After, 0, move |_| {
            handle.state().enter_world();
            HookFlow::Continue
        });
        let handle = self.handle.clone();
        ctx.register_hook::<LifecycleWorldLeave, _>(Phase::After, 0, move |_| {
            handle.state().clear_session();
            HookFlow::Continue
        });
        let handle = self.handle.clone();
        ctx.register_hook::<LifecycleFrameTick, _>(Phase::After, 0, move |_| {
            handle.state().poll();
            HookFlow::Continue
        });
        let handle = self.handle.clone();
        ctx.register_hook::<InputAction, _>(Phase::Before, 0, move |payload| {
            if payload.pressed && payload.action == OPEN_CHARM_TAB_ACTION {
                let mut state = handle.state();
                if state.package.matches(MOD_ID, payload.mod_id.as_deref()) && state.is_accepted() && !state.pages.is_empty() {
                    state.toggle_requested = true;
                }
            }
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        let mut state = self.handle.state();
        state.clear_session();
        state.package.unbind();
        Ok(())
    }

    fn on_net_message(
        &mut self,
        ctx: &mut ModContext,
        _sender_id: u32,
        _channel_id: u16,
        payload: &[u8],
    ) -> ModResult<()> {
        self.adopt_sender(ctx);
        let mut state = self.handle.state();
        state.sync_channel();
        state.on_frame(payload).map_err(|why| ModError::Plugin(format!("{MOD_ID}: {why}")))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use d2_mod::plugin::StderrLogger;
    use d2_mod::{
        HookRegistry, LifecycleFrameTickPayload, LifecycleWorldEnterPayload, LifecycleWorldLeavePayload, PluginId,
    };

    use super::*;

    const CHANNEL: u16 = 7;

    struct Recorder {
        channel: Mutex<Option<u16>>,
        sent: Mutex<Vec<(ModNetTarget, u16, Vec<u8>)>>,
        fail: AtomicBool,
    }

    impl Recorder {
        fn new(channel: Option<u16>) -> Arc<Self> {
            Arc::new(Self { channel: Mutex::new(channel), sent: Mutex::default(), fail: AtomicBool::new(false) })
        }

        fn set_channel(&self, channel: Option<u16>) {
            *self.channel.lock().unwrap() = channel;
        }

        fn sent(&self) -> Vec<(ModNetTarget, u16, Vec<u8>)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl ModNetSender for Recorder {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            if self.fail.load(Ordering::SeqCst) {
                return Err("link down".to_owned());
            }
            self.sent.lock().unwrap().push((target, channel_id, payload.to_vec()));
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            (mod_id == MOD_ID).then(|| *self.channel.lock().unwrap()).flatten()
        }
    }

    struct Rig {
        sender: Arc<Recorder>,
        hooks: Arc<HookRegistry>,
        plugin: PlayerPagesPlugin,
        ctx: ModContext,
        handle: PlayerPagesHandle,
    }

    impl Rig {
        fn new(channel: Option<u16>) -> Self {
            let sender = Recorder::new(channel);
            let hooks = Arc::new(HookRegistry::new());
            let handle = PlayerPagesHandle::new();
            let mut plugin = PlayerPagesPlugin::with_handle(handle.clone());
            let mut ctx = ModContext::new(PluginId::from(MOD_ID), Arc::clone(&hooks), None, Arc::new(StderrLogger), None)
                .with_net_sender(Some(Arc::clone(&sender) as Arc<dyn ModNetSender>));
            plugin.on_enable(&mut ctx).unwrap();
            Self { sender, hooks, plugin, ctx, handle }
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

        fn recv(&mut self, frame: &[u8]) -> ModResult<()> {
            self.plugin.on_net_message(&mut self.ctx, 0, CHANNEL, frame)
        }

        fn accept(&mut self, frames: &[Vec<u8>]) {
            self.recv(&pages::encode_welcome(Verdict::Accepted, frames.len() as u8, "1.0.0")).unwrap();
            for frame in frames {
                self.recv(frame).unwrap();
            }
        }
    }

    fn entry(id: u8, name: &str, rect_count: u8) -> PageEntry {
        let rects = (0..rect_count).map(|i| [i, 0, 1, 2]).collect();
        PageEntry { id, cols: 10, rows: 4, name: name.to_owned(), rects }
    }

    fn layout(entries: &[PageEntry]) -> Vec<Vec<u8>> {
        pages::layout_frames(&entries.iter().map(pages::encode_page).collect::<Vec<_>>())
    }

    fn move_done(seq: u32, result: MoveResult, page: u8, x: u8, y: u8) -> Vec<u8> {
        pages::encode_move_done(&MoveMsg { seq, guid: 9, slot: page, x, y }, result)
    }

    fn hello_frame() -> Vec<u8> {
        pages::encode_hello(pages::PROTOCOL, env!("CARGO_PKG_VERSION"))
    }

    #[test]
    fn hello_is_sent_once_on_world_enter() {
        let rig = Rig::new(Some(CHANNEL));
        assert!(rig.sender.sent().is_empty());
        rig.enter();
        assert_eq!(rig.sender.sent(), vec![(ModNetTarget::Server, CHANNEL, hello_frame())]);
        rig.tick();
        rig.tick();
        assert_eq!(rig.sender.sent().len(), 1);
        let frame = &rig.sender.sent()[0].2;
        assert_eq!(&frame[..4], &[1, 0, 1, 0]);
    }

    #[test]
    fn hello_waits_for_a_channel_that_attaches_after_world_enter() {
        let rig = Rig::new(None);
        rig.enter();
        rig.tick();
        assert!(rig.sender.sent().is_empty());
        rig.sender.set_channel(Some(CHANNEL));
        rig.tick();
        rig.tick();
        assert_eq!(rig.sender.sent(), vec![(ModNetTarget::Server, CHANNEL, hello_frame())]);
    }

    #[test]
    fn hello_failure_is_reported_once_and_retried() {
        let rig = Rig::new(Some(CHANNEL));
        rig.sender.fail.store(true, Ordering::SeqCst);
        rig.enter();
        rig.tick();
        let messages = rig.handle.take_messages();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("link down"), "{messages:?}");
        rig.sender.fail.store(false, Ordering::SeqCst);
        rig.tick();
        assert_eq!(rig.sender.sent().len(), 1);
        assert!(rig.handle.take_messages().is_empty());
    }

    #[test]
    fn welcome_accepted_marks_the_session_accepted() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        assert!(!rig.handle.is_accepted());
        rig.recv(&pages::encode_welcome(Verdict::Accepted, 1, "1.0.0")).unwrap();
        assert!(rig.handle.is_accepted());
        assert_eq!(rig.handle.verdict(), Some(Verdict::Accepted));
        assert!(rig.handle.take_messages().is_empty());
    }

    #[test]
    fn welcome_refusals_queue_a_message_and_stay_unaccepted() {
        for (verdict, needle) in [(Verdict::ProtocolMismatch, "protocol"), (Verdict::NoStash, "stash")] {
            let mut rig = Rig::new(Some(CHANNEL));
            rig.enter();
            rig.recv(&pages::encode_welcome(verdict, 0, "9.9.9")).unwrap();
            assert!(!rig.handle.is_accepted());
            assert_eq!(rig.handle.verdict(), Some(verdict));
            let messages = rig.handle.take_messages();
            assert_eq!(messages.len(), 1);
            assert!(messages[0].contains(needle), "{messages:?}");
            assert!(rig.handle.take_messages().is_empty());
            assert!(rig.recv(&layout(&[entry(5, "A", 0)])[0]).is_err());
            assert!(rig.handle.pages().is_empty());
            assert_eq!(rig.handle.request_move(1, 5, 0, 0), Err(MoveError::NotAccepted));
        }
    }

    #[test]
    fn an_accepted_welcome_for_another_protocol_is_a_mismatch() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        let mut frame = pages::encode_welcome(Verdict::Accepted, 1, "1.0.0");
        frame[2..4].copy_from_slice(&(pages::PROTOCOL + 1).to_le_bytes());
        rig.recv(&frame).unwrap();
        assert_eq!(rig.handle.verdict(), Some(Verdict::ProtocolMismatch));
        assert!(!rig.handle.is_accepted());
        assert_eq!(rig.handle.take_messages().len(), 1);
    }

    #[test]
    fn a_welcome_without_a_hello_is_rejected() {
        let mut rig = Rig::new(Some(CHANNEL));
        assert!(rig.recv(&pages::encode_welcome(Verdict::Accepted, 1, "1.0.0")).is_err());
        assert!(!rig.handle.is_accepted());
    }

    #[test]
    fn single_chunk_layout_becomes_extra_page_layouts() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        let frames = layout(&[entry(5, "Page 5", 1), entry(6, "Tools", 0)]);
        assert_eq!(frames.len(), 1);
        rig.accept(&frames);
        let expected = vec![
            ExtraPageLayout { page: 5, cols: 10, rows: 4, name: "Page 5".into(), charm_rects: vec![CellRect::new(0, 0, 1, 2)] },
            ExtraPageLayout { page: 6, cols: 10, rows: 4, name: "Tools".into(), charm_rects: vec![] },
        ];
        assert_eq!(rig.handle.pages(), expected);
        assert!(rig.handle.pages()[0].is_charm_cell(0, 1));
    }

    #[test]
    fn multi_chunk_layout_assembles_in_order() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        let entries: Vec<PageEntry> = (0..9).map(|i| entry(10 + i, &format!("Page {i}"), 20)).collect();
        let frames = layout(&entries);
        assert!(frames.len() > 2, "{} frames", frames.len());
        rig.recv(&pages::encode_welcome(Verdict::Accepted, frames.len() as u8, "1.0.0")).unwrap();
        for frame in &frames[..frames.len() - 1] {
            rig.recv(frame).unwrap();
            assert!(rig.handle.pages().is_empty(), "pages appear only once complete");
        }
        rig.recv(frames.last().unwrap()).unwrap();
        let assembled = rig.handle.pages();
        assert_eq!(assembled.len(), 9);
        for (page, source) in assembled.iter().zip(&entries) {
            assert_eq!((page.page, page.cols, page.rows, &page.name), (source.id, source.cols, source.rows, &source.name));
            assert_eq!(page.charm_rects.len(), 20);
            assert_eq!(page.charm_rects[3], CellRect::new(3, 0, 1, 2));
        }
    }

    #[test]
    fn out_of_order_and_duplicate_chunks_reset_cleanly() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        let entries: Vec<PageEntry> = (0..9).map(|i| entry(10 + i, &format!("P{i}"), 20)).collect();
        let frames = layout(&entries);
        rig.recv(&pages::encode_welcome(Verdict::Accepted, frames.len() as u8, "1.0.0")).unwrap();
        assert!(rig.recv(&frames[1]).is_err(), "chunk 1 without chunk 0");
        rig.recv(&frames[0]).unwrap();
        assert!(rig.recv(&frames[2]).is_err(), "skipped chunk 1");
        assert!(rig.recv(&frames[1]).is_err(), "sequence was dropped");
        rig.recv(&frames[0]).unwrap();
        rig.recv(&frames[1]).unwrap();
        assert!(rig.recv(&frames[1]).is_err(), "duplicate chunk 1");
        assert!(rig.handle.pages().is_empty());
        for frame in &frames {
            rig.recv(frame).unwrap();
        }
        assert_eq!(rig.handle.pages().len(), 9);
    }

    #[test]
    fn a_new_layout_sequence_replaces_the_pages_only_when_complete() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[entry(5, "Old", 0)]));
        assert_eq!(rig.handle.pages()[0].name, "Old");
        let fresh = layout(&[entry(6, "New", 0)]);
        rig.recv(&fresh[0]).unwrap();
        assert_eq!(rig.handle.pages().len(), 1);
        assert_eq!(rig.handle.pages()[0].name, "New");
    }

    #[test]
    fn invalid_layouts_are_rejected() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.recv(&pages::encode_welcome(Verdict::Accepted, 1, "1.0.0")).unwrap();
        let duplicate = layout(&[entry(5, "A", 0), entry(5, "B", 0)]);
        assert!(rig.recv(&duplicate[0]).is_err());
        let two_chunks: Vec<PageEntry> = (0..9).map(|i| entry(i, "x", 20)).collect();
        assert!(rig.recv(&layout(&two_chunks)[0]).is_err(), "total differs from Welcome");
        assert!(rig.recv(&[103, 0, 3, 2, 0]).is_err(), "index beyond total");
        assert!(rig.recv(&[103, 0, 0, 0, 0]).is_err(), "zero total");
        assert!(rig.handle.pages().is_empty());
    }

    #[test]
    fn malformed_and_unknown_frames_are_errors() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        assert!(rig.recv(&[]).is_err());
        assert!(rig.recv(&[101, 0, 1]).is_err());
        assert!(rig.recv(&[0xFF, 0x7F]).is_err());
        assert!(rig.recv(&[0; pages::MAX_PAYLOAD + 1]).is_err());
        assert!(rig.recv(&[1, 0, 1, 0]).is_err(), "Hello is client to server only");
    }

    #[test]
    fn every_move_result_is_a_message_log_line() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[entry(5, "Tools", 0)]));
        let cases = [
            (MoveResult::Moved, "Moved the item to \"Tools\" (2, 3)."),
            (MoveResult::Swapped, "Swapped the item with the one at \"Tools\" (2, 3)."),
            (MoveResult::NotWelcome, "Extra inventory pages are not active in this game."),
            (MoveResult::UnknownSlot, "There is no such inventory page: \"Tools\"."),
            (MoveResult::NotFound, "That item can no longer be found."),
            (MoveResult::OutOfBounds, "(2, 3) is outside \"Tools\"."),
            (MoveResult::Denied, "The server refused to move the item to \"Tools\" (2, 3)."),
            (MoveResult::RateLimited, "Moving items too quickly; try again in a moment."),
            (MoveResult::Unsupported, "This server cannot move items between inventory pages."),
        ];
        for (result, line) in cases {
            let seq = rig.handle.request_move(9, 5, 2, 3).unwrap();
            rig.recv(&move_done(seq, result, 5, 2, 3)).unwrap();
            assert_eq!(rig.handle.take_messages(), vec![line.to_owned()], "{result:?}");
        }
    }

    #[test]
    fn move_results_name_unknown_pages_by_number() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[]));
        let seq = rig.handle.request_move(9, 12, 0, 0).unwrap();
        rig.recv(&move_done(seq, MoveResult::Moved, 12, 0, 0)).unwrap();
        assert_eq!(rig.handle.take_messages(), vec!["Moved the item to page 12 (0, 0).".to_owned()]);
    }

    #[test]
    fn request_move_numbers_requests_and_encodes_the_frame() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        assert_eq!(rig.handle.request_move(1, 5, 0, 0), Err(MoveError::NotAccepted));
        rig.accept(&layout(&[entry(5, "A", 0)]));
        let before = rig.sender.sent().len();
        assert_eq!(rig.handle.request_move(0xABCD_EF01, 5, 2, 3), Ok(1));
        assert_eq!(rig.handle.request_move(0xABCD_EF01, 5, 4, 1), Ok(2));
        let sent = rig.sender.sent();
        assert_eq!(sent.len(), before + 2);
        assert_eq!(sent[before], (ModNetTarget::Server, CHANNEL, vec![2, 0, 1, 0, 0, 0, 0x01, 0xEF, 0xCD, 0xAB, 5, 2, 3]));
        assert_eq!(sent[before + 1].2, vec![2, 0, 2, 0, 0, 0, 0x01, 0xEF, 0xCD, 0xAB, 5, 4, 1]);
    }

    #[test]
    fn request_move_keeps_counting_across_world_sessions() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[]));
        assert_eq!(rig.handle.request_move(1, 5, 0, 0), Ok(1));
        rig.leave();
        rig.enter();
        rig.accept(&layout(&[]));
        assert_eq!(rig.handle.request_move(1, 5, 0, 0), Ok(2));
    }

    #[test]
    fn request_move_reports_detached_channel_and_send_failures() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[]));
        rig.sender.fail.store(true, Ordering::SeqCst);
        assert_eq!(rig.handle.request_move(1, 5, 0, 0), Err(MoveError::SendFailed("link down".to_owned())));
        rig.sender.fail.store(false, Ordering::SeqCst);
        assert_eq!(rig.handle.request_move(1, 5, 0, 0), Ok(1), "a failed send does not use up a seq");
        rig.sender.set_channel(None);
        assert_eq!(rig.handle.request_move(1, 5, 0, 0), Err(MoveError::NotAttached));
    }

    #[test]
    fn unanswered_moves_are_capped_and_unknown_replies_are_ignored() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[]));
        for _ in 0..MAX_PENDING_MOVES {
            rig.handle.request_move(1, 5, 0, 0).unwrap();
        }
        assert_eq!(rig.handle.request_move(1, 5, 0, 0), Err(MoveError::TooManyPending));
        rig.recv(&move_done(1, MoveResult::Moved, 5, 0, 0)).unwrap();
        assert_eq!(rig.handle.take_messages().len(), 1);
        rig.recv(&move_done(1, MoveResult::Moved, 5, 0, 0)).unwrap();
        rig.recv(&move_done(9999, MoveResult::Moved, 5, 0, 0)).unwrap();
        assert!(rig.handle.take_messages().is_empty(), "answered or unknown seqs log nothing");
        assert!(rig.handle.request_move(1, 5, 0, 0).is_ok());
    }

    #[test]
    fn world_leave_clears_the_whole_session() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[entry(5, "A", 0)]));
        let seq = rig.handle.request_move(1, 5, 0, 0).unwrap();
        rig.leave();
        assert!(!rig.handle.is_accepted());
        assert_eq!(rig.handle.verdict(), None);
        assert!(rig.handle.pages().is_empty());
        assert_eq!(rig.handle.request_move(1, 5, 0, 0), Err(MoveError::NotAccepted));
        rig.recv(&pages::encode_welcome(Verdict::Accepted, 1, "1.0.0")).unwrap_err();
        let sent = rig.sender.sent().len();
        rig.tick();
        assert_eq!(rig.sender.sent().len(), sent, "no Hello outside a world");
        rig.enter();
        assert_eq!(rig.sender.sent().len(), sent + 1, "a new world session says Hello again");
        rig.accept(&layout(&[]));
        rig.recv(&move_done(seq, MoveResult::Moved, 5, 0, 0)).unwrap();
        assert!(rig.handle.take_messages().is_empty(), "pending moves of the old session are gone");
    }

    #[test]
    fn a_partial_layout_does_not_survive_world_leave() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        let entries: Vec<PageEntry> = (0..9).map(|i| entry(i, "x", 20)).collect();
        let frames = layout(&entries);
        rig.recv(&pages::encode_welcome(Verdict::Accepted, frames.len() as u8, "1.0.0")).unwrap();
        rig.recv(&frames[0]).unwrap();
        rig.leave();
        rig.enter();
        rig.recv(&pages::encode_welcome(Verdict::Accepted, frames.len() as u8, "1.0.0")).unwrap();
        assert!(rig.recv(&frames[1]).is_err(), "the old half-sequence is gone");
    }

    #[test]
    fn channel_detach_clears_the_session_and_reattach_waits_for_a_new_world() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[entry(5, "A", 0)]));
        assert!(rig.handle.is_accepted());
        rig.sender.set_channel(None);
        assert!(!rig.handle.is_accepted());
        assert!(rig.handle.pages().is_empty());
        rig.sender.set_channel(Some(CHANNEL));
        rig.tick();
        assert_eq!(rig.sender.sent().len(), 1, "no Hello until the next world_enter");
        rig.enter();
        assert_eq!(rig.sender.sent().len(), 2);
    }

    #[test]
    fn disabling_the_plugin_clears_the_session() {
        let mut rig = Rig::new(Some(CHANNEL));
        rig.enter();
        rig.accept(&layout(&[entry(5, "A", 0)]));
        rig.plugin.on_disable(&mut rig.ctx).unwrap();
        assert!(!rig.handle.is_accepted());
        assert!(rig.handle.pages().is_empty());
    }

    #[test]
    fn plugin_metadata_uses_the_package_id() {
        let plugin = PlayerPagesPlugin::with_handle(PlayerPagesHandle::new());
        assert_eq!(plugin.metadata().id.as_str(), MOD_ID);
        assert_eq!(MOD_ID, "player-pages");
    }

    #[test]
    fn the_global_handle_is_shared_with_the_default_plugin() {
        let plugin = PlayerPagesPlugin::default();
        plugin.handle().state().next_seq = 41;
        assert_eq!(PlayerPagesHandle::global().state().next_seq, 41);
        plugin.handle().state().next_seq = 0;
    }

    #[test]
    fn open_charm_tab_input_action_requests_toggle_when_accepted() {
        let mut rig = Rig::new(Some(CHANNEL));
        let mut payload = d2_mod::hooks::InputActionPayload {
            action: OPEN_CHARM_TAB_ACTION.to_owned(),
            pressed: true,
            mod_id: Some(MOD_ID.to_owned()),
            consumed: false,
        };
        rig.hooks.dispatch::<InputAction>(&mut payload);
        assert!(!rig.handle.take_toggle_request(), "ignored before session acceptance");
        rig.enter();
        rig.accept(&layout(&[entry(5, "Charms", 0)]));
        rig.hooks.dispatch::<InputAction>(&mut payload);
        assert!(rig.handle.take_toggle_request(), "toggle queued once accepted with pages");
        assert!(!rig.handle.take_toggle_request(), "toggle request drains on read");
    }
}
