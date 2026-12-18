# D2R Mod Protocol (0xE9-0xEC)

Native D2R sessions negotiate active server mods and dynamically assign collision-free `u16`
channel IDs before the standard `0xAF` D2GS greeting. Mods **never hardcode global wire opcodes**.

## Handshake Sequence

Mod negotiation runs on the raw TCP stream immediately after D2RX profile negotiation whenever `1 << 9` (`0x0200`) (`CAP_MOD_PROTOCOL`) is active:

```text
Client                                         Server
  | <----- D2RX Profile HELLO (24 bytes) -------- |
  | ------ D2RX Profile SELECT (24 bytes) ------> |
  | <----- D2RX Profile RESULT (status=0) ------- |
  |
  | <----- 0xE9 ModManifest (channel_id map) ---- |  (only when CAP_MOD_PROTOCOL is set)
  | ------ 0xEA ModHandshake (installed mods) --> |
  | <----- 0xEB ModReject (status=0 accept) ----- |  (status=1 => structured issues + close)
  |
  | <===== 0xAF Standard D2GS Greeting =========> |
  | <===== 0xEC ModMessage (u16 channel_id) ====> |  (bidirectional in-game traffic)
```

## Protocol Limits & Bounds

Extracted from `d2-proto/crates/d2-gs/src/d2r_mods.rs`:

| Constant | Value | Description |
| --- | --- | --- |
| `MAX_MOD_MANIFEST_ENTRIES` | `256` | Maximum entries allowed in a mod manifest, handshake, or rejection list. |
| `MAX_MOD_STRING_LEN` | `128` | Maximum UTF-8 byte length for a `mod_id` or version string on the wire. |
| `MAX_REFUSAL_REASON_LEN` | `256` | Maximum UTF-8 byte length for a client refusal reason in `ModHandshake`. |
| `MAX_REJECT_MESSAGE_LEN` | `512` | Maximum UTF-8 byte length for a summary message in `ModReject`. |
| `MAX_MOD_MESSAGE_PAYLOAD` | `16,384` (`16 * 1024`) | Maximum payload bytes carried by a single `0xEC` ModMessage frame (16 KiB). |

## Wire Frame Layouts (`0xE9`-`0xEC`)

Parsed directly from `d2-proto/spec/d2gs/d2r_mod_*.toml` (little-endian):

### 0xE9 ModManifest (S2C)

Server-to-client active mod manifest sent during native D2R handshake (after D2RX profile negotiation and before the 0xAF greeting) when CAP_MOD_PROTOCOL is negotiated. Assigns each active server mod a session-scoped non-zero u16 channel_id (1..=65535).

**Top-level sequence**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `header` | `header` | `-` | - |
| `mods` | `mod_entry[header.count]` | `-` | - |

**Type `header`**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `opcode` | `u8 fixed (0xE9)` | `-` | - |
| `count` | `u16 LE` | `max=256` | - |

**Type `mod_entry`**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `channel_id` | `u16 LE` | `min=1` | - |
| `required` | `u8` | `max=1` | - |
| `mod_id_len` | `u8` | `min=1, max=128` | - |
| `mod_id` | `bytes[mod_id_len]` | `-` | - |
| `min_version_len` | `u8` | `min=1, max=128` | - |
| `min_version` | `bytes[min_version_len]` | `-` | - |

### 0xEA ModHandshake (C2S)

Client-to-server mod handshake response sent immediately after ModManifest (0xE9). Reports installed/enabled matching client mods and an optional client refusal reason.

**Top-level sequence**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `header` | `header` | `-` | - |
| `refusal_reason` | `bytes[header.refusal_reason_len]` | `-` | - |
| `mods` | `client_mod[header.count]` | `-` | - |

**Type `header`**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `opcode` | `u8 fixed (0xEA)` | `-` | - |
| `count` | `u16 LE` | `max=256` | - |
| `refusal_reason_len` | `u16 LE` | `max=256` | - |

**Type `client_mod`**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `mod_id_len` | `u8` | `min=1, max=128` | - |
| `mod_id` | `bytes[mod_id_len]` | `-` | - |
| `version_len` | `u8` | `min=1, max=128` | - |
| `version` | `bytes[version_len]` | `-` | - |

### 0xEB ModReject (S2C)

Server-to-client mod handshake outcome sent immediately after ModHandshake (0xEA). Status 0 indicates acceptance (issues empty) and is followed by the 0xAF greeting. Status 1 indicates rejection with structured missing/outdated mod issues, after which the server closes.

**Top-level sequence**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `header` | `header` | `-` | - |
| `message` | `bytes[header.message_len]` | `-` | - |
| `issues` | `mod_issue[header.count]` | `-` | - |

**Type `header`**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `opcode` | `u8 fixed (0xEB)` | `-` | - |
| `status` | `u8` | `max=1` | 0 = accepted, 1 = rejected |
| `count` | `u16 LE` | `max=256` | - |
| `message_len` | `u16 LE` | `max=512` | - |

**Type `mod_issue`**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `reason` | `u8` | `max=3` | 0 = missing, 1 = outdated, 2 = invalid_version, 3 = client_refused |
| `mod_id_len` | `u8` | `max=128` | - |
| `mod_id` | `bytes[mod_id_len]` | `-` | - |
| `min_version_len` | `u8` | `max=128` | - |
| `min_version` | `bytes[min_version_len]` | `-` | - |
| `client_version_len` | `u8` | `max=128` | - |
| `client_version` | `bytes[client_version_len]` | `-` | - |

### 0xEC ModMessage (Bidirectional)

Bidirectional mod-channel message for sessions with CAP_MOD_PROTOCOL. Routes opaque mod-defined payloads via the session-scoped u16 channel_id assigned in ModManifest (0xE9). Wire layout: [0xEC][channel_id: u16 LE][length: u16 LE][payload: [u8; length]], bounded to 16 KiB payload.

**Top-level sequence**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `header` | `header` | `-` | - |
| `payload` | `bytes[header.length]` | `-` | - |

**Type `header`**

| Field | Wire Type | Bounds | Notes |
| --- | --- | --- | --- |
| `opcode` | `u8 fixed (0xEC)` | `-` | - |
| `channel_id` | `u16 LE` | `min=1` | - |
| `length` | `u16 LE` | `max=16384` | - |

## SemVer Validation & `ModRejectReason`

The server compares each required mod's `min_version` against the client's reported `version`
using SemVer 2.0.0 precedence (`MAJOR.MINOR[.PATCH][-PRERELEASE][+BUILD]`; build metadata is
ignored, and pre-release tags sort below the release version).

| Code | Variant | Meaning |
| --- | --- | --- |
| `0` | `Missing` | Required server mod was not reported in the client's `0xEA` handshake. |
| `1` | `Outdated` | Installed client version is lower than the server's `min_version`. |
| `2` | `InvalidVersion` | Client reported a version string that failed SemVer parsing. |
| `3` | `ClientRefused` | Client populated `refusal_reason` to decline the server's manifest. |

## Dynamic `u16` `ModMessage` (`0xEC`) Channels

- During startup, `ModChannelMap` assigns each active server mod a deterministic non-zero `u16`
  channel ID (`1..=65535`).
- In Wasm or native Rust mods, passing **`channel_id = 0`** to `send_mod_message` automatically
  addresses your own mod's dynamically assigned session channel (or query it via
  `get_mod_channel_id()`).
- To carry multiple message kinds on one channel, prefix payloads with a 1-byte or 2-byte
  mod-local sub-opcode.

## Corpse Transport Walkthrough

> **Credits:** Inspired by **4Spartah**'s original
> [D2R Ragdoll Physics Mod](https://www.nexusmods.com/diablo2resurrected/mods/1402) on Nexus Mods (`Author: Idea by 4Spartah`).

Defined in `src/mods/ragdoll_physics.rs` (`CorpseTransportMessage`), `ragdoll-physics` syncs
thrown or vortex-swirled corpses with zero per-tick traffic using three compact little-endian
sub-opcodes over its dynamic `0xEC` channel:

| Sub-Opcode | Constant | Direction | Size | Wire Layout |
| --- | --- | --- | --- | --- |
| `0x01` | `SUBOP_CORPSE_AIRBORNE` | S2C | 8 bytes | `[0x01][unit_id: u32 LE][impulse_kind: u8][flight_ticks: u16 LE]` |
| `0x01` | `SUBOP_CORPSE_GRAB` | - | - | - |
| `0x02` | `SUBOP_CORPSE_LANDED` | S2C | 13 bytes | `[0x02][unit_id: u32 LE][x: i32 LE][y: i32 LE]` |
| `0x02` | `SUBOP_CORPSE_LAUNCH` | - | - | - |
| `0x03` | `SUBOP_REQUEST_CORPSE_TRANSPORT` | C2S | 15 bytes | `[0x03][unit_id: u32 LE][target_x: i32 LE][target_y: i32 LE][flight_ticks: u16 LE]` |
| `0x03` | `SUBOP_CORPSE_LAND` | - | - | - |
| `0x04` | `SUBOP_GRAB_RELEASE` | - | - | - |
| `0x04` | `SUBOP_REQUEST_CORPSE_TRANSPORT_F32` | - | - | - |

### `CorpseImpulseKind` Values (`0x01` Byte 5)

| Wire Value | Variant |
| --- | --- |
| `1` | `Whirlwind` |
| `2` | `Tornado` |
| `3` | `Blast` |

### Lifecycle Flow

1. **Launch (`0x01` `CorpseAirborne`)**: Server marks the corpse airborne via `set_corpse_airborne`
   and broadcasts `[0x01][unit_id][impulse_kind][flight_ticks]` on the `ragdoll-physics` channel.
   Clients suppress corpse hover/picking while `is_corpse_airborne(unit_id)` is `true`.
2. **Touch-Down (`0x02` `CorpseLanded`)**: Server resolves the nearest valid walkable tile via
   `land_corpse`, updates authoritative coordinates, and broadcasts `[0x02][unit_id][x][y]` once.
   Clients smoothly converge the ragdoll skeleton onto `(x, y)` and re-enable corpse targeting.
3. **Client Request (`0x03` `RequestCorpseTransport`)**: Client sends a validated transport request
   envelope `[0x03][unit_id][target_x][target_y][flight_ticks]` for server-authoritative resolution.
