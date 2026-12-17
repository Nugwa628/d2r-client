// Typed helpers for the `combat-telemetry` builtin (`d2_mod::net::builtin_wire::combat_telemetry`).
// Clients send `Subscribe` / `Hover` frames over `0xEC`; decoded server messages reach plugins as JSON hook payloads.

import { D2RHostBridge, ModNetTargetKind, MAX_MOD_MESSAGE_PAYLOAD } from "./abi";

/** Mod id of the stock builtin on both sides of the `0xEC` channel. */
export const COMBAT_TELEMETRY_MOD_ID = "combat-telemetry" as const;

/** Service id carrying a client `Subscribe` frame (`encodeTelemetrySubscribe`). */
export const SVC_COMBAT_TELEMETRY_SUBSCRIBE = "mod:combat-telemetry.subscribe" as const;
/** Service id carrying a client `Hover` frame (`encodeTelemetryHover`). */
export const SVC_COMBAT_TELEMETRY_HOVER = "mod:combat-telemetry.hover" as const;

/** Client hook dispatched for a decoded `BuffDiff` message. */
export const HOOK_COMBAT_TELEMETRY_BUFF_DIFF = "mod:combat-telemetry.buff_diff" as const;
/** Client hook dispatched for a decoded `BuffTimers` message. */
export const HOOK_COMBAT_TELEMETRY_BUFF_TIMERS = "mod:combat-telemetry.buff_timers" as const;
/** Client hook dispatched for every record of a decoded `Damage` message. */
export const HOOK_COMBAT_TELEMETRY_DAMAGE = "mod:combat-telemetry.damage" as const;
/** Client hook dispatched for a decoded `MonsterInfo` message. */
export const HOOK_COMBAT_TELEMETRY_MONSTER_INFO = "mod:combat-telemetry.monster_info" as const;

/** Wire opcode of the C2S `Subscribe` frame. */
export const TELEMETRY_SUB_SUBSCRIBE = 0x01 as const;
/** Wire opcode of the C2S `Hover` frame. */
export const TELEMETRY_SUB_HOVER = 0x02 as const;
/** Wire opcode of the S2C `BuffDiff` message. */
export const TELEMETRY_SUB_BUFF_DIFF = 0x10 as const;
/** Wire opcode of the S2C `Damage` message. */
export const TELEMETRY_SUB_DAMAGE = 0x11 as const;
/** Wire opcode of the S2C `MonsterInfo` message. */
export const TELEMETRY_SUB_MONSTER_INFO = 0x12 as const;
/** Wire opcode of the S2C `BuffTimers` message. */
export const TELEMETRY_SUB_BUFF_TIMERS = 0x13 as const;

/** Stream bit: buff diffs and timers. */
export const STREAM_BUFFS = 1 as const;
/** Stream bit: floating damage records. */
export const STREAM_DAMAGE = 2 as const;
/** Stream bit: monster display stats. */
export const STREAM_MONSTER = 4 as const;
/** Every stream bit. */
export const STREAM_ALL = 7 as const;

/** Largest payload of any server message. */
export const TELEMETRY_MAX_MESSAGE_BYTES = 224 as const;
/** A resistance at or above this many percent counts as an immunity. */
export const TELEMETRY_IMMUNE_AT = 100 as const;

/** Element order of damage fields, resist pairs and the `immune` mask bits. */
export const TELEMETRY_ELEMENTS = ["physical", "magic", "fire", "cold", "lightning", "poison"] as const;
export type TelemetryElement = (typeof TELEMETRY_ELEMENTS)[number];

/** One active state of a unit with its remaining lifetime. */
export interface StateTimer {
  /** `states.txt` row id. */
  state: number;
  /** Frames until the state expires; `0` = untimed. */
  remaining_frames: number;
}

/** Buff states that appeared and vanished on `unit` since the last diff. */
export interface BuffDiffEvent {
  unit: number;
  added: number[];
  removed: number[];
}

/** Every timed or untimed state currently active on `unit`. */
export interface BuffTimersEvent {
  unit: number;
  timers: StateTimer[];
}

/** One damage record; an element that took no damage is `0`. */
export interface DamageEvent {
  victim: number;
  hit_flags: number;
  physical: number;
  magic: number;
  fire: number;
  cold: number;
  lightning: number;
  poison: number;
}

/** One resistance with its cap. */
export interface ResistPair {
  current: number;
  max: number;
}

/** A monster's display stats and resistances. */
export interface MonsterInfoEvent {
  unit: number;
  class_id: number;
  rarity: number;
  alive: boolean;
  hp: number;
  /** Bit mask of immune elements in `TELEMETRY_ELEMENTS` order. */
  immune: number;
  physical: ResistPair;
  magic: ResistPair;
  fire: ResistPair;
  cold: ResistPair;
  lightning: ResistPair;
  poison: ResistPair;
}

/** A decoded client frame. */
export type TelemetryClientMessage =
  | { type: "subscribe"; streams: number }
  | { type: "hover"; unit: number };

/** Encode a `Subscribe` frame `[0x01][streams: u8]`; the stream set replaces the previous one. */
export function encodeTelemetrySubscribe(streams: number): Uint8Array {
  if (!Number.isInteger(streams) || streams < 0 || (streams & ~STREAM_ALL) !== 0) {
    throw new RangeError(`telemetry streams ${streams} has bits outside STREAM_ALL`);
  }
  return Uint8Array.of(TELEMETRY_SUB_SUBSCRIBE, streams);
}

/** Encode a `Hover` frame `[0x02][unit_id: u32 LE]`. */
export function encodeTelemetryHover(unit: number): Uint8Array {
  if (!Number.isInteger(unit) || unit < 0 || unit > 0xffff_ffff) {
    throw new RangeError(`telemetry unit id ${unit} is not a u32`);
  }
  const out = new Uint8Array(5);
  out[0] = TELEMETRY_SUB_HOVER;
  new DataView(out.buffer).setUint32(1, unit, true);
  return out;
}

/** Decode a client frame; returns `null` for anything malformed (unknown opcode, bad length, stray stream bits). */
export function decodeTelemetryClientMessage(payload: Uint8Array): TelemetryClientMessage | null {
  if (payload.length === 2 && payload[0] === TELEMETRY_SUB_SUBSCRIBE && (payload[1] & ~STREAM_ALL) === 0) {
    return { type: "subscribe", streams: payload[1] };
  }
  if (payload.length === 5 && payload[0] === TELEMETRY_SUB_HOVER) {
    const unit = new DataView(payload.buffer, payload.byteOffset, payload.byteLength).getUint32(1, true);
    return { type: "hover", unit };
  }
  return null;
}

/** True when `info.immune` marks `element` as immune. */
export function monsterImmuneTo(info: Pick<MonsterInfoEvent, "immune">, element: TelemetryElement): boolean {
  return (info.immune & (1 << TELEMETRY_ELEMENTS.indexOf(element))) !== 0;
}

/** The six damage amounts of `event` in `TELEMETRY_ELEMENTS` order. */
export function damageElements(event: DamageEvent): [number, number, number, number, number, number] {
  return [event.physical, event.magic, event.fire, event.cold, event.lightning, event.poison];
}

type ModMessageHost = Pick<D2RHostBridge, "sendModMessage">;
type ServiceHost = Pick<D2RHostBridge, "dispatchHook">;

function sendToServer(host: ModMessageHost, channelId: number, frame: Uint8Array): boolean {
  if (frame.length > MAX_MOD_MESSAGE_PAYLOAD) {
    throw new RangeError(`telemetry frame is ${frame.length} bytes (max ${MAX_MOD_MESSAGE_PAYLOAD})`);
  }
  return host.sendModMessage(ModNetTargetKind.Server, 0, channelId, frame) === 0;
}

/** Subscribe to `streams` via the client `mod:combat-telemetry.subscribe` sync service (for client-only plugins). */
export function combatTelemetrySubscribeService(host: ServiceHost, streams: number): Uint8Array {
  return host.dispatchHook(SVC_COMBAT_TELEMETRY_SUBSCRIBE, encodeTelemetrySubscribe(streams));
}

/** Request hovered monster stats via the client `mod:combat-telemetry.hover` sync service. */
export function combatTelemetryHoverService(host: ServiceHost, unit: number): Uint8Array {
  return host.dispatchHook(SVC_COMBAT_TELEMETRY_HOVER, encodeTelemetryHover(unit));
}

/** Subscribe to `streams` directly over `0xEC`; `channelId` `0` uses this mod's own channel. Returns `false` when the send failed. */
export function combatTelemetrySubscribe(host: ModMessageHost, streams: number, channelId = 0): boolean {
  return sendToServer(host, channelId, encodeTelemetrySubscribe(streams));
}

/** Ask the server directly over `0xEC` for a monster's stats and resists (needs `STREAM_MONSTER`). Returns `false` when the send failed. */
export function combatTelemetryHover(host: ModMessageHost, unit: number, channelId = 0): boolean {
  return sendToServer(host, channelId, encodeTelemetryHover(unit));
}
