//! Client side of the `stash-send` feature package: rate-limited send requests over the mod channel and decoded replies for the message log.

use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use d2_mod::net::builtin_wire::stash_send::{encode_request, parse_reply, Reply, Request};
use d2_mod::{
    HookFlow, LifecycleWorldEnter, LifecycleWorldLeave, ModContext, ModError, ModNetSender, ModNetTarget, ModPlugin, ModResult, Phase,
    PluginMetadata,
};

use super::package::PackageId;

/// Built-in plugin name shared with the server side of the same package.
pub const MOD_ID: &str = "stash-send";
/// Sentinel tab id routing a backpack item into the stackable materials pool.
pub const TAB_MATERIALS: u8 = u8::MAX;

/// Requests that may be sent back to back; mirrors the server burst.
pub const BURST: u32 = 40;
/// Time to earn back one request; mirrors the server refill.
pub const REFILL: Duration = Duration::from_millis(100);
/// Oldest queued message dropped once this many wait for the UI.
const MAX_PENDING_MESSAGES: usize = 64;

/// Why a send request did not leave the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    /// The package is inactive or the mod channel is not attached.
    Unavailable,
    /// The local rate limit is empty; the request was not sent.
    RateLimited,
    /// The host refused the frame.
    Transport(String),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("Send to stash is not available right now."),
            Self::RateLimited => f.write_str("Too many send requests, wait a moment."),
            Self::Transport(why) => write!(f, "Could not send to stash: {why}"),
        }
    }
}

impl std::error::Error for SendError {}

/// Message-log text for a decoded reply.
pub fn format_reply(reply: &Reply) -> String {
    reply.status.message().to_owned()
}

struct TokenBucket {
    tokens: u32,
    last_refill: Option<Instant>,
}

impl TokenBucket {
    const fn full() -> Self {
        Self { tokens: BURST, last_refill: None }
    }

    fn refill(&mut self, now: Instant) {
        let last = match self.last_refill {
            Some(last) if self.tokens < BURST => last,
            _ => {
                self.last_refill = Some(now);
                return;
            }
        };
        let earned = now.saturating_duration_since(last).as_millis() / REFILL.as_millis();
        let earned = u32::try_from(earned).unwrap_or(u32::MAX).min(BURST);
        if earned == 0 {
            return;
        }
        self.tokens = (self.tokens + earned).min(BURST);
        self.last_refill = Some(if self.tokens == BURST { now } else { last + REFILL * earned });
    }

    fn try_take(&mut self, now: Instant) -> bool {
        self.refill(now);
        match self.tokens.checked_sub(1) {
            Some(left) => {
                self.tokens = left;
                true
            }
            None => false,
        }
    }

    fn give_back(&mut self) {
        self.tokens = (self.tokens + 1).min(BURST);
    }
}

#[derive(Default)]
struct State {
    package: PackageId,
    enabled: bool,
    /// Sender the host handed the plugin; re-attached on every world enter.
    host_sender: Option<Arc<dyn ModNetSender>>,
    attached: Option<Arc<dyn ModNetSender>>,
    bucket: Option<TokenBucket>,
    messages: VecDeque<String>,
    stackable_pages: BTreeSet<u8>,
    stackable_codes: BTreeSet<String>,
}

impl State {
    fn bucket(&mut self) -> &mut TokenBucket {
        self.bucket.get_or_insert_with(TokenBucket::full)
    }

    fn clear_session(&mut self) {
        self.attached = None;
        self.bucket = None;
        self.messages.clear();
    }

    fn channel(&self) -> Option<(&Arc<dyn ModNetSender>, u16)> {
        let sender = self.attached.as_ref()?;
        Some((sender, sender.channel_for_mod(MOD_ID)?))
    }

    fn push_message(&mut self, text: String) {
        if self.messages.len() >= MAX_PENDING_MESSAGES {
            self.messages.pop_front();
        }
        self.messages.push_back(text);
    }
}

/// Shared handle of the package: the UI calls it while the mod manager owns the [`ModPlugin`] made by [`StashSend::plugin`].
#[derive(Clone, Default)]
pub struct StashSend {
    state: Arc<Mutex<State>>,
}

impl StashSend {
    pub fn new() -> Self {
        Self::default()
    }

    /// The plugin half that drives this handle; hand it to the mod manager.
    pub fn plugin(&self) -> Box<dyn ModPlugin> {
        Box::new(StashSendPlugin { handle: self.clone() })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Attaches the mod channel sender for this world session.
    pub fn attach(&self, sender: Arc<dyn ModNetSender>) {
        self.lock().attached = Some(sender);
    }

    /// Detaches the sender and drops the transient session state.
    pub fn detach(&self) {
        self.lock().clear_session();
    }

    /// Clears the transient session state when the player leaves the world.
    pub fn world_leave(&self) {
        self.lock().clear_session();
    }

    fn world_enter(&self) {
        let mut state = self.lock();
        if state.enabled {
            state.attached = state.host_sender.clone();
        }
    }

    /// Sets the configured stackable target pages and eligible item base codes from `[config.stash-send]`.
    pub fn set_rules(&self, pages: BTreeSet<u8>, codes: BTreeSet<String>) {
        let mut state = self.lock();
        state.stackable_pages = pages;
        state.stackable_codes = codes.into_iter().map(|c| c.trim().to_ascii_lowercase()).filter(|c| !c.is_empty()).collect();
    }

    pub fn stackable_pages(&self) -> Vec<u8> {
        self.lock().stackable_pages.iter().copied().collect()
    }

    pub fn has_code_rules(&self) -> bool {
        !self.lock().stackable_codes.is_empty()
    }

    pub fn is_stackable_code(&self, code: &str) -> bool {
        let key = code.trim().to_ascii_lowercase();
        !key.is_empty() && self.lock().stackable_codes.contains(&key)
    }

    /// Whether a send request can go out: the package is active and its channel is attached and assigned.
    pub fn available(&self) -> bool {
        let state = self.lock();
        state.enabled && state.channel().is_some()
    }

    /// Sends item `guid` to shared stash tab `tab`.
    pub fn send(&self, guid: u32, tab: u8) -> Result<(), SendError> {
        self.send_at(guid, tab, Instant::now())
    }

    /// [`Self::send`] with an explicit clock for the local rate limit.
    pub fn send_at(&self, guid: u32, tab: u8, now: Instant) -> Result<(), SendError> {
        let mut state = self.lock();
        if !state.enabled {
            return Err(SendError::Unavailable);
        }
        let (sender, channel) = match state.channel() {
            Some((sender, channel)) => (Arc::clone(sender), channel),
            None => return Err(SendError::Unavailable),
        };
        if !state.bucket().try_take(now) {
            return Err(SendError::RateLimited);
        }
        let frame = encode_request(Request { guid, tab });
        sender.send_mod_message(ModNetTarget::Server, channel, &frame).map_err(|why| {
            state.bucket().give_back();
            SendError::Transport(why)
        })
    }

    /// Message-log lines of the replies received since the last call.
    pub fn take_messages(&self) -> Vec<String> {
        self.lock().messages.drain(..).collect()
    }

    fn on_reply_frame(&self, payload: &[u8]) -> ModResult<()> {
        let reply = parse_reply(payload).ok_or_else(|| ModError::Plugin(format!("{MOD_ID}: malformed reply frame ({} bytes)", payload.len())))?;
        let mut state = self.lock();
        if state.attached.is_some() {
            state.push_message(format_reply(&reply));
        }
        Ok(())
    }
}

/// The [`ModPlugin`] half of [`StashSend`].
struct StashSendPlugin {
    handle: StashSend,
}

impl ModPlugin for StashSendPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new(MOD_ID, MOD_ID, "0.1.0")
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        let leave = self.handle.clone();
        ctx.register_hook::<LifecycleWorldLeave, _>(Phase::After, 0, move |_| {
            leave.world_leave();
            HookFlow::Continue
        });
        let enter = self.handle.clone();
        ctx.register_hook::<LifecycleWorldEnter, _>(Phase::After, 0, move |_| {
            enter.world_enter();
            HookFlow::Continue
        });
        let mut state = self.handle.lock();
        state.enabled = true;
        state.package.bind(ctx);
        let sender = ctx.net_sender().map(|sender| state.package.sender(MOD_ID, sender));
        state.host_sender = sender;
        state.attached = state.host_sender.clone();
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        let mut state = self.handle.lock();
        state.enabled = false;
        state.package.unbind();
        state.host_sender = None;
        state.stackable_pages.clear();
        state.stackable_codes.clear();
        state.clear_session();
        Ok(())
    }

    fn on_net_message(&mut self, _ctx: &mut ModContext, _sender_id: u32, _channel_id: u16, payload: &[u8]) -> ModResult<()> {
        self.handle.on_reply_frame(payload)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU16, Ordering};

    use d2_mod::net::builtin_wire::stash_send::{encode_reply, SendStatus};
    use d2_mod::plugin::StderrLogger;
    use d2_mod::{HookRegistry, LifecycleWorldEnterPayload, LifecycleWorldLeavePayload};

    use super::*;

    const CHANNEL: u16 = 7;

    struct Recorder {
        channel: AtomicU16,
        frames: Mutex<Vec<(ModNetTarget, u16, Vec<u8>)>>,
        refuse: Mutex<Option<String>>,
    }

    impl Recorder {
        fn new(channel: u16) -> Arc<Self> {
            Arc::new(Self { channel: AtomicU16::new(channel), frames: Mutex::default(), refuse: Mutex::default() })
        }

        fn frames(&self) -> Vec<(ModNetTarget, u16, Vec<u8>)> {
            self.frames.lock().unwrap().clone()
        }
    }

    impl ModNetSender for Recorder {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            if let Some(why) = self.refuse.lock().unwrap().clone() {
                return Err(why);
            }
            self.frames.lock().unwrap().push((target, channel_id, payload.to_vec()));
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            let channel = self.channel.load(Ordering::Relaxed);
            (mod_id == MOD_ID && channel != 0).then_some(channel)
        }
    }

    struct Rig {
        handle: StashSend,
        plugin: Box<dyn ModPlugin>,
        hooks: Arc<HookRegistry>,
        ctx: ModContext,
    }

    fn rig(sender: Option<Arc<Recorder>>) -> Rig {
        let hooks = Arc::new(HookRegistry::new());
        let ctx = ModContext::new(MOD_ID.into(), Arc::clone(&hooks), None, Arc::new(StderrLogger), None)
            .with_net_sender(sender.map(|s| s as Arc<dyn ModNetSender>));
        let handle = StashSend::new();
        let plugin = handle.plugin();
        Rig { handle, plugin, hooks, ctx }
    }

    impl Rig {
        fn enable(&mut self) {
            self.plugin.on_enable(&mut self.ctx).unwrap();
        }

        fn leave_world(&self) {
            self.hooks.dispatch::<LifecycleWorldLeave>(&mut LifecycleWorldLeavePayload { area_id: 1 });
        }

        fn enter_world(&self) {
            self.hooks.dispatch::<LifecycleWorldEnter>(&mut LifecycleWorldEnterPayload { area_id: 1, act: 0, difficulty: 0 });
        }

        fn reply(&mut self, status: SendStatus, guid: u32, tab: u8) -> ModResult<()> {
            let frame = encode_reply(status, Request { guid, tab });
            self.plugin.on_net_message(&mut self.ctx, 0, CHANNEL, &frame)
        }
    }

    #[test]
    fn available_follows_enable_attach_detach_and_world_leave() {
        let sender = Recorder::new(CHANNEL);
        let mut rig = rig(Some(Arc::clone(&sender)));
        assert!(!rig.handle.available(), "before the plugin is enabled");

        rig.enable();
        assert!(rig.handle.available(), "enabled with the channel attached");

        rig.leave_world();
        assert!(!rig.handle.available(), "after world leave");
        assert_eq!(rig.handle.send(1, 0), Err(SendError::Unavailable));
        rig.enter_world();
        assert!(rig.handle.available(), "re-attached on world enter");

        rig.handle.detach();
        assert!(!rig.handle.available(), "after detach");
        rig.handle.attach(sender.clone());
        assert!(rig.handle.available(), "attached again");

        rig.plugin.on_disable(&mut rig.ctx).unwrap();
        assert!(!rig.handle.available(), "after shutdown");
        rig.enter_world();
        assert!(!rig.handle.available(), "world enter after shutdown stays detached");
    }

    #[test]
    fn unavailable_without_a_sender_or_an_assigned_channel() {
        let mut no_sender = rig(None);
        no_sender.enable();
        assert!(!no_sender.handle.available());
        assert_eq!(no_sender.handle.send(1, 0), Err(SendError::Unavailable));

        let sender = Recorder::new(0);
        let mut unassigned = rig(Some(Arc::clone(&sender)));
        unassigned.enable();
        assert!(!unassigned.handle.available(), "channel not assigned yet");
        sender.channel.store(CHANNEL, Ordering::Relaxed);
        assert!(unassigned.handle.available(), "channel assigned by the manifest");
    }

    #[test]
    fn send_encodes_the_golden_request_frame_on_the_server_channel() {
        let sender = Recorder::new(CHANNEL);
        let mut rig = rig(Some(Arc::clone(&sender)));
        rig.enable();
        let now = Instant::now();
        rig.handle.send_at(0x0403_0201, 5, now).unwrap();
        assert_eq!(sender.frames(), vec![(ModNetTarget::Server, CHANNEL, vec![1, 1, 2, 3, 4, 5])]);
    }

    #[test]
    fn transport_failure_is_reported_and_keeps_the_token() {
        let sender = Recorder::new(CHANNEL);
        let mut rig = rig(Some(Arc::clone(&sender)));
        rig.enable();
        let now = Instant::now();
        *sender.refuse.lock().unwrap() = Some("queue full".to_owned());
        for _ in 0..BURST * 2 {
            assert_eq!(rig.handle.send_at(1, 0, now), Err(SendError::Transport("queue full".to_owned())));
        }
        *sender.refuse.lock().unwrap() = None;
        for _ in 0..BURST {
            rig.handle.send_at(1, 0, now).unwrap();
        }
        assert_eq!(sender.frames().len(), BURST as usize);
    }

    #[test]
    fn rate_limit_allows_a_burst_then_one_per_hundred_ms() {
        let sender = Recorder::new(CHANNEL);
        let mut rig = rig(Some(Arc::clone(&sender)));
        rig.enable();
        let t0 = Instant::now();
        for guid in 0..BURST {
            rig.handle.send_at(guid, 0, t0).unwrap();
        }
        assert_eq!(rig.handle.send_at(BURST, 0, t0), Err(SendError::RateLimited));
        assert_eq!(sender.frames().len(), BURST as usize, "a limited request never reaches the wire");

        assert_eq!(rig.handle.send_at(BURST, 0, t0 + Duration::from_millis(99)), Err(SendError::RateLimited));
        rig.handle.send_at(BURST, 0, t0 + Duration::from_millis(100)).unwrap();
        assert_eq!(sender.frames().len(), BURST as usize + 1);
        assert_eq!(rig.handle.send_at(BURST + 1, 0, t0 + Duration::from_millis(100)), Err(SendError::RateLimited));
        assert_eq!(rig.handle.send_at(BURST + 1, 0, t0 + Duration::from_millis(199)), Err(SendError::RateLimited));
        rig.handle.send_at(BURST + 1, 0, t0 + Duration::from_millis(200)).unwrap();
        assert_eq!(sender.frames().len(), BURST as usize + 2);
    }

    #[test]
    fn rate_limit_refill_is_capped_at_the_burst_and_reset_by_world_leave() {
        let sender = Recorder::new(CHANNEL);
        let mut rig = rig(Some(Arc::clone(&sender)));
        rig.enable();
        let t0 = Instant::now();
        for _ in 0..BURST {
            rig.handle.send_at(1, 0, t0).unwrap();
        }
        let later = t0 + Duration::from_secs(60);
        for _ in 0..BURST {
            rig.handle.send_at(1, 0, later).unwrap();
        }
        assert_eq!(rig.handle.send_at(1, 0, later), Err(SendError::RateLimited), "a long pause earns at most the burst");

        rig.leave_world();
        rig.enter_world();
        for _ in 0..BURST {
            rig.handle.send_at(1, 0, later).unwrap();
        }
        assert_eq!(rig.handle.send_at(1, 0, later), Err(SendError::RateLimited));
    }

    #[test]
    fn every_status_decodes_to_its_message_log_line() {
        let expected = [
            (SendStatus::Sent, "Sent."),
            (SendStatus::Unsupported, "Send to stash is not supported here."),
            (SendStatus::StashClosed, "The stash is not open."),
            (SendStatus::BadTab, "That stash tab is not available."),
            (SendStatus::UnknownItem, "No such item."),
            (SendStatus::NotInBackpack, "The item is not in the backpack."),
            (SendStatus::NotEligible, "That item does not go on this tab."),
            (SendStatus::StackFull, "Impossible."),
            (SendStatus::PageFull, "The tab is full."),
            (SendStatus::Denied, "The move was refused."),
        ];
        assert_eq!(expected.len(), SendStatus::ALL.len());
        let mut rig = rig(Some(Recorder::new(CHANNEL)));
        rig.enable();
        for (status, text) in expected {
            let reply = Reply { status, request: Request { guid: 9, tab: 2 } };
            assert_eq!(format_reply(&reply), text);
            rig.reply(status, 9, 2).unwrap();
        }
        assert_eq!(rig.handle.take_messages(), expected.map(|(_, text)| text.to_owned()));
        assert!(rig.handle.take_messages().is_empty(), "taking drains the queue");
    }

    #[test]
    fn malformed_replies_are_rejected_and_stale_replies_are_dropped() {
        let mut rig = rig(Some(Recorder::new(CHANNEL)));
        rig.enable();
        assert!(rig.plugin.on_net_message(&mut rig.ctx, 0, CHANNEL, &[]).is_err());
        assert!(rig.plugin.on_net_message(&mut rig.ctx, 0, CHANNEL, &[1, 1, 0, 0, 0, 0]).is_err());
        let mut bad_status = encode_reply(SendStatus::Sent, Request { guid: 1, tab: 0 });
        bad_status[1] = 200;
        assert!(rig.plugin.on_net_message(&mut rig.ctx, 0, CHANNEL, &bad_status).is_err());
        assert!(rig.handle.take_messages().is_empty());

        rig.reply(SendStatus::Sent, 1, 0).unwrap();
        rig.leave_world();
        assert!(rig.handle.take_messages().is_empty(), "world leave clears pending messages");
        rig.reply(SendStatus::Sent, 1, 0).unwrap();
        assert!(rig.handle.take_messages().is_empty(), "replies after world leave are dropped");
    }

    #[test]
    fn pending_messages_are_bounded() {
        let mut rig = rig(Some(Recorder::new(CHANNEL)));
        rig.enable();
        for _ in 0..MAX_PENDING_MESSAGES + 5 {
            rig.reply(SendStatus::Sent, 1, 0).unwrap();
        }
        assert_eq!(rig.handle.take_messages().len(), MAX_PENDING_MESSAGES);
    }

    #[test]
    fn metadata_names_the_package() {
        let rig = rig(None);
        assert_eq!(rig.plugin.metadata().id.as_str(), MOD_ID);
        assert_eq!(SendError::RateLimited.to_string(), "Too many send requests, wait a moment.");
    }

    #[test]
    fn stackable_rules_match_codes_case_insensitively_and_survive_world_leave() {
        let mut rig = rig(Some(Recorder::new(CHANNEL)));
        rig.enable();
        rig.handle.set_rules([3, 4].into_iter().collect(), ["R01".to_owned(), " &01 ".to_owned()].into_iter().collect());
        assert!(rig.handle.has_code_rules());
        assert_eq!(rig.handle.stackable_pages(), vec![3, 4]);
        assert!(rig.handle.is_stackable_code("r01"));
        assert!(rig.handle.is_stackable_code("&01"));
        assert!(!rig.handle.is_stackable_code("hax"));
        rig.leave_world();
        assert!(rig.handle.is_stackable_code("r01"), "manifest rules persist across world sessions");
    }
}
