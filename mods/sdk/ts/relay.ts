// Typed relay envelope for plugins that run on both sides and tunnel their own messages over `0xEC`.
// Wire layout (little endian): `[version: u8 = 1][kind: u16 LE][len: u16 LE][payload: len bytes]`.

import {
  BinReader,
  BinWriter,
  D2RHostBridge,
  MAX_MOD_MESSAGE_PAYLOAD,
  ModNetTargetKind,
  uiInt,
} from "./abi";

/** Version byte of the relay envelope. */
export const RELAY_ENVELOPE_VERSION = 1 as const;
/** Bytes before the payload: version, `u16` kind and the `u16` length. */
export const RELAY_HEADER_LEN = 5 as const;
/** Largest payload that keeps a whole envelope inside one `0xEC` frame. */
export const MAX_RELAY_PAYLOAD = MAX_MOD_MESSAGE_PAYLOAD - RELAY_HEADER_LEN;

/** One relayed message: an application-defined `kind` plus opaque payload bytes. */
export interface RelayEnvelope {
  version: number;
  kind: number;
  payload: Uint8Array;
}

/** Build an envelope with the current version. */
export function relayEnvelope(kind: number, payload: Uint8Array = new Uint8Array(0)): RelayEnvelope {
  return { version: RELAY_ENVELOPE_VERSION, kind, payload };
}

/** Encode `[version][kind u16 LE][len u16 LE][payload]`, enforcing the version, `u16` kind and payload cap. */
export function encodeRelayEnvelope(envelope: RelayEnvelope): Uint8Array {
  if (envelope.version !== RELAY_ENVELOPE_VERSION) {
    throw new Error(`unsupported relay envelope version ${envelope.version} (expected ${RELAY_ENVELOPE_VERSION})`);
  }
  if (envelope.payload.length > MAX_RELAY_PAYLOAD) {
    throw new RangeError(`relay payload is ${envelope.payload.length} bytes (max ${MAX_RELAY_PAYLOAD})`);
  }
  const w = new BinWriter(RELAY_HEADER_LEN + envelope.payload.length);
  w.writeU8(envelope.version);
  w.writeU16(uiInt(envelope.kind, 0, 0xffff, "relay kind"));
  w.writeBytes(envelope.payload);
  return w.toBytes();
}

/** Decode an envelope, rejecting wrong versions, truncation, payloads over the cap, and trailing bytes. */
export function decodeRelayEnvelope(data: Uint8Array): RelayEnvelope {
  const r = new BinReader(data);
  const version = r.readU8();
  if (version !== RELAY_ENVELOPE_VERSION) {
    throw new Error(`unsupported relay envelope version ${version} (expected ${RELAY_ENVELOPE_VERSION})`);
  }
  const kind = r.readU16();
  const len = r.readU16();
  if (len > MAX_RELAY_PAYLOAD) {
    throw new RangeError(`relay payload is ${len} bytes (max ${MAX_RELAY_PAYLOAD})`);
  }
  const payload = r.readRaw(len).slice();
  r.finish();
  return { version, kind, payload };
}

/** Send `envelope` over `0xEC`; `channelId` `0` uses this mod's own channel. Returns `false` on a negative host code. */
export function sendRelay(
  host: Pick<D2RHostBridge, "sendModMessage">,
  targetKind: ModNetTargetKind,
  targetId: number,
  envelope: RelayEnvelope,
  channelId = 0,
): boolean {
  return host.sendModMessage(targetKind, targetId, channelId, encodeRelayEnvelope(envelope)) === 0;
}
