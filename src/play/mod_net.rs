//! Session-scoped bidirectional `ModMessage` (`0xEC`) channel router for the live client.
//!
//! Binds the server-assigned [`ModChannelMap`] from `0xE9` (`ModManifest`) to a single live
//! game session, exposes a [`ModNetSender`] implementation to Tier 2 Wasm and Tier 3 Rust mods
//! via [`d2_mod::ModManager`], drains outbound C2S `0xEC` frames for the game session loop,
//! and tears down cleanly on disconnect so stale channel IDs never leak across games.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, OnceLock};

use d2_gs::d2gs::CLIENT_NEVER_SEND;
use d2_gs::d2r::{MAX_MOD_MESSAGE_PAYLOAD, ModManifest};
use d2_gs::mod_packets;
use d2_mod::{
    MAX_MOD_PACKET_BIN, ModChannelMap, ModManager, ModNetSender, ModNetTarget, ModResult,
    OutboundModMessage, OutboundPacketInjection,
};

use crate::wire::mod_protocol::{
    build_channel_map, decode_inbound_mod_message, dispatch_inbound_mod_message,
    encode_outbound_mod_message,
};

/// Upper bound on queued outbound C2S mod messages waiting for the session loop to drain.
pub const MAX_OUTBOUND_QUEUE: usize = 256;

/// Upper bound on queued outbound injected C2S packets waiting for the session loop to drain.
pub const MAX_OUTBOUND_PACKET_QUEUE: usize = 256;

struct ActiveModSession {
    channels: ModChannelMap,
    outbound: VecDeque<OutboundModMessage>,
    outbound_packets: VecDeque<OutboundPacketInjection>,
}

/// Client-side [`ModNetSender`] backed by an active-session [`ModChannelMap`] and bounded
/// outbound C2S queue.
///
/// Installed once on [`ModManager`] and dynamically attached/detached per game session via
/// [`ModNetSessionGuard`] so both startup-enabled plugins (including Wasm modules whose
/// `WasmHostState` captures the sender during `on_enable`) and live inbound handlers always
/// observe the exact current session state.
#[derive(Default)]
pub struct ClientModNetSender {
    state: Mutex<Option<ActiveModSession>>,
}

impl ClientModNetSender {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(None),
        }
    }

    /// Attaches a fresh negotiated session channel map, discarding any stale state.
    pub fn attach(&self, channels: ModChannelMap) {
        let mut slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(ActiveModSession {
            channels,
            outbound: VecDeque::new(),
            outbound_packets: VecDeque::new(),
        });
    }

    /// Clears the active channel map and discards any unsent outbound frames.
    pub fn detach(&self) {
        let mut slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *slot = None;
    }

    /// Returns `true` while a negotiated mod session is attached.
    pub fn is_attached(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Resolves a server-assigned `channel_id` to its `mod_id` in the active session.
    pub fn mod_for_channel(&self, channel_id: u16) -> Option<String> {
        let slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref()
            .and_then(|active| active.channels.mod_for_channel(channel_id))
            .map(str::to_owned)
    }

    /// Returns a cloned snapshot of the active session's [`ModChannelMap`], if connected.
    pub fn channel_map_snapshot(&self) -> Option<ModChannelMap> {
        let slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().map(|active| active.channels.clone())
    }

    /// Drains all currently queued outbound C2S mod messages in FIFO order.
    pub fn drain_outbound(&self) -> Vec<OutboundModMessage> {
        let mut slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = slot.as_mut() else {
            return Vec::new();
        };
        active.outbound.drain(..).collect()
    }

    /// Drains all currently queued outbound injected C2S packets in FIFO order.
    pub fn drain_outbound_packets(&self) -> Vec<OutboundPacketInjection> {
        let mut slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = slot.as_mut() else {
            return Vec::new();
        };
        active.outbound_packets.drain(..).collect()
    }

    /// Drains all queued outbound messages and encodes each into a validated `0xEC` wire frame.
    pub fn drain_encoded_frames(&self) -> Vec<io::Result<(u16, Vec<u8>)>> {
        self.drain_outbound()
            .into_iter()
            .map(|msg| {
                let frame = encode_outbound_mod_message(msg.channel_id, &msg.payload)?;
                Ok((msg.channel_id, frame))
            })
            .collect()
    }

    /// Drains queued outbound messages, encodes each `0xEC` frame, and forwards
    /// `(channel_id, payload, encoded_frame)` to `send`. Returns the number of sent frames.
    pub fn drain_into(
        &self,
        mut send: impl FnMut(u16, &[u8], &[u8]) -> io::Result<()>,
    ) -> io::Result<usize> {
        let messages = self.drain_outbound();
        let mut sent = 0;
        for msg in messages {
            let frame = encode_outbound_mod_message(msg.channel_id, &msg.payload)?;
            send(msg.channel_id, &msg.payload, &frame)?;
            sent += 1;
        }
        Ok(sent)
    }

    /// Dispatches a decoded inbound S2C `(channel_id, payload)` against `manager` using
    /// this sender's currently attached [`ModChannelMap`].
    pub fn dispatch_s2c_on(
        &self,
        manager: &mut ModManager,
        channel_id: u16,
        payload: &[u8],
    ) -> Result<Option<String>, String> {
        let Some(channels) = self.channel_map_snapshot() else {
            return Ok(None);
        };
        dispatch_inbound_mod_message(manager, &channels, channel_id, payload)
    }

    /// Decodes a raw S2C `0xEC` wire frame and dispatches it against `manager`.
    pub fn dispatch_s2c_frame_on(
        &self,
        manager: &mut ModManager,
        raw: &[u8],
    ) -> Result<Option<String>, String> {
        let (channel_id, payload) = decode_inbound_mod_message(raw)
            .map_err(|err| format!("failed to decode 0xEC ModMessage: {err}"))?;
        self.dispatch_s2c_on(manager, channel_id, &payload)
    }
}

impl ModNetSender for ClientModNetSender {
    fn send_mod_message(
        &self,
        target: ModNetTarget,
        channel_id: u16,
        payload: &[u8],
    ) -> Result<(), String> {
        if target != ModNetTarget::Server {
            return Err(format!(
                "client mods may only send ModMessage to ModNetTarget::Server (got {target:?})"
            ));
        }
        if channel_id == 0 {
            return Err("mod message channel_id must be non-zero".to_owned());
        }
        if payload.len() > MAX_MOD_MESSAGE_PAYLOAD {
            return Err(format!(
                "mod message payload ({} bytes) exceeds limit ({MAX_MOD_MESSAGE_PAYLOAD})",
                payload.len()
            ));
        }
        let mut slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = slot.as_mut() else {
            return Err("no active D2R mod network session".to_owned());
        };
        if active.channels.mod_for_channel(channel_id).is_none() {
            return Err(format!(
                "channel_id {channel_id} is not assigned in the active session ModManifest"
            ));
        }
        if active.outbound.len() >= MAX_OUTBOUND_QUEUE {
            return Err(format!(
                "outbound mod message queue full (limit {MAX_OUTBOUND_QUEUE})"
            ));
        }
        active.outbound.push_back(OutboundModMessage {
            target,
            channel_id,
            payload: payload.to_vec(),
        });
        Ok(())
    }

    fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
        let slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref()
            .and_then(|active| active.channels.channel_for(mod_id))
    }

    fn send_packet(
        &self,
        target: ModNetTarget,
        opcode: u8,
        packet_bin: &[u8],
    ) -> Result<(), String> {
        if target != ModNetTarget::Server {
            return Err(format!(
                "client mods may only inject packets to ModNetTarget::Server (got {target:?})"
            ));
        }
        if packet_bin.len() > MAX_MOD_PACKET_BIN {
            return Err(format!(
                "injected packet binary ({} bytes) exceeds limit ({MAX_MOD_PACKET_BIN})",
                packet_bin.len()
            ));
        }
        let (decoded_op, _) = mod_packets::encode_c2s_bytes_from_bin(packet_bin)?;
        if decoded_op != opcode {
            return Err(format!(
                "injected packet opcode mismatch: header 0x{opcode:02X}, payload 0x{decoded_op:02X}"
            ));
        }
        if CLIENT_NEVER_SEND.contains(&decoded_op) {
            return Err(format!(
                "injected C2S opcode 0x{decoded_op:02X} is forbidden on the client"
            ));
        }
        let mut slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = slot.as_mut() else {
            return Err("no active client game session for send_packet".to_owned());
        };
        if active.outbound_packets.len() >= MAX_OUTBOUND_PACKET_QUEUE {
            return Err(format!(
                "outbound injected packet queue full (limit {MAX_OUTBOUND_PACKET_QUEUE})"
            ));
        }
        active.outbound_packets.push_back(OutboundPacketInjection {
            target,
            opcode,
            packet_bin: packet_bin.to_vec(),
        });
        Ok(())
    }
}

static GLOBAL_MOD_NET_SENDER: OnceLock<Arc<ClientModNetSender>> = OnceLock::new();

/// Process-wide client [`ClientModNetSender`] shared between [`d2_mod::ModManager`] and
/// the active live game session.
pub fn global_sender() -> Arc<ClientModNetSender> {
    Arc::clone(GLOBAL_MOD_NET_SENDER.get_or_init(|| Arc::new(ClientModNetSender::new())))
}

/// RAII guard binding one negotiated game session's [`ModChannelMap`] to a [`ClientModNetSender`].
///
/// Automatically clears the channel map and outbound queue on drop (normal leave, disconnect,
/// error, or unwind) so stale session channel IDs never leak into a later game.
pub struct ModNetSessionGuard {
    sender: Arc<ClientModNetSender>,
    global: bool,
}

impl ModNetSessionGuard {
    /// Activates `channels` on the process-wide client mod network bridge and ensures the
    /// sender, world bridge, and 256-bit packet masks are registered on the active [`ModManager`].
    pub fn activate(channels: ModChannelMap) -> Self {
        let sender = global_sender();
        crate::mods::install_net_sender(Arc::clone(&sender) as Arc<dyn ModNetSender>);
        crate::mods::install_world_bridge(
            crate::play::mod_packets_bridge::global_world_bridge()
                as Arc<dyn d2_mod::ModWorldBridge>,
        );
        crate::mods::sync_packet_masks();
        // What was asked for before this connection belongs to no game, so it gets a number of its own first.
        crate::mods::devtools::link::link().began();
        sender.attach(channels);
        Self {
            sender,
            global: true,
        }
    }

    /// Builds a [`ModChannelMap`] from a server `0xE9` [`ModManifest`] and activates it on
    /// the process-wide client mod network bridge.
    pub fn activate_manifest(manifest: &ModManifest) -> ModResult<Self> {
        let channels = build_channel_map(manifest)?;
        Ok(Self::activate(channels))
    }

    /// Creates an isolated guard bound to a dedicated [`ClientModNetSender`] and [`ModManager`]
    /// without touching global process state (for tests).
    pub fn activate_isolated(
        manager: &mut ModManager,
        channels: ModChannelMap,
    ) -> (Self, Arc<ClientModNetSender>) {
        let sender = Arc::new(ClientModNetSender::new());
        manager.set_net_sender(Arc::clone(&sender) as Arc<dyn ModNetSender>);
        sender.attach(channels);
        (
            Self {
                sender: Arc::clone(&sender),
                global: false,
            },
            sender,
        )
    }

    pub fn sender(&self) -> &Arc<ClientModNetSender> {
        &self.sender
    }
}

impl Drop for ModNetSessionGuard {
    fn drop(&mut self) {
        self.sender.detach();
        if self.global {
            crate::play::mod_packets_bridge::clear_session_bridge_state();
            crate::mods::devtools::link::link().ended();
        }
    }
}

/// Dispatches a decoded S2C `0xEC` `(channel_id, payload)` on the process-wide [`ModManager`]
/// using the currently active session's [`ModChannelMap`].
pub fn dispatch_s2c_message(channel_id: u16, payload: &[u8]) {
    let sender = global_sender();
    let Some(mod_id) = sender.mod_for_channel(channel_id) else {
        return;
    };
    if let Some(Err(err)) =
        crate::mods::with_manager(|manager| manager.dispatch_net_message(&mod_id, 0, channel_id, payload))
    {
        eprintln!("d2r-client mod-net: mod '{mod_id}' failed handling S2C channel {channel_id}: {err}");
    }
}

/// Drains all queued outbound C2S `0xEC` messages from the process-wide bridge in FIFO order.
pub fn drain_outbound_messages() -> Vec<OutboundModMessage> {
    global_sender().drain_outbound()
}

/// Drains all queued outbound C2S `0xEC` messages from the process-wide bridge as encoded frames.
pub fn drain_outbound_frames() -> Vec<io::Result<(u16, Vec<u8>)>> {
    global_sender().drain_encoded_frames()
}

/// Drains all queued outbound injected C2S packets from the process-wide bridge in FIFO order.
pub fn drain_outbound_packet_injections() -> Vec<OutboundPacketInjection> {
    global_sender().drain_outbound_packets()
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2r::{Event, ModManifestEntry, decode_mod_message};
    use d2_mod::{HookRegistry, ModContext, ModPlugin, PluginMetadata};

    struct EchoModPlugin {
        id: String,
        received: Arc<Mutex<Vec<(u32, u16, Vec<u8>)>>>,
        reply_prefix: Vec<u8>,
    }

    impl ModPlugin for EchoModPlugin {
        fn metadata(&self) -> PluginMetadata {
            PluginMetadata::new(self.id.as_str(), "Echo Mod", "1.0.0")
        }

        fn on_enable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
            Ok(())
        }

        fn on_net_message(
            &mut self,
            ctx: &mut ModContext,
            sender_id: u32,
            channel_id: u16,
            payload: &[u8],
        ) -> ModResult<()> {
            self.received
                .lock()
                .unwrap()
                .push((sender_id, channel_id, payload.to_vec()));
            assert_eq!(ctx.channel_id(), Some(channel_id));
            let mut reply = self.reply_prefix.clone();
            reply.extend_from_slice(payload);
            ctx.send_mod_message(ModNetTarget::Server, &reply)
        }
    }

    #[test]
    fn session_guard_binds_manifest_and_tears_down_cleanly_on_disconnect() {
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let manifest = ModManifest {
            mods: vec![
                ModManifestEntry {
                    channel_id: 3,
                    mod_id: "echo-mod".into(),
                    min_version: "1.0.0".into(),
                    required: true,
                },
                ModManifestEntry {
                    channel_id: 11,
                    mod_id: "loot-sync".into(),
                    min_version: "0.5.0".into(),
                    required: false,
                },
            ],
        };
        let channels = build_channel_map(&manifest).unwrap();
        let (guard, sender) = ModNetSessionGuard::activate_isolated(&mut manager, channels);

        assert!(sender.is_attached());
        assert_eq!(sender.channel_for_mod("echo-mod"), Some(3));
        assert_eq!(sender.channel_for_mod("loot-sync"), Some(11));
        assert_eq!(sender.mod_for_channel(3).as_deref(), Some("echo-mod"));
        assert_eq!(sender.mod_for_channel(99), None);

        // Queue one message before disconnect to verify teardown discards stale outbound frames too.
        sender
            .send_mod_message(ModNetTarget::Server, 3, b"stale")
            .unwrap();

        drop(guard);

        assert!(!sender.is_attached());
        assert_eq!(sender.channel_for_mod("echo-mod"), None);
        assert_eq!(sender.mod_for_channel(3), None);
        assert!(sender.drain_outbound().is_empty());
        assert!(
            sender
                .send_mod_message(ModNetTarget::Server, 3, b"after-disconnect")
                .is_err()
        );
    }

    #[test]
    fn bidirectional_s2c_dispatch_and_c2s_outbound_framing_roundtrip() {
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let received = Arc::new(Mutex::new(Vec::new()));
        manager
            .register_plugin(Box::new(EchoModPlugin {
                id: "echo-mod".into(),
                received: Arc::clone(&received),
                reply_prefix: b"ack:".to_vec(),
            }))
            .unwrap();
        manager.enable_mod("echo-mod").unwrap();

        let mut channels = ModChannelMap::new();
        channels.insert_exact(17, "echo-mod").unwrap();
        let (_guard, sender) = ModNetSessionGuard::activate_isolated(&mut manager, channels);

        // Server sends S2C 0xEC frame on channel 17.
        let s2c_frame = Event::ModMessage {
            channel_id: 17,
            payload: b"hello-mod".to_vec(),
        }
        .encode()
        .unwrap();

        let routed = sender
            .dispatch_s2c_frame_on(&mut manager, &s2c_frame)
            .unwrap();
        assert_eq!(routed.as_deref(), Some("echo-mod"));
        assert_eq!(
            *received.lock().unwrap(),
            vec![(0, 17, b"hello-mod".to_vec())]
        );

        // Plugin replied C2S via ctx.send_mod_message; drain and verify encoded 0xEC wire frame.
        let mut sent_frames = Vec::new();
        let count = sender
            .drain_into(|ch, payload, frame| {
                sent_frames.push((ch, payload.to_vec(), frame.to_vec()));
                Ok(())
            })
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(sent_frames[0].0, 17);
        assert_eq!(sent_frames[0].1, b"ack:hello-mod");
        assert_eq!(
            decode_mod_message(&sent_frames[0].2).unwrap(),
            (17, b"ack:hello-mod".to_vec())
        );

        // Queue is empty after drain.
        assert!(sender.drain_outbound().is_empty());
    }

    #[test]
    fn outbound_sender_enforces_channel_target_and_payload_size_limits() {
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let mut channels = ModChannelMap::new();
        channels.insert_exact(4, "valid-mod").unwrap();
        let (_guard, sender) = ModNetSessionGuard::activate_isolated(&mut manager, channels);

        // Channel 0 is forbidden.
        assert!(
            sender
                .send_mod_message(ModNetTarget::Server, 0, b"bad")
                .is_err()
        );
        // Unassigned channel is forbidden.
        assert!(
            sender
                .send_mod_message(ModNetTarget::Server, 5, b"bad")
                .is_err()
        );
        // Client mods cannot target Player or Broadcast directly.
        assert!(
            sender
                .send_mod_message(ModNetTarget::Player(1), 4, b"bad")
                .is_err()
        );
        assert!(
            sender
                .send_mod_message(ModNetTarget::Broadcast, 4, b"bad")
                .is_err()
        );
        // Oversized payload (> 16 KiB) is rejected before queueing.
        let oversized = vec![0x5Au8; MAX_MOD_MESSAGE_PAYLOAD + 1];
        assert!(
            sender
                .send_mod_message(ModNetTarget::Server, 4, &oversized)
                .is_err()
        );
        assert!(sender.drain_outbound().is_empty());

        // Exact maximum payload (16 KiB) is accepted and encodes cleanly.
        let max_payload = vec![0xA5u8; MAX_MOD_MESSAGE_PAYLOAD];
        sender
            .send_mod_message(ModNetTarget::Server, 4, &max_payload)
            .unwrap();
        let frames = sender.drain_encoded_frames();
        assert_eq!(frames.len(), 1);
        let (ch, wire) = frames[0].as_ref().unwrap();
        assert_eq!(*ch, 4);
        assert_eq!(decode_mod_message(wire).unwrap(), (4, max_payload));
    }

    #[test]
    fn send_packet_validates_c2s_bin_queues_fifo_and_clears_on_disconnect() {
        use d2_gs::d2gs::Position;
        use d2_gs::d2gs_messages::ClientMessage;
        use d2_gs::movement::MoveCommand;

        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let (guard, sender) =
            ModNetSessionGuard::activate_isolated(&mut manager, ModChannelMap::new());

        let walk_msg = ClientMessage::Move(MoveCommand::Walk(Position { x: 5100, y: 5020 }));
        let (walk_op, walk_bin) = mod_packets::decode_c2s_frame_to_bin(&walk_msg.encode()).unwrap();
        assert_eq!(walk_op, 0x01);
        assert_eq!(
            walk_bin,
            vec![
                mod_packets::MOD_BIN_ABI_VERSION,
                mod_packets::DIR_C2S,
                0x01,
                (5100u16 & 0xFF) as u8,
                (5100u16 >> 8) as u8,
                (5020u16 & 0xFF) as u8,
                (5020u16 >> 8) as u8,
            ]
        );

        // Target other than Server is rejected.
        assert!(
            sender
                .send_packet(ModNetTarget::Broadcast, 0x01, &walk_bin)
                .is_err()
        );
        // Header opcode mismatch is rejected.
        assert!(
            sender
                .send_packet(ModNetTarget::Server, 0x03, &walk_bin)
                .is_err()
        );
        // Invalid ABI version is rejected.
        let mut bad_abi = walk_bin.clone();
        bad_abi[0] = 99;
        assert!(
            sender
                .send_packet(ModNetTarget::Server, 0x01, &bad_abi)
                .is_err()
        );
        // Valid C2S Walk (0x01) queues cleanly and drains FIFO.
        sender
            .send_packet(ModNetTarget::Server, 0x01, &walk_bin)
            .unwrap();
        let drained = sender.drain_outbound_packets();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].opcode, 0x01);
        assert_eq!(drained[0].target, ModNetTarget::Server);
        assert_eq!(drained[0].packet_bin, walk_bin);
        let (rt_op, rt_wire) =
            mod_packets::encode_c2s_bytes_from_bin(&drained[0].packet_bin).unwrap();
        assert_eq!(rt_op, 0x01);
        assert_eq!(ClientMessage::decode(&rt_wire).unwrap(), walk_msg);

        // Disconnecting clears queued packet injections and rejects later calls.
        sender
            .send_packet(ModNetTarget::Server, 0x01, &walk_bin)
            .unwrap();
        drop(guard);
        assert!(sender.drain_outbound_packets().is_empty());
        assert!(
            sender
                .send_packet(ModNetTarget::Server, 0x01, &walk_bin)
                .is_err()
        );
    }
}
