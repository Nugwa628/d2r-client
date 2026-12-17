//! Client side of the `vendor-refresh` feature package (vendor stock refresh): pure channel, cooldown and reply state with no presentation code.
//!
//! [`VendorRefreshPlugin::new`] returns the [`ModPlugin`] for the `ModManager` together with a cloneable
//! [`VendorRefreshHandle`] that the UI keeps: it sends `RequestReroll`, gates the button on the local cooldown,
//! reads the latest reply per vendor and drains the message log lines.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use d2_mod::net::builtin_wire::vendor_refresh as wire;
use d2_mod::{
    HookFlow, LifecycleWorldLeave, ModContext, ModNetSender, ModNetTarget, ModPlugin, ModResult, Phase,
    PluginMetadata,
};

use super::package::PackageId;

/// Built-in plugin name shared with the server side of the same package.
pub const MOD_ID: &str = "vendor-refresh";

/// Frames the server enforces between two requests of one player.
pub const COOLDOWN_FRAMES: u32 = 50;
/// Duration of one game frame (25 frames per second).
const FRAME_MILLIS: u64 = 40;
/// Local mirror of the server's request cooldown (`COOLDOWN_FRAMES` frames, 2000 ms).
pub const COOLDOWN: Duration = Duration::from_millis(COOLDOWN_FRAMES as u64 * FRAME_MILLIS);

/// Queued message-log lines kept before the oldest is dropped.
const MAX_QUEUED_MESSAGES: usize = 32;

/// Outcome code of a `RerollReply`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerollStatus {
    Ok,
    Unsupported,
    UnknownUnit,
    InvalidRequest,
    Denied,
    RateLimited,
    /// A status code this client does not know.
    Unknown(u8),
}

impl RerollStatus {
    pub fn from_code(code: u8) -> Self {
        match code {
            wire::STATUS_OK => Self::Ok,
            wire::STATUS_UNSUPPORTED => Self::Unsupported,
            wire::STATUS_UNKNOWN_UNIT => Self::UnknownUnit,
            wire::STATUS_INVALID_REQUEST => Self::InvalidRequest,
            wire::STATUS_DENIED => Self::Denied,
            wire::STATUS_RATE_LIMITED => Self::RateLimited,
            other => Self::Unknown(other),
        }
    }

    pub fn is_ok(self) -> bool {
        self == Self::Ok
    }
}

/// Latest `RerollReply` seen for one vendor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VendorReply {
    pub status: RerollStatus,
    /// Items the vendor offers after a successful reroll (`0` on a refusal).
    pub item_count: u16,
    /// Reroll generation of the vendor (`0` on a refusal).
    pub generation: u32,
    /// Server refusal reason, empty on success.
    pub message: String,
}

/// Why [`VendorRefreshHandle::request_reroll`] did not send a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RerollError {
    /// The plugin has no network sender attached.
    NotConnected,
    /// The mod channel has no session channel id yet.
    NoChannel,
    /// The previous request is still inside the local cooldown.
    Cooldown { remaining: Duration },
    /// The network sender refused the frame.
    Send(String),
}

impl fmt::Display for RerollError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => f.write_str("vendor refresh is not connected to a server"),
            Self::NoChannel => f.write_str("vendor refresh has no mod channel in this session"),
            Self::Cooldown { remaining } => {
                write!(f, "vendor refresh is on cooldown for {} ms", remaining.as_millis())
            }
            Self::Send(reason) => write!(f, "vendor refresh request failed: {reason}"),
        }
    }
}

impl std::error::Error for RerollError {}

#[derive(Default)]
struct Shared {
    sender: Option<Arc<dyn ModNetSender>>,
    last_request: Option<Instant>,
    replies: BTreeMap<u32, VendorReply>,
    messages: VecDeque<String>,
    package: PackageId,
}

impl Shared {
    fn cooldown_remaining(&self, now: Instant) -> Duration {
        self.last_request
            .map_or(Duration::ZERO, |at| COOLDOWN.saturating_sub(now.saturating_duration_since(at)))
    }

    fn request(&mut self, npc_unit_id: u32, now: Instant) -> Result<(), RerollError> {
        let sender = self.sender.clone().ok_or(RerollError::NotConnected)?;
        let remaining = self.cooldown_remaining(now);
        if !remaining.is_zero() {
            return Err(RerollError::Cooldown { remaining });
        }
        let channel = sender.channel_for_mod(MOD_ID).ok_or(RerollError::NoChannel)?;
        sender
            .send_mod_message(ModNetTarget::Server, channel, &wire::encode_request(npc_unit_id))
            .map_err(RerollError::Send)?;
        self.last_request = Some(now);
        Ok(())
    }

    fn receive(&mut self, payload: &[u8], now: Instant) -> bool {
        let Some(reply) = wire::decode_reply(payload) else { return false };
        let reply_state = VendorReply {
            status: RerollStatus::from_code(reply.status),
            item_count: reply.outcome.item_count,
            generation: reply.outcome.generation,
            message: reply.message,
        };
        if reply_state.status == RerollStatus::RateLimited {
            self.last_request = Some(now);
        }
        self.push_message(format_reply(&reply_state));
        self.replies.insert(reply.npc_unit_id, reply_state);
        true
    }

    fn push_message(&mut self, line: String) {
        if self.messages.len() == MAX_QUEUED_MESSAGES {
            self.messages.pop_front();
        }
        self.messages.push_back(line);
    }

    fn reset_session(&mut self) {
        self.last_request = None;
        self.replies.clear();
        self.messages.clear();
    }
}

fn format_reply(reply: &VendorReply) -> String {
    let base = match reply.status {
        RerollStatus::Ok => return format!("Vendor stock refreshed ({} items).", reply.item_count),
        RerollStatus::Unsupported => "Vendor refresh is not supported by this server".to_owned(),
        RerollStatus::UnknownUnit => "Vendor refresh failed: unknown vendor".to_owned(),
        RerollStatus::InvalidRequest => "Vendor refresh failed: invalid request".to_owned(),
        RerollStatus::Denied => "Vendor refresh denied".to_owned(),
        RerollStatus::RateLimited => "Vendor refresh is on cooldown".to_owned(),
        RerollStatus::Unknown(code) => format!("Vendor refresh failed (status {code})"),
    };
    if reply.message.is_empty() {
        format!("{base}.")
    } else {
        format!("{base}: {}", reply.message)
    }
}

/// Cloneable UI-side handle of the vendor refresh state shared with [`VendorRefreshPlugin`].
#[derive(Clone, Default)]
pub struct VendorRefreshHandle {
    shared: Arc<Mutex<Shared>>,
}

impl VendorRefreshHandle {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the package is enabled under its manifest id.
    pub fn is_enabled(&self) -> bool {
        self.lock().package.is_bound()
    }

    /// Attaches the network sender requests go out through.
    pub fn attach_sender(&self, sender: Arc<dyn ModNetSender>) {
        self.lock().sender = Some(sender);
    }

    /// Drops the network sender and all session state.
    pub fn detach(&self) {
        let mut shared = self.lock();
        shared.sender = None;
        shared.reset_session();
    }

    /// Sends a `RequestReroll` for vendor `npc_unit_id` unless the local cooldown is active.
    pub fn request_reroll(&self, npc_unit_id: u32) -> Result<(), RerollError> {
        self.request_reroll_at(npc_unit_id, Instant::now())
    }

    /// [`Self::request_reroll`] with an explicit clock.
    pub fn request_reroll_at(&self, npc_unit_id: u32, now: Instant) -> Result<(), RerollError> {
        self.lock().request(npc_unit_id, now)
    }

    /// Time left until the next request may be sent; zero when allowed.
    pub fn cooldown_remaining(&self) -> Duration {
        self.cooldown_remaining_at(Instant::now())
    }

    /// [`Self::cooldown_remaining`] with an explicit clock.
    pub fn cooldown_remaining_at(&self, now: Instant) -> Duration {
        self.lock().cooldown_remaining(now)
    }

    /// `true` when a request would pass the local cooldown and a sender is attached.
    pub fn can_reroll(&self) -> bool {
        self.can_reroll_at(Instant::now())
    }

    /// [`Self::can_reroll`] with an explicit clock.
    pub fn can_reroll_at(&self, now: Instant) -> bool {
        let shared = self.lock();
        shared.sender.is_some() && shared.cooldown_remaining(now).is_zero()
    }

    /// Latest reply received for vendor `npc_unit_id`.
    pub fn latest_reply(&self, npc_unit_id: u32) -> Option<VendorReply> {
        self.lock().replies.get(&npc_unit_id).cloned()
    }

    /// Drains the queued message-log lines, oldest first.
    pub fn take_messages(&self) -> Vec<String> {
        self.lock().messages.drain(..).collect()
    }
}

/// The `vendor-refresh` client [`ModPlugin`]: feeds inbound replies into the shared state.
pub struct VendorRefreshPlugin {
    handle: VendorRefreshHandle,
}

impl VendorRefreshPlugin {
    /// Creates the plugin together with the handle the UI uses.
    pub fn new() -> (Self, VendorRefreshHandle) {
        let handle = VendorRefreshHandle::default();
        (Self { handle: handle.clone() }, handle)
    }

    fn adopt_sender(&self, ctx: &ModContext) {
        if let Some(sender) = ctx.net_sender() {
            let package = self.handle.lock().package.clone();
            self.handle.attach_sender(package.sender(MOD_ID, sender));
        }
    }
}

impl ModPlugin for VendorRefreshPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new(MOD_ID, MOD_ID, "0.1.0")
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        self.handle.lock().package.bind(ctx);
        self.adopt_sender(ctx);
        let shared = Arc::clone(&self.handle.shared);
        ctx.register_hook::<LifecycleWorldLeave, _>(Phase::After, 0, move |_| {
            shared.lock().unwrap_or_else(|e| e.into_inner()).reset_session();
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        self.handle.lock().package.unbind();
        self.handle.detach();
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, _sender_id: u32, _channel_id: u16, payload: &[u8]) -> ModResult<()> {
        self.adopt_sender(ctx);
        if !self.handle.lock().receive(payload, Instant::now()) {
            ctx.log(d2_mod::LogLevel::Warn, "dropped a malformed vendor-refresh reply");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{HookRegistry, LifecycleWorldLeavePayload, LogLevel, ModLogger, PluginId, VendorRerollOutcome};

    const NPC: u32 = 55;
    const CHANNEL: u16 = 7;

    #[derive(Default)]
    struct Recorder {
        channel: Option<u16>,
        fail: Mutex<Option<String>>,
        sent: Mutex<Vec<(ModNetTarget, u16, Vec<u8>)>>,
    }

    impl Recorder {
        fn with_channel(channel: Option<u16>) -> Arc<Self> {
            Arc::new(Self { channel, ..Self::default() })
        }

        fn sent(&self) -> Vec<(ModNetTarget, u16, Vec<u8>)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl ModNetSender for Recorder {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            if let Some(reason) = self.fail.lock().unwrap().clone() {
                return Err(reason);
            }
            self.sent.lock().unwrap().push((target, channel_id, payload.to_vec()));
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            (mod_id == MOD_ID).then_some(self.channel).flatten()
        }
    }

    struct SilentLogger;

    impl ModLogger for SilentLogger {
        fn log(&self, _plugin_id: &str, _level: LogLevel, _message: &str) {}
    }

    fn ctx(sender: Option<Arc<dyn ModNetSender>>) -> ModContext {
        ModContext::new(PluginId::from(MOD_ID), Arc::new(HookRegistry::new()), None, Arc::new(SilentLogger), None)
            .with_net_sender(sender)
    }

    fn rig() -> (VendorRefreshPlugin, VendorRefreshHandle, Arc<Recorder>) {
        let (plugin, handle) = VendorRefreshPlugin::new();
        let recorder = Recorder::with_channel(Some(CHANNEL));
        handle.attach_sender(recorder.clone());
        (plugin, handle, recorder)
    }

    fn reply_frame(status: u8, npc: u32, item_count: u16, generation: u32, message: &str) -> Vec<u8> {
        wire::encode_reply(status, npc, VendorRerollOutcome { item_count, generation }, message)
    }

    fn deliver(plugin: &mut VendorRefreshPlugin, frame: &[u8]) {
        plugin.on_net_message(&mut ctx(None), 0, CHANNEL, frame).unwrap();
    }

    #[test]
    fn request_reroll_sends_the_golden_frame_to_the_server_channel() {
        let (_plugin, handle, recorder) = rig();
        handle.request_reroll_at(NPC, Instant::now()).unwrap();
        assert_eq!(recorder.sent(), vec![(ModNetTarget::Server, CHANNEL, vec![1, 55, 0, 0, 0])]);
        handle.request_reroll_at(0x0102_0304, Instant::now() + COOLDOWN).unwrap();
        assert_eq!(recorder.sent()[1].2, vec![1, 4, 3, 2, 1]);
    }

    #[test]
    fn cooldown_mirrors_fifty_frames_and_expires_exactly() {
        assert_eq!(COOLDOWN, Duration::from_millis(2000));
        let (_plugin, handle, recorder) = rig();
        let t0 = Instant::now();
        assert!(handle.can_reroll_at(t0));
        handle.request_reroll_at(NPC, t0).unwrap();
        assert!(!handle.can_reroll_at(t0));
        assert_eq!(handle.cooldown_remaining_at(t0), COOLDOWN);

        let almost = t0 + COOLDOWN - Duration::from_millis(1);
        assert_eq!(handle.cooldown_remaining_at(almost), Duration::from_millis(1));
        assert_eq!(
            handle.request_reroll_at(NPC, almost),
            Err(RerollError::Cooldown { remaining: Duration::from_millis(1) })
        );
        assert_eq!(recorder.sent().len(), 1);

        let expired = t0 + COOLDOWN;
        assert!(handle.can_reroll_at(expired));
        assert_eq!(handle.cooldown_remaining_at(expired), Duration::ZERO);
        handle.request_reroll_at(NPC, expired).unwrap();
        assert_eq!(recorder.sent().len(), 2);
    }

    #[test]
    fn cooldown_is_shared_across_vendors_like_the_server_per_player_limit() {
        let (_plugin, handle, recorder) = rig();
        let t0 = Instant::now();
        handle.request_reroll_at(NPC, t0).unwrap();
        assert!(matches!(handle.request_reroll_at(NPC + 1, t0), Err(RerollError::Cooldown { .. })));
        assert_eq!(recorder.sent().len(), 1);
    }

    #[test]
    fn unsendable_requests_report_why_and_do_not_arm_the_cooldown() {
        let (plugin, handle) = VendorRefreshPlugin::new();
        let t0 = Instant::now();
        assert_eq!(handle.request_reroll_at(NPC, t0), Err(RerollError::NotConnected));
        assert!(!handle.can_reroll_at(t0));
        drop(plugin);

        let no_channel = Recorder::with_channel(None);
        handle.attach_sender(no_channel.clone());
        assert_eq!(handle.request_reroll_at(NPC, t0), Err(RerollError::NoChannel));
        assert!(no_channel.sent().is_empty());

        let (_plugin, handle, recorder) = rig();
        *recorder.fail.lock().unwrap() = Some("queue full".to_owned());
        assert_eq!(handle.request_reroll_at(NPC, t0), Err(RerollError::Send("queue full".to_owned())));
        assert_eq!(handle.cooldown_remaining_at(t0), Duration::ZERO);
        *recorder.fail.lock().unwrap() = None;
        handle.request_reroll_at(NPC, t0).unwrap();
    }

    #[test]
    fn every_status_is_tracked_per_npc_with_generation_and_message() {
        let (mut plugin, handle, _recorder) = rig();
        let cases = [
            (wire::STATUS_OK, RerollStatus::Ok, 12u16, 3u32, "", "Vendor stock refreshed (12 items)."),
            (wire::STATUS_UNSUPPORTED, RerollStatus::Unsupported, 0, 0, "", "Vendor refresh is not supported by this server."),
            (wire::STATUS_UNKNOWN_UNIT, RerollStatus::UnknownUnit, 0, 0, "unknown unit 56", "Vendor refresh failed: unknown vendor: unknown unit 56"),
            (wire::STATUS_INVALID_REQUEST, RerollStatus::InvalidRequest, 0, 0, "", "Vendor refresh failed: invalid request."),
            (wire::STATUS_DENIED, RerollStatus::Denied, 0, 0, "too far away", "Vendor refresh denied: too far away"),
            (wire::STATUS_RATE_LIMITED, RerollStatus::RateLimited, 0, 0, "wait before rerolling again", "Vendor refresh is on cooldown: wait before rerolling again"),
            (9, RerollStatus::Unknown(9), 0, 0, "", "Vendor refresh failed (status 9)."),
        ];
        for (index, (code, status, item_count, generation, message, line)) in cases.into_iter().enumerate() {
            let npc = 100 + index as u32;
            assert_eq!(handle.latest_reply(npc), None);
            deliver(&mut plugin, &reply_frame(code, npc, item_count, generation, message));
            assert_eq!(
                handle.latest_reply(npc),
                Some(VendorReply { status, item_count, generation, message: message.to_owned() }),
                "status {code}"
            );
            assert_eq!(handle.take_messages(), vec![line.to_owned()], "status {code}");
        }
        assert_eq!(RerollStatus::from_code(wire::STATUS_OK).is_ok(), true);
        assert!(!RerollStatus::Denied.is_ok());
    }

    #[test]
    fn replies_overwrite_per_npc_without_touching_other_vendors() {
        let (mut plugin, handle, _recorder) = rig();
        deliver(&mut plugin, &reply_frame(wire::STATUS_OK, NPC, 10, 1, ""));
        deliver(&mut plugin, &reply_frame(wire::STATUS_OK, NPC + 1, 6, 4, ""));
        deliver(&mut plugin, &reply_frame(wire::STATUS_OK, NPC, 11, 2, ""));
        assert_eq!(handle.latest_reply(NPC).map(|r| (r.item_count, r.generation)), Some((11, 2)));
        assert_eq!(handle.latest_reply(NPC + 1).map(|r| (r.item_count, r.generation)), Some((6, 4)));
        assert_eq!(handle.take_messages().len(), 3);
        assert!(handle.take_messages().is_empty());
    }

    #[test]
    fn refusal_text_is_queued_for_the_message_log() {
        let (mut plugin, handle, _recorder) = rig();
        deliver(&mut plugin, &reply_frame(wire::STATUS_DENIED, NPC, 0, 0, "busy"));
        assert_eq!(handle.take_messages(), vec!["Vendor refresh denied: busy".to_owned()]);
    }

    #[test]
    fn a_rate_limited_reply_restarts_the_local_cooldown() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        assert!(shared.receive(&reply_frame(wire::STATUS_RATE_LIMITED, NPC, 0, 0, "wait"), t0));
        assert_eq!(shared.cooldown_remaining(t0), COOLDOWN);
        assert_eq!(shared.cooldown_remaining(t0 + COOLDOWN), Duration::ZERO);
        let mut ok = Shared::default();
        assert!(ok.receive(&reply_frame(wire::STATUS_OK, NPC, 1, 1, ""), t0));
        assert_eq!(ok.cooldown_remaining(t0), Duration::ZERO);
    }

    #[test]
    fn malformed_replies_are_dropped_without_state_change() {
        let (mut plugin, handle, _recorder) = rig();
        let good = reply_frame(wire::STATUS_DENIED, NPC, 0, 0, "no");
        deliver(&mut plugin, &good[..good.len() - 1]);
        deliver(&mut plugin, &[]);
        deliver(&mut plugin, &wire::encode_request(NPC));
        assert_eq!(handle.latest_reply(NPC), None);
        assert!(handle.take_messages().is_empty());
    }

    #[test]
    fn message_queue_is_bounded_and_keeps_the_newest_lines() {
        let (mut plugin, handle, _recorder) = rig();
        for generation in 0..(MAX_QUEUED_MESSAGES as u32 + 5) {
            deliver(&mut plugin, &reply_frame(wire::STATUS_OK, NPC, generation as u16, generation, ""));
        }
        let lines = handle.take_messages();
        assert_eq!(lines.len(), MAX_QUEUED_MESSAGES);
        assert_eq!(lines[0], "Vendor stock refreshed (5 items).");
    }

    #[test]
    fn world_leave_clears_replies_cooldown_and_messages_but_keeps_the_channel() {
        let (mut plugin, handle, recorder) = rig();
        let mut context = ctx(Some(recorder.clone()));
        plugin.on_enable(&mut context).unwrap();
        let t0 = Instant::now();
        handle.request_reroll_at(NPC, t0).unwrap();
        deliver(&mut plugin, &reply_frame(wire::STATUS_OK, NPC, 8, 2, ""));
        assert!(handle.latest_reply(NPC).is_some());

        let mut payload = LifecycleWorldLeavePayload { area_id: 1 };
        context.hooks().dispatch::<LifecycleWorldLeave>(&mut payload);
        assert_eq!(handle.latest_reply(NPC), None);
        assert!(handle.take_messages().is_empty());
        assert_eq!(handle.cooldown_remaining_at(t0), Duration::ZERO);
        handle.request_reroll_at(NPC, t0).unwrap();
        assert_eq!(recorder.sent().len(), 2);
    }

    #[test]
    fn disable_and_detach_drop_the_sender_and_all_state() {
        let (mut plugin, handle, recorder) = rig();
        let mut context = ctx(Some(recorder));
        plugin.on_enable(&mut context).unwrap();
        deliver(&mut plugin, &reply_frame(wire::STATUS_OK, NPC, 8, 2, ""));
        plugin.on_disable(&mut context).unwrap();
        assert_eq!(handle.latest_reply(NPC), None);
        assert!(handle.take_messages().is_empty());
        assert_eq!(handle.request_reroll_at(NPC, Instant::now()), Err(RerollError::NotConnected));

        let (_plugin, handle, _recorder) = rig();
        handle.request_reroll_at(NPC, Instant::now()).unwrap();
        handle.detach();
        assert!(!handle.can_reroll_at(Instant::now() + COOLDOWN));
        assert_eq!(handle.cooldown_remaining_at(Instant::now()), Duration::ZERO);
    }

    #[test]
    fn plugin_adopts_the_context_sender_and_reports_its_id() {
        let (mut plugin, handle) = VendorRefreshPlugin::new();
        assert_eq!(plugin.metadata().id.as_str(), MOD_ID);
        let recorder = Recorder::with_channel(Some(CHANNEL));
        plugin.on_enable(&mut ctx(Some(recorder.clone()))).unwrap();
        handle.request_reroll_at(NPC, Instant::now()).unwrap();
        assert_eq!(recorder.sent().len(), 1);

        let (mut late_plugin, late_handle) = VendorRefreshPlugin::new();
        late_plugin.on_enable(&mut ctx(None)).unwrap();
        assert_eq!(late_handle.request_reroll_at(NPC, Instant::now()), Err(RerollError::NotConnected));
        let late = Recorder::with_channel(Some(CHANNEL));
        late_plugin.on_net_message(&mut ctx(Some(late.clone())), 0, CHANNEL, &[]).unwrap();
        late_handle.request_reroll_at(NPC, Instant::now()).unwrap();
        assert_eq!(late.sent().len(), 1);
    }
}
