/**
 * Native AssemblyScript example mod compiling directly to Core `wasm32` using binary ABI v1:
 *
 *   asc assemblyscript_mod.ts -o mod.wasm --optimize --runtime minimal --exportRuntime --use abort=
 */

import {
  BinReader,
  BinWriter,
  C2S,
  LOG_INFO,
  MOD_BIN_ABI_VERSION,
  PACKET_DIR_C2S,
  PACKET_DIR_S2C,
  S2C,
  TARGET_BROADCAST,
  VERDICT_ALLOW,
  VERDICT_BLOCK,
  VERDICT_MODIFY,
  d2r_mod_alloc,
  d2r_mod_dealloc,
  host_get_mod_channel_id,
  landCorpse,
  logMessage,
  queryMonstersAndCorpses,
  readBytes,
  readUtf8,
  sendModMessageBytes,
  setCorpseAirborne,
  setPacketOutputBin,
  subscribePacket,
} from "../../ts/assemblyscript/d2r_host";

export { d2r_mod_alloc, d2r_mod_dealloc };

const SUB_OP_CORPSE_POS: u8 = 0x01;

export function d2r_mod_init(): void {
  const channel = host_get_mod_channel_id();
  logMessage(LOG_INFO, "AssemblyScript combat-toolkit online on channel " + channel.toString());
  subscribePacket(PACKET_DIR_C2S, C2S.Walk);
  subscribePacket(PACKET_DIR_C2S, C2S.Chat);
  subscribePacket(PACKET_DIR_S2C, S2C.UnitHit);
}

export function d2r_mod_on_packet(
  dir: i32,
  opcode: u32,
  _peerId: u32,
  binPtr: i32,
  binLen: i32,
): i32 {
  const raw = readBytes(binPtr, binLen);
  if (raw.byteLength < 3) return VERDICT_ALLOW;
  const r = new BinReader(raw);
  const ver = r.readU8();
  if (ver != MOD_BIN_ABI_VERSION) return VERDICT_ALLOW;
  r.readU8(); // dir
  r.readU8(); // opcode

  // 1. C2S 0x01 Walk: snap odd target coordinates to even subtiles in binary ABI v1.
  if (dir == PACKET_DIR_C2S && opcode == C2S.Walk && r.remaining >= 4) {
    const x = r.readU16();
    const y = r.readU16();
    const sx = x & <u16>0xfffe;
    const sy = y & <u16>0xfffe;
    if (sx != x || sy != y) {
      const w = new BinWriter(7);
      w.writePacketHeader(<u8>PACKET_DIR_C2S, <u8>C2S.Walk);
      w.writeU16(sx);
      w.writeU16(sy);
      setPacketOutputBin(w.toBytes());
      return VERDICT_MODIFY;
    }
    return VERDICT_ALLOW;
  }

  // 2. S2C 0x0C UnitHit: on kill (life == 0), query 24-byte WorldUnits and broadcast corpse coords.
  if (dir == PACKET_DIR_S2C && opcode == S2C.UnitHit && r.remaining >= 8) {
    r.readU8(); // unit_type
    const unitId = r.readU32();
    r.readU8(); // message
    r.readU8(); // hit_class
    const life = r.readU8();
    if (life == 0) {
      const units = queryMonstersAndCorpses();
      for (let i = 0; i < units.length; i++) {
        const u = units[i];
        if (u.unitId == unitId && u.isCorpse) {
          const w = new BinWriter(13);
          w.writeU8(SUB_OP_CORPSE_POS);
          w.writeU32(u.unitId);
          w.writeI32(u.x);
          w.writeI32(u.y);
          sendModMessageBytes(TARGET_BROADCAST, 0, 0, w.toBytes());
          break;
        }
      }
    }
    return VERDICT_ALLOW;
  }

  // 3. C2S 0x15 Chat: block `/block` command cleanly via binary String/Vec<u8> read.
  if (dir == PACKET_DIR_C2S && opcode == C2S.Chat && r.remaining >= 4) {
    r.readU8(); // chat_type
    r.readU8(); // language
    const msg = r.readStr();
    if (msg == "/block") {
      return VERDICT_BLOCK;
    }
  }

  return VERDICT_ALLOW;
}

export function d2r_mod_on_net_message(
  senderId: u32,
  _channelId: u32,
  payloadPtr: i32,
  payloadLen: i32,
): i32 {
  const text = readUtf8(payloadPtr, payloadLen);
  logMessage(LOG_INFO, "0xEC from " + senderId.toString() + ": " + text);
  if (text == "land:0") {
    if (setCorpseAirborne(0, true)) {
      landCorpse(0, 100, 100);
    }
  }
  return 0;
}
