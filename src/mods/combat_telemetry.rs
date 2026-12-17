//! Client side of the `combat-telemetry` feature package: stream subscription, hover requests and hook re-dispatch of its `0xEC` channel.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use d2_mod::net::StateTimer;
use d2_mod::net::builtin_wire::combat_telemetry::{
    BuffDiffEvent, BuffTimersEvent, ClientMessage, MonsterInfoEvent, ServerMessage, HOOK_BUFF_DIFF, HOOK_BUFF_TIMERS,
    HOOK_DAMAGE, HOOK_MONSTER_INFO, STREAM_ALL, STREAM_BUFFS, STREAM_DAMAGE, STREAM_MONSTER, decode_client_message,
    decode_server_message, encode_hover, encode_subscribe,
};
use d2_mod::{
    HookFlow, LifecycleWorldEnter, LifecycleWorldLeave, LogLevel, ModContext, ModNetSender, ModNetTarget, ModPlugin, ModResult,
    Phase, PluginMetadata, SerializedHookOutcome,
};
use serde_json::Value;

/// Built-in plugin name shared with the server side of the same package.
pub const MOD_ID: &str = "combat-telemetry";
/// Sync service taking the C2S frame `[0x01][streams: u8]`.
pub const SERVICE_SUBSCRIBE: &str = "mod:combat-telemetry.subscribe";
/// Sync service taking the C2S frame `[0x02][unit_id: u32 LE]`.
pub const SERVICE_HOVER: &str = "mod:combat-telemetry.hover";
/// Subscriber key of every `mod:combat-telemetry.subscribe` call (the service ABI carries no caller identity).
pub const SERVICE_SUBSCRIBER_KEY: &str = "service";
/// Hover frames the server accepts per [`HOVER_WINDOW_MS`] (8 messages per 25 frames).
pub const HOVER_MAX_MESSAGES: usize = 8;
/// Hover rate window: 25 frames at 25 frames per second.
pub const HOVER_WINDOW_MS: u64 = 1000;

type Clock = Box<dyn Fn() -> u64 + Send + Sync>;

struct Outbox {
    sender: Arc<dyn ModNetSender>,
    mod_id: String,
}

impl Outbox {
    fn send(&self, payload: &[u8]) -> Result<(), String> {
        let channel = self
            .sender
            .channel_for_mod(&self.mod_id)
            .ok_or_else(|| format!("mod '{}' has no assigned session channel ID", self.mod_id))?;
        self.sender.send_mod_message(ModNetTarget::Server, channel, payload)
    }
}

#[derive(Default)]
struct Inner {
    subscribers: BTreeMap<String, u8>,
    outbox: Option<Outbox>,
    sent_union: u8,
    hover_sent_at: VecDeque<u64>,
    buffs: BTreeMap<u32, BTreeSet<u16>>,
    timers: BTreeMap<u32, Vec<StateTimer>>,
    monster: Option<MonsterInfoEvent>,
}

impl Inner {
    fn union(&self) -> u8 {
        self.subscribers.values().fold(0, |acc, streams| acc | streams)
    }

    fn clear_world_state(&mut self) {
        self.buffs.clear();
        self.timers.clear();
        self.monster = None;
        self.hover_sent_at.clear();
    }
}

struct Shared {
    clock: Clock,
    active: AtomicU8,
    inner: Mutex<Inner>,
}

/// Shared handle on the telemetry state: subscriber union, hover limiter and the latest decoded buffs, timers and monster.
#[derive(Clone)]
pub struct TelemetryHandle(Arc<Shared>);

impl Default for TelemetryHandle {
    fn default() -> Self {
        let epoch = Instant::now();
        Self::with_clock(Box::new(move || epoch.elapsed().as_millis() as u64))
    }
}

impl TelemetryHandle {
    /// Builds a handle whose hover limiter reads `clock` (milliseconds, monotonic).
    pub fn with_clock(clock: Clock) -> Self {
        Self(Arc::new(Shared { clock, active: AtomicU8::new(0), inner: Mutex::new(Inner::default()) }))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Union of every subscriber's stream bits; a lock-free read.
    pub fn active_streams(&self) -> u8 {
        self.0.active.load(Ordering::Relaxed)
    }

    /// Sets `key`'s stream bits (`0` removes it) and returns the new union; the server hears of a union change only.
    pub fn set_subscriber(&self, key: &str, streams: u8) -> Result<u8, String> {
        if streams & !STREAM_ALL != 0 {
            return Err(format!("unknown telemetry stream bits 0x{:02X}", streams & !STREAM_ALL));
        }
        let mut inner = self.lock();
        if streams == 0 {
            inner.subscribers.remove(key);
        } else {
            inner.subscribers.insert(key.to_owned(), streams);
        }
        Ok(self.reconcile(&mut inner))
    }

    /// Drops `key`'s subscription, for example when its plugin is disabled, and returns the new union.
    pub fn remove_subscriber(&self, key: &str) -> u8 {
        let mut inner = self.lock();
        inner.subscribers.remove(key);
        self.reconcile(&mut inner)
    }

    /// Sends a hover request unless the monster stream is off, no channel is assigned or the rate limit is spent.
    pub fn hover(&self, unit: u32) -> bool {
        let mut inner = self.lock();
        if inner.union() & STREAM_MONSTER == 0 {
            return false;
        }
        let now = (self.0.clock)();
        while inner.hover_sent_at.front().is_some_and(|&at| now.saturating_sub(at) >= HOVER_WINDOW_MS) {
            inner.hover_sent_at.pop_front();
        }
        if inner.hover_sent_at.len() >= HOVER_MAX_MESSAGES {
            return false;
        }
        let Some(outbox) = &inner.outbox else { return false };
        if outbox.send(&encode_hover(unit)).is_err() {
            return false;
        }
        inner.hover_sent_at.push_back(now);
        true
    }

    /// Active buff states per unit, maintained from `BuffDiff` messages while the buff stream is on.
    pub fn latest_buffs(&self) -> BTreeMap<u32, BTreeSet<u16>> {
        self.lock().buffs.clone()
    }

    /// Latest `BuffTimers` per unit while the buff stream is on.
    pub fn latest_timers(&self) -> BTreeMap<u32, Vec<StateTimer>> {
        self.lock().timers.clone()
    }

    /// Latest `MonsterInfo` while the monster stream is on.
    pub fn latest_monster(&self) -> Option<MonsterInfoEvent> {
        self.lock().monster
    }

    fn attach(&self, sender: Option<Arc<dyn ModNetSender>>, mod_id: &str) {
        let mut inner = self.lock();
        inner.outbox = sender.map(|sender| Outbox { sender, mod_id: mod_id.to_owned() });
        inner.sent_union = 0;
        self.reconcile(&mut inner);
    }

    fn detach(&self) {
        let mut inner = self.lock();
        inner.subscribers.clear();
        self.reconcile(&mut inner);
        inner.outbox = None;
        inner.sent_union = 0;
        inner.clear_world_state();
    }

    fn enter_world(&self) {
        let mut inner = self.lock();
        inner.clear_world_state();
        inner.sent_union = 0;
        self.reconcile(&mut inner);
    }

    fn leave_world(&self) {
        let mut inner = self.lock();
        inner.clear_world_state();
        inner.sent_union = 0;
    }

    // Publishes the union, drops state of streams that went off and sends `Subscribe` only when the union changed.
    fn reconcile(&self, inner: &mut Inner) -> u8 {
        let union = inner.union();
        self.0.active.store(union, Ordering::Relaxed);
        if union & STREAM_BUFFS == 0 {
            inner.buffs.clear();
            inner.timers.clear();
        }
        if union & STREAM_MONSTER == 0 {
            inner.monster = None;
        }
        if union != inner.sent_union
            && let Some(outbox) = &inner.outbox
            && outbox.send(&encode_subscribe(union)).is_ok()
        {
            inner.sent_union = union;
        }
        union
    }

    // Applies a decoded message to the latest state; `false` when its stream is off and it must be dropped.
    fn accept(&self, message: &ServerMessage) -> bool {
        let mut inner = self.lock();
        let union = inner.union();
        match message {
            ServerMessage::BuffDiff(event) => {
                if union & STREAM_BUFFS == 0 {
                    return false;
                }
                let states = inner.buffs.entry(event.unit).or_default();
                for state in &event.removed {
                    states.remove(state);
                }
                states.extend(event.added.iter().copied());
                if states.is_empty() {
                    inner.buffs.remove(&event.unit);
                }
            }
            ServerMessage::BuffTimers(event) => {
                if union & STREAM_BUFFS == 0 {
                    return false;
                }
                if event.timers.is_empty() {
                    inner.timers.remove(&event.unit);
                } else {
                    inner.timers.insert(event.unit, event.timers.clone());
                }
            }
            ServerMessage::Damage(_) => return union & STREAM_DAMAGE != 0,
            ServerMessage::MonsterInfo(event) => {
                if union & STREAM_MONSTER == 0 {
                    return false;
                }
                inner.monster = Some(*event);
            }
        }
        true
    }
}

fn redispatch(ctx: &ModContext, hook: &str, to_value: impl FnOnce() -> serde_json::Result<Value>) {
    if !ctx.hooks().has_hooks(hook) {
        return;
    }
    let mut payload = match to_value() {
        Ok(payload) => payload,
        Err(err) => return ctx.log(LogLevel::Warn, &format!("cannot encode {hook} payload: {err}")),
    };
    for err in ctx.dispatch_json(hook, &mut payload).errors {
        ctx.log(LogLevel::Warn, &format!("[{}] {}: {}", err.hook_id, err.plugin_id, err.message));
    }
}

/// Client plugin of the `combat-telemetry` package.
#[derive(Default)]
pub struct CombatTelemetryPlugin {
    handle: TelemetryHandle,
}

impl CombatTelemetryPlugin {
    pub fn with_handle(handle: TelemetryHandle) -> Self {
        Self { handle }
    }

    /// Shared handle for native readers and subscribers.
    pub fn handle(&self) -> TelemetryHandle {
        self.handle.clone()
    }
}

impl ModPlugin for CombatTelemetryPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(MOD_ID, "Combat Telemetry", "0.1.0");
        meta.description = "Buff, floating-damage and monster-display streams for other mods.".to_owned();
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        self.handle.attach(ctx.net_sender().cloned(), ctx.plugin_id().as_str());

        let handle = self.handle.clone();
        ctx.register_serialized_hook(SERVICE_SUBSCRIBE, Phase::Replace, 0, move |bytes| match decode_client_message(bytes) {
            Some(ClientMessage::Subscribe(streams)) => {
                let caller = d2_mod::hooks::current_dispatch_caller();
                let key = caller.as_ref().map(|id| id.as_str()).unwrap_or(SERVICE_SUBSCRIBER_KEY);
                handle.set_subscriber(key, streams)?;
                Ok(SerializedHookOutcome::Unchanged(HookFlow::Continue))
            }
            _ => Err(format!("malformed {SERVICE_SUBSCRIBE} request {bytes:02X?}")),
        });

        let handle = self.handle.clone();
        ctx.register_serialized_hook(SERVICE_HOVER, Phase::Replace, 0, move |bytes| match decode_client_message(bytes) {
            Some(ClientMessage::Hover { unit }) => {
                handle.hover(unit);
                Ok(SerializedHookOutcome::Unchanged(HookFlow::Continue))
            }
            _ => Err(format!("malformed {SERVICE_HOVER} request {bytes:02X?}")),
        });

        let handle = self.handle.clone();
        ctx.register_hook::<LifecycleWorldEnter, _>(Phase::After, 0, move |_| {
            handle.enter_world();
            HookFlow::Continue
        });
        let handle = self.handle.clone();
        ctx.register_hook::<LifecycleWorldLeave, _>(Phase::After, 0, move |_| {
            handle.leave_world();
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        self.handle.detach();
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, _sender_id: u32, _channel_id: u16, payload: &[u8]) -> ModResult<()> {
        // Fast path: with no subscriber the server sends nothing, so nothing is decoded or dispatched.
        if self.handle.active_streams() == 0 {
            return Ok(());
        }
        let Some(message) = decode_server_message(payload) else {
            ctx.log(LogLevel::Warn, &format!("dropped malformed telemetry frame ({} bytes)", payload.len()));
            return Ok(());
        };
        if !self.handle.accept(&message) {
            return Ok(());
        }
        match &message {
            ServerMessage::BuffDiff(event) => redispatch(ctx, HOOK_BUFF_DIFF, || serde_json::to_value(event)),
            ServerMessage::BuffTimers(event) => redispatch(ctx, HOOK_BUFF_TIMERS, || serde_json::to_value(event)),
            ServerMessage::MonsterInfo(event) => redispatch(ctx, HOOK_MONSTER_INFO, || serde_json::to_value(event)),
            ServerMessage::Damage(records) => {
                for record in records {
                    redispatch(ctx, HOOK_DAMAGE, || serde_json::to_value(record));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::net::builtin_wire::combat_telemetry::{
        DamageEvent, HitEvent, ResistPair, encode_buff_chunks, encode_buff_timers, encode_damage_batches, encode_monster_info,
    };
    use d2_mod::net::{ResistValue, UnitResists, WorldUnitSnapshot};
    use d2_mod::plugin::StderrLogger;
    use d2_mod::{DispatchReport, HookRegistry, ModManager, PluginId};
    use std::sync::atomic::AtomicU64;

    const CHANNEL: u16 = 9;

    struct FakeSender {
        channel: Mutex<Option<u16>>,
        sent: Mutex<Vec<(u16, Vec<u8>)>>,
    }

    impl FakeSender {
        fn new(channel: Option<u16>) -> Arc<Self> {
            Arc::new(Self { channel: Mutex::new(channel), sent: Mutex::new(Vec::new()) })
        }

        fn frames(&self) -> Vec<Vec<u8>> {
            self.sent.lock().unwrap().iter().map(|(_, payload)| payload.clone()).collect()
        }
    }

    impl ModNetSender for FakeSender {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            assert_eq!(target, ModNetTarget::Server);
            self.sent.lock().unwrap().push((channel_id, payload.to_vec()));
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            assert_eq!(mod_id, MOD_ID);
            *self.channel.lock().unwrap()
        }
    }

    struct Rig {
        hooks: Arc<HookRegistry>,
        sender: Arc<FakeSender>,
        clock: Arc<AtomicU64>,
        plugin: CombatTelemetryPlugin,
        ctx: ModContext,
    }

    impl Rig {
        fn new() -> Self {
            Self::with_channel(Some(CHANNEL))
        }

        fn with_channel(channel: Option<u16>) -> Self {
            let hooks = Arc::new(HookRegistry::new());
            let sender = FakeSender::new(channel);
            let clock = Arc::new(AtomicU64::new(0));
            let read = Arc::clone(&clock);
            let mut plugin = CombatTelemetryPlugin::with_handle(TelemetryHandle::with_clock(Box::new(move || read.load(Ordering::Relaxed))));
            let mut ctx = ModContext::new(PluginId::from(MOD_ID), Arc::clone(&hooks), None, Arc::new(StderrLogger), None)
                .with_net_sender(Some(Arc::clone(&sender) as Arc<dyn ModNetSender>));
            plugin.on_enable(&mut ctx).unwrap();
            Self { hooks, sender, clock, plugin, ctx }
        }

        fn handle(&self) -> TelemetryHandle {
            self.plugin.handle()
        }

        fn call(&self, service: &str, request: &[u8]) -> DispatchReport {
            let mut bytes = request.to_vec();
            self.hooks.dispatch_serialized(service, &mut bytes)
        }

        fn deliver(&mut self, frame: &[u8]) {
            self.plugin.on_net_message(&mut self.ctx, 0, CHANNEL, frame).unwrap();
        }

        fn consumer(&self, hook: &str) -> Arc<Mutex<Vec<Value>>> {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&seen);
            self.hooks.register_json(hook, PluginId::from("consumer"), Phase::After, 0, move |value: &mut Value| {
                sink.lock().unwrap().push(value.clone());
                HookFlow::Continue
            });
            seen
        }

        fn advance(&self, ms: u64) {
            self.clock.fetch_add(ms, Ordering::Relaxed);
        }
    }

    fn json(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn service_and_hook_ids_match_both_sdks() {
        assert_eq!(MOD_ID, "combat-telemetry");
        assert_eq!(SERVICE_SUBSCRIBE, "mod:combat-telemetry.subscribe");
        assert_eq!(SERVICE_HOVER, "mod:combat-telemetry.hover");
        assert_eq!(HOOK_BUFF_DIFF, "mod:combat-telemetry.buff_diff");
        assert_eq!(HOOK_BUFF_TIMERS, "mod:combat-telemetry.buff_timers");
        assert_eq!(HOOK_DAMAGE, "mod:combat-telemetry.damage");
        assert_eq!(HOOK_MONSTER_INFO, "mod:combat-telemetry.monster_info");
        assert_eq!(HOVER_MAX_MESSAGES, 8);
        assert_eq!(HOVER_WINDOW_MS, 25 * 1000 / 25);
    }

    #[test]
    fn subscriber_union_is_or_ed_and_only_changes_reach_the_wire() {
        let rig = Rig::new();
        let handle = rig.handle();
        assert_eq!(handle.set_subscriber("a", STREAM_BUFFS), Ok(STREAM_BUFFS));
        assert_eq!(handle.set_subscriber("b", STREAM_DAMAGE), Ok(STREAM_BUFFS | STREAM_DAMAGE));
        assert_eq!(handle.set_subscriber("c", STREAM_BUFFS), Ok(STREAM_BUFFS | STREAM_DAMAGE));
        assert_eq!(handle.set_subscriber("a", STREAM_BUFFS), Ok(STREAM_BUFFS | STREAM_DAMAGE));
        assert_eq!(rig.sender.frames(), vec![vec![0x01, 1], vec![0x01, 3]]);
        assert_eq!(handle.active_streams(), 3);

        assert_eq!(handle.set_subscriber("b", STREAM_ALL), Ok(STREAM_ALL));
        assert_eq!(rig.sender.frames().last().unwrap(), &vec![0x01, 7]);
        assert_eq!(handle.set_subscriber("b", STREAM_BUFFS), Ok(STREAM_BUFFS));
        assert_eq!(rig.sender.frames().last().unwrap(), &vec![0x01, 1]);
        assert!(rig.sender.sent.lock().unwrap().iter().all(|(channel, _)| *channel == CHANNEL));
    }

    #[test]
    fn unknown_stream_bits_are_rejected_without_a_wire_send() {
        let rig = Rig::new();
        assert!(rig.handle().set_subscriber("a", 0x08).unwrap_err().contains("stream bits"));
        assert_eq!(rig.handle().active_streams(), 0);
        assert!(rig.sender.frames().is_empty());
    }

    #[test]
    fn unsubscribe_and_removal_shrink_the_union_down_to_zero() {
        let rig = Rig::new();
        let handle = rig.handle();
        handle.set_subscriber("a", STREAM_BUFFS).unwrap();
        handle.set_subscriber("b", STREAM_MONSTER).unwrap();
        assert_eq!(handle.set_subscriber("a", 0), Ok(STREAM_MONSTER));
        assert_eq!(handle.remove_subscriber("b"), 0);
        assert_eq!(handle.remove_subscriber("b"), 0);
        assert_eq!(handle.remove_subscriber("never-subscribed"), 0);
        assert_eq!(rig.sender.frames(), vec![vec![1, 1], vec![1, 5], vec![1, 4], vec![1, 0]]);
        assert_eq!(handle.active_streams(), 0);
    }

    #[test]
    fn subscribe_service_takes_the_sdk_frame_and_rejects_malformed_ones() {
        let rig = Rig::new();
        assert!(rig.call(SERVICE_SUBSCRIBE, &[0x01, 0x05]).errors.is_empty());
        assert_eq!(rig.handle().active_streams(), 5);
        assert_eq!(rig.sender.frames(), vec![vec![0x01, 0x05]]);
        assert!(rig.call(SERVICE_SUBSCRIBE, &[0x01, 0x05]).errors.is_empty());
        assert_eq!(rig.sender.frames().len(), 1, "unchanged union is not resent");

        for bad in [&[][..], &[0x01][..], &[0x01, 0x08][..], &[0x02, 0, 0, 0, 0][..], &[0x01, 1, 0][..]] {
            assert_eq!(rig.call(SERVICE_SUBSCRIBE, bad).errors.len(), 1, "{bad:?}");
        }
        assert_eq!(rig.handle().active_streams(), 5);

        assert!(rig.call(SERVICE_SUBSCRIBE, &[0x01, 0x00]).errors.is_empty());
        assert_eq!(rig.handle().active_streams(), 0);
        assert_eq!(rig.sender.frames().last().unwrap(), &vec![0x01, 0x00]);
    }

    #[test]
    fn service_subscription_unions_with_native_subscribers() {
        let rig = Rig::new();
        rig.handle().set_subscriber("native", STREAM_DAMAGE).unwrap();
        rig.call(SERVICE_SUBSCRIBE, &[0x01, STREAM_BUFFS]);
        assert_eq!(rig.handle().active_streams(), STREAM_BUFFS | STREAM_DAMAGE);
        rig.call(SERVICE_SUBSCRIBE, &[0x01, 0]);
        assert_eq!(rig.handle().active_streams(), STREAM_DAMAGE);
        assert_eq!(rig.sender.frames(), vec![vec![1, 2], vec![1, 3], vec![1, 2]]);
    }

    #[test]
    fn subscription_waits_for_the_channel_and_is_resent_on_world_enter() {
        let rig = Rig::with_channel(None);
        rig.handle().set_subscriber("a", STREAM_BUFFS).unwrap();
        assert_eq!(rig.handle().active_streams(), STREAM_BUFFS);
        assert!(rig.sender.frames().is_empty());

        *rig.sender.channel.lock().unwrap() = Some(CHANNEL);
        rig.hooks.dispatch_json("lifecycle.world_enter", &mut json(r#"{"area_id":1,"act":0,"difficulty":0}"#));
        assert_eq!(rig.sender.frames(), vec![vec![1, 1]]);

        rig.hooks.dispatch_json("lifecycle.world_enter", &mut json(r#"{"area_id":2,"act":0,"difficulty":0}"#));
        assert_eq!(rig.sender.frames(), vec![vec![1, 1], vec![1, 1]], "a new world needs its own subscription");
    }

    #[test]
    fn world_enter_without_subscribers_sends_nothing() {
        let rig = Rig::new();
        rig.hooks.dispatch_json("lifecycle.world_enter", &mut json(r#"{"area_id":1,"act":0,"difficulty":0}"#));
        assert!(rig.sender.frames().is_empty());
    }

    #[test]
    fn subscribers_registered_before_enable_are_sent_on_attach() {
        let handle = TelemetryHandle::default();
        handle.set_subscriber("early", STREAM_MONSTER).unwrap();
        assert_eq!(handle.active_streams(), STREAM_MONSTER);
        let sender = FakeSender::new(Some(CHANNEL));
        handle.attach(Some(Arc::clone(&sender) as Arc<dyn ModNetSender>), MOD_ID);
        assert_eq!(sender.frames(), vec![vec![1, 4]]);
    }

    #[test]
    fn disabling_the_plugin_clears_subscribers_services_and_world_state() {
        let hooks = Arc::new(HookRegistry::new());
        let sender = FakeSender::new(Some(CHANNEL));
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager.set_net_sender(Arc::clone(&sender) as Arc<dyn ModNetSender>);
        let plugin = CombatTelemetryPlugin::default();
        let handle = plugin.handle();
        manager.register_plugin(Box::new(plugin)).unwrap();
        manager.enable_mod(MOD_ID).unwrap();
        assert!(hooks.has_hooks(SERVICE_SUBSCRIBE) && hooks.has_hooks(SERVICE_HOVER));

        handle.set_subscriber("other-plugin", STREAM_BUFFS).unwrap();
        let mut request = vec![0x01, STREAM_MONSTER];
        hooks.dispatch_serialized(SERVICE_SUBSCRIBE, &mut request);
        manager.dispatch_net_message(MOD_ID, 0, CHANNEL, &encode_buff_chunks(5, &[3], &[])[0]).unwrap();
        assert_eq!(handle.latest_buffs().len(), 1);

        manager.disable_mod(MOD_ID).unwrap();
        assert_eq!(handle.active_streams(), 0);
        assert!(handle.latest_buffs().is_empty());
        assert_eq!(sender.frames().last().unwrap(), &vec![1, 0], "server is told to stop");
        assert!(!hooks.has_hooks(SERVICE_SUBSCRIBE) && !hooks.has_hooks(SERVICE_HOVER));

        manager.enable_mod(MOD_ID).unwrap();
        assert_eq!(handle.active_streams(), 0, "a re-enabled plugin starts without subscribers");
        assert_eq!(sender.frames().len(), 3);
    }

    #[test]
    fn hover_is_limited_to_eight_messages_per_window() {
        let rig = Rig::new();
        let handle = rig.handle();
        handle.set_subscriber("a", STREAM_MONSTER).unwrap();
        for unit in 0..8 {
            assert!(handle.hover(unit), "{unit}");
        }
        assert!(!handle.hover(8));
        rig.advance(HOVER_WINDOW_MS - 1);
        assert!(!handle.hover(9));
        rig.advance(1);
        for unit in 10..18 {
            assert!(handle.hover(unit), "{unit}");
        }
        assert!(!handle.hover(18));
        let hovers: Vec<Vec<u8>> = rig.sender.frames().into_iter().filter(|f| f[0] == 0x02).collect();
        assert_eq!(hovers.len(), 16);
        assert_eq!(hovers[0], vec![0x02, 0, 0, 0, 0]);
        assert_eq!(hovers[8], vec![0x02, 10, 0, 0, 0]);
    }

    #[test]
    fn hover_window_slides_instead_of_resetting() {
        let rig = Rig::new();
        let handle = rig.handle();
        handle.set_subscriber("a", STREAM_MONSTER).unwrap();
        assert!(handle.hover(1));
        rig.advance(600);
        for unit in 2..9 {
            assert!(handle.hover(unit));
        }
        assert!(!handle.hover(9));
        rig.advance(400);
        assert!(handle.hover(9), "only the first send aged out");
        assert!(!handle.hover(10));
    }

    #[test]
    fn hover_service_encodes_the_sdk_frame_and_drops_rate_limited_calls_quietly() {
        let rig = Rig::new();
        rig.handle().set_subscriber("a", STREAM_MONSTER).unwrap();
        assert!(rig.call(SERVICE_HOVER, &[0x02, 0x04, 0x03, 0x02, 0x01]).errors.is_empty());
        assert_eq!(rig.sender.frames().last().unwrap(), &vec![0x02, 0x04, 0x03, 0x02, 0x01]);
        for _ in 0..20 {
            assert!(rig.call(SERVICE_HOVER, &[0x02, 7, 0, 0, 0]).errors.is_empty());
        }
        assert_eq!(rig.sender.frames().iter().filter(|f| f[0] == 0x02).count(), 8);
        for bad in [&[][..], &[0x02][..], &[0x02, 1, 0, 0][..], &[0x01, 1][..], &[0x02, 1, 0, 0, 0, 0][..]] {
            assert_eq!(rig.call(SERVICE_HOVER, bad).errors.len(), 1, "{bad:?}");
        }
    }

    #[test]
    fn hover_needs_the_monster_stream_and_a_channel_and_only_sent_frames_count() {
        let rig = Rig::new();
        let handle = rig.handle();
        assert!(!handle.hover(1), "no subscriber");
        handle.set_subscriber("a", STREAM_BUFFS | STREAM_DAMAGE).unwrap();
        assert!(!handle.hover(1), "monster stream off");

        let rig = Rig::with_channel(None);
        let handle = rig.handle();
        handle.set_subscriber("a", STREAM_MONSTER).unwrap();
        for _ in 0..20 {
            assert!(!handle.hover(1), "no channel");
        }
        *rig.sender.channel.lock().unwrap() = Some(CHANNEL);
        assert!(handle.hover(1), "failed attempts did not spend the budget");
    }

    #[test]
    fn buff_diff_updates_latest_state_and_dispatches_the_hook() {
        let mut rig = Rig::new();
        let seen = rig.consumer(HOOK_BUFF_DIFF);
        rig.handle().set_subscriber("a", STREAM_BUFFS).unwrap();

        rig.deliver(&[0x10, 1, 0, 0, 0, 2, 0, 3, 0, 5, 0]);
        rig.deliver(&[0x10, 1, 0, 0, 0, 1, 1, 8, 0, 3, 0]);
        assert_eq!(rig.handle().latest_buffs(), BTreeMap::from([(1, BTreeSet::from([5, 8]))]));

        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], json(r#"{"unit":1,"added":[3,5],"removed":[]}"#));
        assert_eq!(seen[1], json(r#"{"unit":1,"added":[8],"removed":[3]}"#));
        assert_eq!(serde_json::from_value::<BuffDiffEvent>(seen[1].clone()).unwrap(), BuffDiffEvent { unit: 1, added: vec![8], removed: vec![3] });
    }

    #[test]
    fn buff_diff_removing_every_state_forgets_the_unit() {
        let mut rig = Rig::new();
        rig.handle().set_subscriber("a", STREAM_BUFFS).unwrap();
        rig.deliver(&encode_buff_chunks(4, &[1, 2], &[])[0]);
        rig.deliver(&encode_buff_chunks(4, &[], &[1, 2])[0]);
        assert!(rig.handle().latest_buffs().is_empty());
    }

    #[test]
    fn buff_timers_golden_frame_updates_latest_timers_and_dispatches_the_hook() {
        let mut rig = Rig::new();
        let seen = rig.consumer(HOOK_BUFF_TIMERS);
        rig.handle().set_subscriber("a", STREAM_BUFFS).unwrap();

        rig.deliver(&[0x13, 1, 0, 0, 0, 2, 3, 0, 250, 0, 0, 0, 5, 0, 0, 0, 0, 0]);
        let expected = vec![StateTimer { state: 3, remaining_frames: 250 }, StateTimer { state: 5, remaining_frames: 0 }];
        assert_eq!(rig.handle().latest_timers(), BTreeMap::from([(1, expected.clone())]));
        let first = seen.lock().unwrap()[0].clone();
        assert_eq!(first, json(r#"{"unit":1,"timers":[{"state":3,"remaining_frames":250},{"state":5,"remaining_frames":0}]}"#));
        assert_eq!(serde_json::from_value::<BuffTimersEvent>(first).unwrap(), BuffTimersEvent { unit: 1, timers: expected });

        rig.deliver(&encode_buff_timers(1, &[])[0]);
        assert!(rig.handle().latest_timers().is_empty());
        assert_eq!(seen.lock().unwrap()[1], json(r#"{"unit":1,"timers":[]}"#));
    }

    #[test]
    fn damage_golden_frame_dispatches_one_hook_per_record() {
        let mut rig = Rig::new();
        let seen = rig.consumer(HOOK_DAMAGE);
        rig.handle().set_subscriber("a", STREAM_DAMAGE).unwrap();

        rig.deliver(&[0x11, 2, 132, 3, 0, 0, 0x20, 0, 0b101, 40, 0, 0, 0, 7, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], json(r#"{"victim":900,"hit_flags":32,"physical":40,"magic":0,"fire":7,"cold":0,"lightning":0,"poison":0}"#));
        assert_eq!(
            serde_json::from_value::<DamageEvent>(seen[0].clone()).unwrap(),
            DamageEvent { victim: 900, hit_flags: 0x20, physical: 40, fire: 7, ..DamageEvent::default() }
        );
        assert_eq!(serde_json::from_value::<DamageEvent>(seen[1].clone()).unwrap(), DamageEvent { victim: 1, ..DamageEvent::default() });
    }

    #[test]
    fn monster_info_golden_frame_updates_latest_monster_and_dispatches_the_hook() {
        let mut rig = Rig::new();
        let seen = rig.consumer(HOOK_MONSTER_INFO);
        rig.handle().set_subscriber("a", STREAM_MONSTER).unwrap();

        let snapshot = WorldUnitSnapshot { unit_id: 0xF4, class_id: 42, x: 1, y: 2, hp: 900, alive: true, is_corpse: false, airborne: false, rarity: 2 };
        let resists = UnitResists {
            physical: ResistValue { current: 0, max: 75 },
            fire: ResistValue { current: 50, max: 75 },
            cold: ResistValue { current: 100, max: 100 },
            ..UnitResists::default()
        };
        let frame = encode_monster_info(&snapshot, &resists);
        assert_eq!(&frame[..9], &[0x12, 0xF4, 0, 0, 0, 42, 0, 2, 1]);
        rig.deliver(&frame);

        let event = rig.handle().latest_monster().expect("latest monster");
        assert_eq!((event.unit, event.class_id, event.rarity, event.alive, event.hp, event.immune), (0xF4, 42, 2, true, 900, 8));
        assert_eq!(event.fire, ResistPair { current: 50, max: 75 });
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(serde_json::from_value::<MonsterInfoEvent>(seen[0].clone()).unwrap(), event);
        assert_eq!(seen[0]["cold"], json(r#"{"current":100,"max":100}"#));
        assert_eq!(seen[0]["immune"], json("8"));
    }

    #[test]
    fn damage_batches_from_the_server_encoder_round_trip_through_the_hook() {
        let mut rig = Rig::new();
        let seen = rig.consumer(HOOK_DAMAGE);
        rig.handle().set_subscriber("a", STREAM_DAMAGE).unwrap();
        let hit = HitEvent { victim_guid: 5, phys: 10, mag: 1, fire: 2, cold: 3, light: 4, pois: 5, ..HitEvent::default() };
        let hits: Vec<&HitEvent> = std::iter::repeat_n(&hit, 40).collect();
        for batch in encode_damage_batches(&hits) {
            rig.deliver(&batch);
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 40);
        let record: DamageEvent = serde_json::from_value(seen[39].clone()).unwrap();
        assert_eq!((record.victim, record.physical, record.magic, record.fire, record.cold, record.lightning, record.poison), (5, 10, 1, 2, 3, 4, 5));
    }

    #[test]
    fn no_subscribers_means_no_decode_no_dispatch_and_no_state() {
        let mut rig = Rig::new();
        let diff = rig.consumer(HOOK_BUFF_DIFF);
        let damage = rig.consumer(HOOK_DAMAGE);
        rig.deliver(&[0x10, 1, 0, 0, 0, 1, 0, 3, 0]);
        rig.deliver(&[0x11, 1, 1, 0, 0, 0, 0, 0, 1, 5, 0, 0, 0]);
        rig.deliver(&[0xFF, 0xFF]);
        assert!(diff.lock().unwrap().is_empty() && damage.lock().unwrap().is_empty());
        assert!(rig.handle().latest_buffs().is_empty());
        assert_eq!(rig.handle().active_streams(), 0);
        assert!(rig.sender.frames().is_empty());
    }

    #[test]
    fn frames_of_streams_that_are_off_are_dropped() {
        let mut rig = Rig::new();
        let diff = rig.consumer(HOOK_BUFF_DIFF);
        let damage = rig.consumer(HOOK_DAMAGE);
        rig.handle().set_subscriber("a", STREAM_DAMAGE).unwrap();
        rig.deliver(&[0x10, 1, 0, 0, 0, 1, 0, 3, 0]);
        rig.deliver(&[0x13, 1, 0, 0, 0, 0]);
        rig.deliver(&encode_monster_info(&WorldUnitSnapshot { unit_id: 1, class_id: 1, x: 0, y: 0, hp: 1, alive: true, is_corpse: false, airborne: false, rarity: 0 }, &UnitResists::default()));
        rig.deliver(&[0x11, 1, 1, 0, 0, 0, 0, 0, 1, 5, 0, 0, 0]);
        assert!(diff.lock().unwrap().is_empty());
        assert_eq!(damage.lock().unwrap().len(), 1);
        assert!(rig.handle().latest_buffs().is_empty() && rig.handle().latest_monster().is_none());
    }

    #[test]
    fn malformed_frames_are_dropped_without_touching_state() {
        let mut rig = Rig::new();
        let diff = rig.consumer(HOOK_BUFF_DIFF);
        rig.handle().set_subscriber("a", STREAM_ALL).unwrap();
        rig.deliver(&[0x10, 1, 0, 0, 0, 2, 0, 3, 0]);
        rig.deliver(&[]);
        rig.deliver(&[0x7F, 1, 2]);
        assert!(diff.lock().unwrap().is_empty());
        assert!(rig.handle().latest_buffs().is_empty());
    }

    #[test]
    fn world_leave_and_unsubscribing_clear_the_latest_state() {
        let mut rig = Rig::new();
        let handle = rig.handle();
        handle.set_subscriber("a", STREAM_BUFFS | STREAM_MONSTER).unwrap();
        rig.deliver(&encode_buff_chunks(1, &[3], &[])[0]);
        rig.deliver(&encode_buff_timers(1, &[StateTimer { state: 3, remaining_frames: 9 }])[0]);
        let snapshot = WorldUnitSnapshot { unit_id: 1, class_id: 1, x: 0, y: 0, hp: 1, alive: true, is_corpse: false, airborne: false, rarity: 0 };
        rig.deliver(&encode_monster_info(&snapshot, &UnitResists::default()));
        assert!(!handle.latest_buffs().is_empty() && !handle.latest_timers().is_empty() && handle.latest_monster().is_some());

        handle.set_subscriber("a", STREAM_BUFFS).unwrap();
        assert!(handle.latest_monster().is_none(), "monster stream went off");
        assert!(!handle.latest_buffs().is_empty());

        rig.hooks.dispatch_json("lifecycle.world_leave", &mut json(r#"{"area_id":1}"#));
        assert!(handle.latest_buffs().is_empty() && handle.latest_timers().is_empty());
        assert_eq!(handle.active_streams(), STREAM_BUFFS, "subscribers outlive a world");

        rig.deliver(&encode_buff_chunks(1, &[4], &[])[0]);
        handle.set_subscriber("a", 0).unwrap();
        assert!(handle.latest_buffs().is_empty());
    }

    #[test]
    fn world_leave_resets_hover_budget_and_sent_union() {
        let rig = Rig::new();
        let handle = rig.handle();
        handle.set_subscriber("a", STREAM_MONSTER).unwrap();
        for unit in 0..8 {
            handle.hover(unit);
        }
        assert!(!handle.hover(99));
        rig.hooks.dispatch_json("lifecycle.world_leave", &mut json(r#"{"area_id":1}"#));
        assert!(handle.hover(99));
    }

    #[test]
    fn metadata_names_the_package() {
        let meta = CombatTelemetryPlugin::default().metadata();
        assert_eq!(meta.id.as_str(), MOD_ID);
    }
}
