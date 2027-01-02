//! Zero-dependency `no_std` + `alloc` binary WebAssembly mod SDK generated from `d2-proto`.
//!
//! Uses the mandatory canonical little-endian binary ABI (`MOD_BIN_ABI_VERSION = 1`) for all
//! packet hooks, packet injections, world-unit queries, and automap overlays (zero JSON).
//!
//! Use [`export_wasm_mod!`] in your `cdylib` crate to expose the required `d2r_mod_*`
//! Core Wasm ABI functions and wire them automatically into [`ModApp`] / [`PacketRouter`].

#![no_std]

extern crate alloc;

pub mod abi;
pub mod binary;
pub mod clanker;
pub mod hotkeys;
pub mod hud;
pub mod jsonscan;
pub mod packets;
pub mod panel;
pub mod relay;
pub mod sdk;
mod swar;
pub mod telemetry;
pub mod tsv;

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

pub use abi::{
    CAP_DEBUG, CAP_HUD, CAP_INPUT, CAP_PANEL, CAP_TELEMETRY, CAP_WORLD_READ, HOST_INFO_ABI,
    HOST_INFO_LEN, HostInfo, MAX_MOD_FILE_BYTES, READ_MOD_FILE_BUFFER_TOO_SMALL,
    READ_MOD_FILE_INVALID_MEMORY, READ_MOD_FILE_NOT_FOUND, READ_MOD_FILE_REJECTED_PATH,
    READ_MOD_FILE_TOO_LARGE, SIDE_CLIENT, SIDE_SERVER, host_call_service, host_info,
    host_read_mod_file,
    HookPhase, LogLevel, MAX_MOD_MESSAGE_PAYLOAD, MAX_MOD_PACKET_BIN, MOD_HANDSHAKE_OPCODE,
    MOD_MANIFEST_OPCODE, MOD_MESSAGE_OPCODE, MOD_REJECT_OPCODE, ModNetTarget, PacketDirection,
    PacketVerdictCode, UnitRarity, WorldUnit, WorldUnitSnapshot, d2r_host, host_deregister_hook,
    host_dispatch_hook, host_get_mod_channel_id, host_land_corpse, host_log,
    host_query_monsters_and_corpses, host_read_asset, host_register_hook, host_send_mod_message,
    host_send_packet, host_set_corpse_airborne, host_set_packet_output, host_subscribe_packet,
    host_world_command,
};
pub use binary::{
    BinReader, BinWriter, DIR_C2S, DIR_S2C, MOD_BIN_ABI_VERSION, WORLD_UNIT_FLAG_AIRBORNE,
    WORLD_UNIT_FLAG_ALIVE, WORLD_UNIT_FLAG_CORPSE, WORLD_UNIT_RECORD_LEN, decode_world_units,
    encode_world_units,
};
pub use packets::{
    CastAt, CastHand, CastOn, CastRepeat, DecodedAssignBits, DecodedEar, DecodedItem,
    DecodedItemPosition, DecodedItemStat, DecodedNormalData, DecodedQualityData, DecodedSentStat,
    DecodedStateStat, DecodedUniqueInfo, DecodedUnitState, NpcMenuEntry, PacketCodec, Position,
    SkillLevel, UnitPosition, automap, c2s, c2s_opcode, s2c, s2c_opcode,
};
pub use hud::{JsonCodec, UI_ABI_VERSION, UiAbiCodec};
pub use relay::{RELAY_VERSION, RelayEnvelope};
pub use sdk::{ModApp, PacketContext, PacketRouter, PacketVerdict};

struct AppCell {
    locked: AtomicBool,
    value: UnsafeCell<Option<ModApp>>,
}

// SAFETY: Core Wasm (`wasm32-unknown-unknown`) is single-threaded, and host unit tests serialize
// access through `locked` via `compare_exchange`.
unsafe impl Sync for AppCell {}

impl AppCell {
    const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(None),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Option<ModApp>) -> R) -> R {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        // SAFETY: `locked` guarantees exclusive mutable access to `self.value`.
        let out = unsafe { f(&mut *self.value.get()) };
        self.locked.store(false, Ordering::Release);
        out
    }
}

static ACTIVE_APP: AppCell = AppCell::new();

/// Decodes a NUL-terminated or fixed D2GS UTF-8 byte array (`&[u8]`) into a `String`.
pub fn decode_utf8_nul(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

/// Logs an informational message through `d2r_host.log`.
pub fn log_info(message: &str) {
    host_log(LogLevel::Info, message);
}

/// Logs a warning message through `d2r_host.log`.
pub fn log_warn(message: &str) {
    host_log(LogLevel::Warn, message);
}

/// Logs an error message through `d2r_host.log`.
pub fn log_error(message: &str) {
    host_log(LogLevel::Error, message);
}

/// Logs a debug message through `d2r_host.log`.
pub fn log_debug(message: &str) {
    host_log(LogLevel::Debug, message);
}

/// Returns this mod's dynamically assigned non-zero `u16` channel ID, if assigned.
pub fn mod_channel_id() -> Option<u16> {
    host_get_mod_channel_id()
}

/// Sends an outbound `0xEC` mod-channel message (`channel_id = 0` uses this mod's assigned channel).
pub fn send_mod_message(target: ModNetTarget, payload: &[u8], channel_id: u16) -> i32 {
    host_send_mod_message(target, channel_id, payload)
}

/// Injects any typed C2S or S2C packet through `d2r_host.send_packet` using canonical binary ABI v1.
pub fn send_packet<P: PacketCodec>(target: ModNetTarget, packet: &P) -> i32 {
    match packet.to_bin() {
        Ok(bytes) => host_send_packet(target, P::OPCODE, &bytes),
        Err(_) => -1,
    }
}

/// Convenience helper for sending a C2S `0x15` chat packet from UTF-8 `&str`.
pub fn send_chat_text(target: ModNetTarget, message: &str, chat_type: u8, recipient: &str) -> i32 {
    send_packet(
        target,
        &c2s::Chat {
            chat_type,
            language: 0,
            message: message.as_bytes().to_vec(),
            target: recipient.as_bytes().to_vec(),
            extra: Vec::new(),
        },
    )
}

/// Convenience helper for sending an S2C `0x26` chat packet from UTF-8 `&str`.
pub fn send_server_chat_text(
    target: ModNetTarget,
    sender_name: &str,
    message: &str,
    chat_type: u8,
    message_color: u8,
    name_color: u8,
) -> i32 {
    send_packet(
        target,
        &s2c::Chat {
            chat_type,
            language: 0,
            unit_type: 0,
            unit_id: 0,
            message_color,
            name_color,
            name: sender_name.as_bytes().to_vec(),
            message: message.as_bytes().to_vec(),
        },
    )
}

/// Queries all live monsters and corpses in the authoritative world on-demand (24-byte LE records).
pub fn query_monsters_and_corpses() -> Result<Vec<WorldUnitSnapshot>, String> {
    host_query_monsters_and_corpses()
}

/// Queues one game command, a UTF-8 JSON object with `op`, for the player whose message is being handled.
///
/// Call it inside an [`ModApp::on_net_message`] callback and read the result in
/// [`ModApp::on_world_reply`]. See [`host_world_command`] for the permission and the return codes.
pub fn world_command(player_id: u32, request_id: u32, command: &[u8]) -> i32 {
    host_world_command(player_id, request_id, command)
}

/// Sets or clears the authoritative airborne state on a dead monster corpse.
pub fn set_corpse_airborne(unit_id: u32, airborne: bool) -> Result<bool, i32> {
    host_set_corpse_airborne(unit_id, airborne)
}

/// Lands an airborne corpse at the nearest walkable tile near `(target_x, target_y)`.
pub fn land_corpse(unit_id: u32, target_x: i32, target_y: i32) -> Result<(i32, i32), i64> {
    host_land_corpse(unit_id, target_x, target_y)
}

/// Runtime entry helpers called by the [`export_wasm_mod!`] macro.
pub mod __runtime {
    use super::*;

    pub fn alloc(len: i32) -> i32 {
        if len <= 0 {
            return 0;
        }
        let mut buf = Vec::<u8>::with_capacity(len as usize);
        let ptr = buf.as_mut_ptr();
        core::mem::forget(buf);
        ptr as i32
    }

    pub fn dealloc(ptr: i32, len: i32) {
        if ptr <= 0 || len <= 0 {
            return;
        }
        unsafe {
            let _ = Vec::from_raw_parts(ptr as *mut u8, 0, len as usize);
        }
    }

    pub fn init(setup: fn(&mut ModApp)) {
        let mut app = ModApp::new();
        setup(&mut app);
        ACTIVE_APP.with(|slot| {
            *slot = Some(app);
        });
    }

    pub fn shutdown(teardown: Option<fn(&mut ModApp)>) {
        ACTIVE_APP.with(|slot| {
            if let Some(mut app) = slot.take()
                && let Some(cb) = teardown
            {
                cb(&mut app);
            }
        });
    }

    pub fn on_packet(dir: i32, opcode: u32, peer_id: u32, bin_ptr: i32, bin_len: i32) -> i32 {
        let Some(direction) = PacketDirection::from_abi(dir) else {
            return PacketVerdictCode::Allow as i32;
        };
        let Ok(op) = u8::try_from(opcode) else {
            return PacketVerdictCode::Allow as i32;
        };
        let bytes = if bin_ptr > 0 && bin_len > 0 {
            unsafe { core::slice::from_raw_parts(bin_ptr as *const u8, bin_len as usize) }
        } else {
            &[]
        };
        ACTIVE_APP.with(|slot| {
            if let Some(app) = slot.as_mut() {
                app.dispatch_packet(direction, op, peer_id, bytes)
            } else {
                PacketVerdictCode::Allow as i32
            }
        })
    }

    pub fn on_net_message(
        sender_id: u32,
        channel_id: u32,
        payload_ptr: i32,
        payload_len: i32,
    ) -> i32 {
        let Ok(ch) = u16::try_from(channel_id) else {
            return -1;
        };
        let payload = if payload_ptr > 0 && payload_len > 0 {
            unsafe { core::slice::from_raw_parts(payload_ptr as *const u8, payload_len as usize) }
        } else {
            &[]
        };
        ACTIVE_APP.with(|slot| {
            if let Some(app) = slot.as_mut() {
                app.dispatch_net_message(sender_id, ch, payload)
            } else {
                0
            }
        })
    }

    pub fn on_world_reply(
        player_id: u32,
        request_id: u32,
        payload_ptr: i32,
        payload_len: i32,
    ) -> i32 {
        let payload = if payload_ptr > 0 && payload_len > 0 {
            unsafe { core::slice::from_raw_parts(payload_ptr as *const u8, payload_len as usize) }
        } else {
            &[]
        };
        ACTIVE_APP.with(|slot| {
            if let Some(app) = slot.as_mut() {
                app.dispatch_world_reply(player_id, request_id, payload)
            } else {
                0
            }
        })
    }
}

/// Generates all required Core Wasm ABI exports (`d2r_mod_alloc`, `d2r_mod_dealloc`,
/// `d2r_mod_init`, `d2r_mod_shutdown`, `d2r_mod_on_packet`, `d2r_mod_on_net_message`,
/// `d2r_mod_on_world_reply`) and binds them to your `fn init(app: &mut ModApp)` entrypoint.
#[macro_export]
macro_rules! export_wasm_mod {
    ($init:path) => {
        $crate::export_wasm_mod!(@impl $init, None);
    };
    ($init:path, $shutdown:path) => {
        $crate::export_wasm_mod!(@impl $init, Some($shutdown));
    };
    (@impl $init:path, $shutdown:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_alloc(len: i32) -> i32 {
            $crate::__runtime::alloc(len)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_dealloc(ptr: i32, len: i32) {
            $crate::__runtime::dealloc(ptr, len)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_init() {
            $crate::__runtime::init($init)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_shutdown() {
            $crate::__runtime::shutdown($shutdown)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_on_packet(
            dir: i32,
            opcode: u32,
            peer_id: u32,
            bin_ptr: i32,
            bin_len: i32,
        ) -> i32 {
            $crate::__runtime::on_packet(dir, opcode, peer_id, bin_ptr, bin_len)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_on_net_message(
            sender_id: u32,
            channel_id: u32,
            payload_ptr: i32,
            payload_len: i32,
        ) -> i32 {
            $crate::__runtime::on_net_message(sender_id, channel_id, payload_ptr, payload_len)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_on_world_reply(
            player_id: u32,
            request_id: u32,
            payload_ptr: i32,
            payload_len: i32,
        ) -> i32 {
            $crate::__runtime::on_world_reply(player_id, request_id, payload_ptr, payload_len)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::borrow::ToOwned;
    use alloc::rc::Rc;
    use alloc::vec;
    use core::cell::RefCell;

    #[test]
    fn world_replies_reach_every_handler_with_player_and_request() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut app = ModApp::new();
        for _ in 0..2 {
            let seen = Rc::clone(&seen);
            app.on_world_reply(move |player, request, payload| {
                seen.borrow_mut().push((player, request, payload.to_vec()));
            });
        }
        assert_eq!(app.dispatch_world_reply(7, 42, br#"{"ok":true}"#), 0);
        let reply = (7, 42, br#"{"ok":true}"#.to_vec());
        assert_eq!(*seen.borrow(), vec![reply.clone(), reply]);
        // Without a game host the command is never accepted.
        assert_eq!(app.world_command(7, 42, br#"{"op":"heal"}"#), -5);
    }

    #[test]
    fn c2s_walk_and_s2c_unit_hit_match_exact_d2_proto_binary_bytes() {
        let walk = c2s::Walk { x: 1234, y: 5678 };
        let walk_bin = walk.to_bin().unwrap();
        assert_eq!(
            walk_bin,
            vec![
                1,
                0,
                0x01,
                (1234u16 & 0xFF) as u8,
                (1234u16 >> 8) as u8,
                (5678u16 & 0xFF) as u8,
                (5678u16 >> 8) as u8,
            ]
        );
        assert_eq!(c2s::Walk::from_bin(&walk_bin).unwrap(), walk);

        let hit = s2c::UnitHit {
            unit_type: 1,
            unit_id: 99,
            message: 0x06,
            hit_class: 1,
            life: 64,
        };
        let hit_bin = hit.to_bin().unwrap();
        assert_eq!(hit_bin, vec![1, 1, 0x0C, 1, 99, 0, 0, 0, 0x06, 1, 64]);
        assert_eq!(s2c::UnitHit::from_bin(&hit_bin).unwrap(), hit);
    }

    #[test]
    fn host_decoded_bitstream_packets_roundtrip_binary_abi_v1() {
        let item_pkt = s2c::ItemWorld {
            action: 0,
            component: 1,
            item_id: 4242,
            bits: vec![0xAA, 0xBB],
            decoded: Some(DecodedItem {
                id: 4242,
                action: 0,
                code: Some("cap".to_owned()),
                flags: 0x10 | 0x800,
                format: 101,
                mode: 3,
                position: DecodedItemPosition::Ground { x: 5100, y: 5200 },
                n_socketed: Some(0),
                ilvl: Some(85),
                quality: Some(4),
                gfx: None,
                auto_affix: None,
                quality_data: Some(DecodedQualityData::Magic {
                    prefix: Some(123),
                    suffix: Some(456),
                }),
                runeword: None,
                ear: None,
                personal_name: None,
                defense: Some(12),
                durability: Some(9),
                max_durability: Some(12),
                quantity: None,
                gold: None,
                quest_difficulty: None,
                sockets: Some(2),
                set_mask: None,
                stats: vec![DecodedItemStat {
                    id: 0,
                    param: 0,
                    value: 15,
                }],
                set_stats: Vec::new(),
                runeword_stats: Vec::new(),
            }),
        };
        let encoded_item = item_pkt.to_bin().unwrap();
        assert_eq!(s2c::ItemWorld::from_bin(&encoded_item).unwrap(), item_pkt);

        let npc_pkt = s2c::AssignNpc {
            unit_id: 700,
            class_id: 1,
            x: 5000,
            y: 5000,
            life: 128,
            bits: vec![1, 2, 3],
            decoded: Some(DecodedAssignBits {
                mode: 1,
                components: Some([7; 16]),
                unique: Some(DecodedUniqueInfo {
                    champion: false,
                    unique: true,
                    superunique: false,
                    minion: false,
                    ghostly: false,
                    superunique_id: None,
                    umods: vec![5, 17],
                    name_seed: 0x1234,
                    hireling_owner: None,
                }),
                stored_owner: None,
                stats: vec![DecodedSentStat {
                    stat: 67,
                    param: 0,
                    value: 25,
                }],
                padding_bits: 0,
            }),
        };
        let encoded_npc = npc_pkt.to_bin().unwrap();
        assert_eq!(s2c::AssignNpc::from_bin(&encoded_npc).unwrap(), npc_pkt);

        let set_state = s2c::SetState {
            unit_type: 0,
            unit_id: 7,
            state: 12,
            stats: vec![0xFF],
            decoded_stats: Some(vec![DecodedStateStat {
                stat: 39,
                param: 0,
                value: -25,
            }]),
        };
        assert_eq!(
            s2c::SetState::from_bin(&set_state.to_bin().unwrap()).unwrap(),
            set_state
        );

        let add_state = s2c::AddState {
            unit_type: 1,
            unit_id: 99,
            stats: vec![0xFF],
            decoded_states: Some(vec![
                DecodedUnitState {
                    state: 12,
                    stats: Some(vec![DecodedStateStat {
                        stat: 39,
                        param: 0,
                        value: 10,
                    }]),
                },
                DecodedUnitState {
                    state: 31,
                    stats: None,
                },
            ]),
        };
        assert_eq!(
            s2c::AddState::from_bin(&add_state.to_bin().unwrap()).unwrap(),
            add_state
        );
    }

    #[test]
    fn world_units_and_automap_payloads_roundtrip_binary_abi_v1() {
        let units = vec![
            WorldUnitSnapshot {
                unit_id: 100,
                class_id: 5,
                x: 5120,
                y: 4890,
                hp: 0,
                alive: false,
                is_corpse: true,
                airborne: true,
                rarity: 2,
            },
            WorldUnitSnapshot {
                unit_id: 200,
                class_id: 19,
                x: -12,
                y: 34,
                hp: 750,
                alive: true,
                is_corpse: false,
                airborne: false,
                rarity: 0,
            },
        ];
        let encoded = encode_world_units(&units).unwrap();
        assert_eq!(encoded.len(), 3 + 2 * WORLD_UNIT_RECORD_LEN);
        assert_eq!(encoded[0], MOD_BIN_ABI_VERSION);
        assert_eq!(
            encoded[3 + 7],
            WORLD_UNIT_FLAG_CORPSE | WORLD_UNIT_FLAG_AIRBORNE
        );
        assert_eq!(decode_world_units(&encoded).unwrap(), units);

        let overlay = automap::AutomapOverlayPayload {
            level_id: 1,
            level_name: "Rogue Encampment".to_owned(),
            act: 1,
            hero_x: 100.5,
            hero_y: 200.25,
            monsters: vec![automap::AutomapMonster {
                id: 50,
                class_id: 156,
                world_x: 110.0,
                world_y: 210.0,
                rarity: automap::MonsterRarity::Boss,
                alive: true,
                name: "Andariel".to_owned(),
            }],
            exits: vec![automap::AutomapExit {
                target_level_id: 2,
                name: "Blood Moor".to_owned(),
                world_x: 300.0,
                world_y: 400.0,
            }],
            waypoints: Vec::new(),
            quest_goals: Vec::new(),
            reveal_map: true,
            crosses: vec![automap::OverlayCross {
                world_x: 110.0,
                world_y: 210.0,
                size_px: 8.0,
                rgba: [255, 0, 0, 255],
            }],
            arrows: vec![automap::OverlayArrow {
                from_x: 100.5,
                from_y: 200.25,
                to_x: 300.0,
                to_y: 400.0,
                rgba: [255, 215, 0, 255],
                label: Some("Blood Moor".to_owned()),
            }],
            polylines: Vec::new(),
            markers: Vec::new(),
        };
        let overlay_bin = overlay.to_bin().unwrap();
        assert_eq!(
            automap::AutomapOverlayPayload::from_bin(&overlay_bin).unwrap(),
            overlay
        );

        let path = automap::FindPathPayload {
            from_x: 1.0,
            from_y: 2.0,
            to_x: 10.0,
            to_y: 20.0,
            max_nodes: Some(4096),
            ok: true,
            points: vec![[1.0, 2.0], [5.0, 10.0], [10.0, 20.0]],
        };
        let path_bin = path.to_bin().unwrap();
        assert_eq!(automap::FindPathPayload::from_bin(&path_bin).unwrap(), path);
    }

    #[test]
    fn packet_router_dispatches_binary_modify_and_block() {
        let mut router = PacketRouter::new();
        router.on_walk(|_ctx, mut w| {
            w.x = w.x & !1;
            PacketVerdict::Modify(w)
        });
        router.on_s2c_unit_hit(|_ctx, hit| {
            if hit.life == 0 {
                PacketVerdict::Block
            } else {
                PacketVerdict::Allow
            }
        });
        let walk_bin = c2s::Walk { x: 101, y: 202 }.to_bin().unwrap();
        assert_eq!(
            router.dispatch_packet(PacketDirection::C2S, c2s_opcode::WALK, 1, &walk_bin),
            PacketVerdictCode::Modify as i32
        );
        let kill_bin = s2c::UnitHit {
            unit_type: 1,
            unit_id: 9,
            message: 0,
            hit_class: 0,
            life: 0,
        }
        .to_bin()
        .unwrap();
        assert_eq!(
            router.dispatch_packet(PacketDirection::S2C, s2c_opcode::UNIT_HIT, 1, &kill_bin),
            PacketVerdictCode::Block as i32
        );
    }
}
