// Typed `UiAbiV1` HUD codecs mirroring `d2_mod::ui_abi` byte-for-byte, plus HUD hook payload types.
// Object shapes match the serde JSON of the Rust types (snake_case tags, `type` / `kind` discriminants).

import {
  BinReader,
  BinWriter,
  D2RHostBridge,
  MAX_ACTIVE_STATES,
  MAX_FLOATS,
  MAX_ICON_SLOTS,
  MAX_ID_BYTES,
  MAX_LAYER_COMMANDS,
  MAX_QUERY_UNITS,
  MAX_TEXT_BYTES,
  SVC_AUTOMAP_QUERY_EXPLORED,
  SVC_HUD_CLEAR_LAYER,
  SVC_HUD_QUERY_HERO,
  SVC_HUD_QUERY_UNITS,
  SVC_HUD_SET_LAYER,
  SVC_HUD_SPAWN_FLOAT,
  uiDecode,
  uiEncode,
  uiF32,
  uiInt,
  uiReadCount,
  uiReadF32,
  uiReadStr,
  uiWriteCount,
  uiWriteStr,
} from "./abi";

// ---------------------------------------------------------------------------
// Enums (serde snake_case strings; binary tag = index in the matching array)
// ---------------------------------------------------------------------------

/** Layout anchors in wire-tag order: nine screen points, then six named UI rectangles. */
export const ANCHORS = [
  "top_left",
  "top_center",
  "top_right",
  "middle_left",
  "center",
  "middle_right",
  "bottom_left",
  "bottom_center",
  "bottom_right",
  "automap_info",
  "inventory",
  "stash",
  "vendor",
  "character",
  "belt",
] as const;

export type Anchor = (typeof ANCHORS)[number];

export const Anchor = {
  TopLeft: "top_left",
  TopCenter: "top_center",
  TopRight: "top_right",
  MiddleLeft: "middle_left",
  Center: "center",
  MiddleRight: "middle_right",
  BottomLeft: "bottom_left",
  BottomCenter: "bottom_center",
  BottomRight: "bottom_right",
  AutomapInfo: "automap_info",
  Inventory: "inventory",
  Stash: "stash",
  Vendor: "vendor",
  Character: "character",
  Belt: "belt",
} as const satisfies Record<string, Anchor>;

/** Horizontal text alignment relative to the anchored position (wire-tag order). */
export const TEXT_ALIGNS = ["left", "center", "right"] as const;
export type TextAlign = (typeof TEXT_ALIGNS)[number];

/** Slot fill order of an icon strip (wire-tag order). */
export const STRIP_FILLS = ["row_major", "col_major"] as const;
export type StripFill = (typeof STRIP_FILLS)[number];

/** When a unit health bar is drawn (wire-tag order). */
export const UNIT_BAR_MODES = ["damaged", "hovered", "always"] as const;
export type UnitBarMode = (typeof UNIT_BAR_MODES)[number];

function tagOf<T extends string>(table: readonly T[], value: T, what: string): number {
  const tag = table.indexOf(value);
  if (tag < 0) {
    throw new RangeError(`invalid ${what} ${String(value)}`);
  }
  return tag;
}

function fromTag<T extends string>(table: readonly T[], tag: number, what: string): T {
  const value = table[tag];
  if (value === undefined) {
    throw new RangeError(`invalid ${what} discriminant ${tag}`);
  }
  return value;
}

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

/** An anchor plus a pixel offset from it. */
export interface AnchoredPos {
  anchor: Anchor;
  dx: number;
  dy: number;
}

/** One slot of an icon strip (for example a buff icon with an expiry). */
export interface IconSlot {
  sprite: string;
  label: string;
  /** `u64`; decoded as a `number` when it is a safe integer, otherwise a `bigint`. */
  expires_at_ms?: number | bigint | null;
  value?: string | null;
}

/** Declarative rule drawing health bars over units; `colours` is indexed by rarity. */
export interface UnitBarRule {
  mode: UnitBarMode;
  rarity_mask: number;
  w: number;
  h: number;
  up: number;
  colours: readonly [number, number, number, number, number, number];
}

/** Where a floating text is anchored. */
export type FloatAnchor =
  | { kind: "unit"; unit_id: number }
  | { kind: "world"; x: number; y: number };

/** Short-lived rising text (damage numbers, pickups). */
export interface FloatText {
  anchor: FloatAnchor;
  text: string;
  rgba: number;
  pt: number;
  ttl_ms: number;
  rise: number;
}

/** One retained draw command inside a HUD layer. */
export type HudCommand =
  | { type: "rect"; pos: AnchoredPos; w: number; h: number; fill: number; border: number; border_width: number }
  | { type: "text"; pos: AnchoredPos; text: string; rgba: number; pt: number; align: TextAlign }
  | { type: "sprite"; pos: AnchoredPos; sheet: string; frame: number; tint: number; w: number; h: number }
  | { type: "bar"; pos: AnchoredPos; w: number; h: number; fraction: number; fg: number; bg: number; border: number }
  | { type: "icon_strip"; pos: AnchoredPos; cols: number; rows: number; fill: StripFill; slots: IconSlot[] }
  | ({ type: "unit_bar_rule" } & UnitBarRule)
  | ({ type: "float_text" } & FloatText);

/** `mod:hud.set_layer` request: replaces the retained layer `layer_id` with `commands`. */
export interface SetLayer {
  layer_id: string;
  commands: HudCommand[];
}

/** `mod:hud.clear_layer` request. */
export interface ClearLayer {
  layer_id: string;
}

/** `mod:hud.spawn_float` request: a single float is a batch of one. */
export interface SpawnFloats {
  floats: FloatText[];
}

/** `mod:hud.query_units` request. */
export interface QueryUnitsRequest {
  max_units: number;
  include_corpses: boolean;
  hovered_only: boolean;
}

/** One unit as seen by the HUD; `flags` uses the `WORLD_UNIT_FLAG_*` bits. */
export interface HudUnitSnapshot {
  unit_id: number;
  unit_type: number;
  class_id: number;
  rarity: number;
  flags: number;
  hp: number;
  max_hp: number;
  world_x: number;
  world_y: number;
  screen_x: number;
  screen_y: number;
  hovered: boolean;
  name: string;
}

/** `mod:hud.query_units` response. */
export interface QueryUnitsResponse {
  units: HudUnitSnapshot[];
}

/** `mod:hud.query_hero` response: the local player's vitals and position. */
export interface HudHeroSnapshot {
  unit_id: number;
  class_id: number;
  level: number;
  hp: number;
  max_hp: number;
  mp: number;
  max_mp: number;
  stamina: number;
  max_stamina: number;
  world_x: number;
  world_y: number;
  area_id: number;
  flags: number;
  active_states: number[];
}

/** `mod:automap.query_explored` response: explored/total DRLG room counts of the current level. */
export interface QueryExploredResponse {
  level_id: number;
  explored: number;
  total: number;
}

// ---------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------

export function anchoredPos(anchor: Anchor, dx = 0, dy = 0): AnchoredPos {
  return { anchor, dx, dy };
}

export function hudRect(
  pos: AnchoredPos,
  w: number,
  h: number,
  fill: number,
  border = 0,
  border_width = 0,
): HudCommand {
  return { type: "rect", pos, w, h, fill, border, border_width };
}

export function hudText(pos: AnchoredPos, text: string, rgba: number, pt: number, align: TextAlign = "left"): HudCommand {
  return { type: "text", pos, text, rgba, pt, align };
}

export function hudSprite(
  pos: AnchoredPos,
  sheet: string,
  frame: number,
  w: number,
  h: number,
  tint = 0xffffffff,
): HudCommand {
  return { type: "sprite", pos, sheet, frame, tint, w, h };
}

export function hudBar(
  pos: AnchoredPos,
  w: number,
  h: number,
  fraction: number,
  fg: number,
  bg: number,
  border = 0,
): HudCommand {
  return { type: "bar", pos, w, h, fraction, fg, bg, border };
}

export function hudIconStrip(
  pos: AnchoredPos,
  cols: number,
  rows: number,
  slots: IconSlot[],
  fill: StripFill = "row_major",
): HudCommand {
  return { type: "icon_strip", pos, cols, rows, fill, slots };
}

export function hudUnitBarRule(rule: UnitBarRule): HudCommand {
  return { type: "unit_bar_rule", ...rule };
}

export function hudFloatText(float: FloatText): HudCommand {
  return { type: "float_text", ...float };
}

// ---------------------------------------------------------------------------
// Primitive codecs
// ---------------------------------------------------------------------------

const U32_MAX = 0xffff_ffff;
const U64_MAX = 0xffff_ffff_ffff_ffffn;

function writeU32(w: BinWriter, v: number, what: string): void {
  w.writeU32(uiInt(v, 0, U32_MAX, what));
}

function writeI32(w: BinWriter, v: number, what: string): void {
  w.writeI32(uiInt(v, -0x8000_0000, 0x7fff_ffff, what));
}

function writeU16(w: BinWriter, v: number, what: string): void {
  w.writeU16(uiInt(v, 0, 0xffff, what));
}

function writeU8(w: BinWriter, v: number, what: string): void {
  w.writeU8(uiInt(v, 0, 0xff, what));
}

function writeF32(w: BinWriter, v: number, what: string): void {
  w.writeF32(uiF32(v, what));
}

function writeId(w: BinWriter, s: string, what: string): void {
  uiWriteStr(w, s, MAX_ID_BYTES, what);
}

function writeText(w: BinWriter, s: string, what: string): void {
  uiWriteStr(w, s, MAX_TEXT_BYTES, what);
}

function readId(r: BinReader, what: string): string {
  return uiReadStr(r, MAX_ID_BYTES, what);
}

function readText(r: BinReader, what: string): string {
  return uiReadStr(r, MAX_TEXT_BYTES, what);
}

function writeU64(w: BinWriter, v: number | bigint, what: string): void {
  const big = typeof v === "bigint" ? v : BigInt(uiInt(v, 0, Number.MAX_SAFE_INTEGER, what));
  if (big < 0n || big > U64_MAX) {
    throw new RangeError(`${what} ${big} is not a u64`);
  }
  w.writeU64(big);
}

function u64ToNumber(v: bigint): number | bigint {
  return v <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(v) : v;
}

function writePos(w: BinWriter, pos: AnchoredPos): void {
  w.writeU8(tagOf(ANCHORS, pos.anchor, "anchor"));
  writeF32(w, pos.dx, "anchor dx");
  writeF32(w, pos.dy, "anchor dy");
}

function readPos(r: BinReader): AnchoredPos {
  const anchor = fromTag(ANCHORS, r.readU8(), "anchor");
  const dx = uiReadF32(r, "anchor dx");
  const dy = uiReadF32(r, "anchor dy");
  return { anchor, dx, dy };
}

function writeIconSlot(w: BinWriter, s: IconSlot): void {
  writeId(w, s.sprite, "icon slot sprite");
  writeText(w, s.label, "icon slot label");
  w.writeOpt(s.expires_at_ms, (ww, v) => writeU64(ww, v, "icon slot expires_at_ms"));
  w.writeOpt(s.value, (ww, v) => writeText(ww, v, "icon slot value"));
}

function readIconSlot(r: BinReader): IconSlot {
  const sprite = readId(r, "icon slot sprite");
  const label = readText(r, "icon slot label");
  const expires_at_ms = r.readOpt((rr) => u64ToNumber(rr.readU64BigInt())) ?? null;
  const value = r.readOpt((rr) => readText(rr, "icon slot value")) ?? null;
  return { sprite, label, expires_at_ms, value };
}

function writeUnitBarRule(w: BinWriter, rule: UnitBarRule): void {
  w.writeU8(tagOf(UNIT_BAR_MODES, rule.mode, "unit bar mode"));
  writeU8(w, rule.rarity_mask, "unit bar rarity_mask");
  writeF32(w, rule.w, "unit bar w");
  writeF32(w, rule.h, "unit bar h");
  writeF32(w, rule.up, "unit bar up");
  if (rule.colours.length !== 6) {
    throw new RangeError(`unit bar colours has ${rule.colours.length} entries (expected 6)`);
  }
  for (const c of rule.colours) {
    writeU32(w, c, "unit bar colour");
  }
}

function readUnitBarRule(r: BinReader): UnitBarRule {
  const mode = fromTag(UNIT_BAR_MODES, r.readU8(), "unit bar mode");
  const rarity_mask = r.readU8();
  const w = uiReadF32(r, "unit bar w");
  const h = uiReadF32(r, "unit bar h");
  const up = uiReadF32(r, "unit bar up");
  const colours: [number, number, number, number, number, number] = [
    r.readU32(),
    r.readU32(),
    r.readU32(),
    r.readU32(),
    r.readU32(),
    r.readU32(),
  ];
  return { mode, rarity_mask, w, h, up, colours };
}

function writeFloatText(w: BinWriter, f: FloatText): void {
  if (f.anchor.kind === "unit") {
    w.writeU8(0);
    writeU32(w, f.anchor.unit_id, "float unit_id");
  } else if (f.anchor.kind === "world") {
    w.writeU8(1);
    writeF32(w, f.anchor.x, "float world x");
    writeF32(w, f.anchor.y, "float world y");
  } else {
    throw new RangeError(`invalid float anchor ${JSON.stringify(f.anchor)}`);
  }
  writeText(w, f.text, "float text");
  writeU32(w, f.rgba, "float rgba");
  writeF32(w, f.pt, "float pt");
  writeU32(w, f.ttl_ms, "float ttl_ms");
  writeF32(w, f.rise, "float rise");
}

function readFloatText(r: BinReader): FloatText {
  const tag = r.readU8();
  let anchor: FloatAnchor;
  if (tag === 0) {
    anchor = { kind: "unit", unit_id: r.readU32() };
  } else if (tag === 1) {
    anchor = { kind: "world", x: uiReadF32(r, "float world x"), y: uiReadF32(r, "float world y") };
  } else {
    throw new RangeError(`invalid float anchor discriminant ${tag}`);
  }
  const text = readText(r, "float text");
  const rgba = r.readU32();
  const pt = uiReadF32(r, "float pt");
  const ttl_ms = r.readU32();
  const rise = uiReadF32(r, "float rise");
  return { anchor, text, rgba, pt, ttl_ms, rise };
}

function writeHudCommand(w: BinWriter, c: HudCommand): void {
  switch (c.type) {
    case "rect":
      w.writeU8(1);
      writePos(w, c.pos);
      writeF32(w, c.w, "rect w");
      writeF32(w, c.h, "rect h");
      writeU32(w, c.fill, "rect fill");
      writeU32(w, c.border, "rect border");
      writeF32(w, c.border_width, "rect border_width");
      return;
    case "text":
      w.writeU8(2);
      writePos(w, c.pos);
      writeText(w, c.text, "text");
      writeU32(w, c.rgba, "text rgba");
      writeF32(w, c.pt, "text pt");
      w.writeU8(tagOf(TEXT_ALIGNS, c.align, "text align"));
      return;
    case "sprite":
      w.writeU8(3);
      writePos(w, c.pos);
      writeId(w, c.sheet, "sprite sheet");
      writeU32(w, c.frame, "sprite frame");
      writeU32(w, c.tint, "sprite tint");
      writeF32(w, c.w, "sprite w");
      writeF32(w, c.h, "sprite h");
      return;
    case "bar":
      w.writeU8(4);
      writePos(w, c.pos);
      writeF32(w, c.w, "bar w");
      writeF32(w, c.h, "bar h");
      writeF32(w, c.fraction, "bar fraction");
      writeU32(w, c.fg, "bar fg");
      writeU32(w, c.bg, "bar bg");
      writeU32(w, c.border, "bar border");
      return;
    case "icon_strip":
      w.writeU8(5);
      writePos(w, c.pos);
      writeU16(w, c.cols, "icon strip cols");
      writeU16(w, c.rows, "icon strip rows");
      w.writeU8(tagOf(STRIP_FILLS, c.fill, "strip fill"));
      uiWriteCount(w, c.slots.length, MAX_ICON_SLOTS, "icon strip slot");
      for (const slot of c.slots) writeIconSlot(w, slot);
      return;
    case "unit_bar_rule":
      w.writeU8(6);
      writeUnitBarRule(w, c);
      return;
    case "float_text":
      w.writeU8(7);
      writeFloatText(w, c);
      return;
    default: {
      const unknown: never = c;
      throw new RangeError(`invalid hud command ${JSON.stringify(unknown)}`);
    }
  }
}

function readHudCommand(r: BinReader): HudCommand {
  const tag = r.readU8();
  switch (tag) {
    case 1: {
      const pos = readPos(r);
      const w = uiReadF32(r, "rect w");
      const h = uiReadF32(r, "rect h");
      const fill = r.readU32();
      const border = r.readU32();
      const border_width = uiReadF32(r, "rect border_width");
      return { type: "rect", pos, w, h, fill, border, border_width };
    }
    case 2: {
      const pos = readPos(r);
      const text = readText(r, "text");
      const rgba = r.readU32();
      const pt = uiReadF32(r, "text pt");
      const align = fromTag(TEXT_ALIGNS, r.readU8(), "text align");
      return { type: "text", pos, text, rgba, pt, align };
    }
    case 3: {
      const pos = readPos(r);
      const sheet = readId(r, "sprite sheet");
      const frame = r.readU32();
      const tint = r.readU32();
      const w = uiReadF32(r, "sprite w");
      const h = uiReadF32(r, "sprite h");
      return { type: "sprite", pos, sheet, frame, tint, w, h };
    }
    case 4: {
      const pos = readPos(r);
      const w = uiReadF32(r, "bar w");
      const h = uiReadF32(r, "bar h");
      const fraction = uiReadF32(r, "bar fraction");
      const fg = r.readU32();
      const bg = r.readU32();
      const border = r.readU32();
      return { type: "bar", pos, w, h, fraction, fg, bg, border };
    }
    case 5: {
      const pos = readPos(r);
      const cols = r.readU16();
      const rows = r.readU16();
      const fill = fromTag(STRIP_FILLS, r.readU8(), "strip fill");
      const n = uiReadCount(r, MAX_ICON_SLOTS, "icon strip slot");
      const slots: IconSlot[] = [];
      for (let i = 0; i < n; i++) slots.push(readIconSlot(r));
      return { type: "icon_strip", pos, cols, rows, fill, slots };
    }
    case 6:
      return { type: "unit_bar_rule", ...readUnitBarRule(r) };
    case 7:
      return { type: "float_text", ...readFloatText(r) };
    default:
      throw new RangeError(`invalid hud command discriminant ${tag}`);
  }
}

// ---------------------------------------------------------------------------
// Message codecs
// ---------------------------------------------------------------------------

export function encodeSetLayer(msg: SetLayer): Uint8Array {
  return uiEncode((w) => {
    writeId(w, msg.layer_id, "layer id");
    uiWriteCount(w, msg.commands.length, MAX_LAYER_COMMANDS, "layer command");
    for (const c of msg.commands) writeHudCommand(w, c);
  });
}

export function decodeSetLayer(data: Uint8Array): SetLayer {
  return uiDecode(data, (r) => {
    const layer_id = readId(r, "layer id");
    const n = uiReadCount(r, MAX_LAYER_COMMANDS, "layer command");
    const commands: HudCommand[] = [];
    for (let i = 0; i < n; i++) commands.push(readHudCommand(r));
    return { layer_id, commands };
  });
}

export function encodeClearLayer(msg: ClearLayer): Uint8Array {
  return uiEncode((w) => writeId(w, msg.layer_id, "layer id"));
}

export function decodeClearLayer(data: Uint8Array): ClearLayer {
  return uiDecode(data, (r) => ({ layer_id: readId(r, "layer id") }));
}

export function encodeSpawnFloats(msg: SpawnFloats): Uint8Array {
  return uiEncode((w) => {
    uiWriteCount(w, msg.floats.length, MAX_FLOATS, "float");
    for (const f of msg.floats) writeFloatText(w, f);
  });
}

export function decodeSpawnFloats(data: Uint8Array): SpawnFloats {
  return uiDecode(data, (r) => {
    const n = uiReadCount(r, MAX_FLOATS, "float");
    const floats: FloatText[] = [];
    for (let i = 0; i < n; i++) floats.push(readFloatText(r));
    return { floats };
  });
}

export function encodeQueryUnitsRequest(msg: QueryUnitsRequest): Uint8Array {
  return uiEncode((w) => {
    writeU16(w, msg.max_units, "max_units");
    if (msg.max_units > MAX_QUERY_UNITS) {
      throw new RangeError(`max_units ${msg.max_units} exceeds max ${MAX_QUERY_UNITS}`);
    }
    w.writeBool(msg.include_corpses);
    w.writeBool(msg.hovered_only);
  });
}

export function decodeQueryUnitsRequest(data: Uint8Array): QueryUnitsRequest {
  return uiDecode(data, (r) => {
    const max_units = r.readU16();
    if (max_units > MAX_QUERY_UNITS) {
      throw new RangeError(`max_units ${max_units} exceeds max ${MAX_QUERY_UNITS}`);
    }
    return { max_units, include_corpses: r.readBool(), hovered_only: r.readBool() };
  });
}

function writeHudUnit(w: BinWriter, u: HudUnitSnapshot): void {
  writeU32(w, u.unit_id, "unit unit_id");
  writeU8(w, u.unit_type, "unit unit_type");
  writeU16(w, u.class_id, "unit class_id");
  writeU8(w, u.rarity, "unit rarity");
  writeU8(w, u.flags, "unit flags");
  writeI32(w, u.hp, "unit hp");
  writeI32(w, u.max_hp, "unit max_hp");
  writeI32(w, u.world_x, "unit world_x");
  writeI32(w, u.world_y, "unit world_y");
  writeF32(w, u.screen_x, "unit screen_x");
  writeF32(w, u.screen_y, "unit screen_y");
  w.writeBool(u.hovered);
  writeText(w, u.name, "unit name");
}

function readHudUnit(r: BinReader): HudUnitSnapshot {
  return {
    unit_id: r.readU32(),
    unit_type: r.readU8(),
    class_id: r.readU16(),
    rarity: r.readU8(),
    flags: r.readU8(),
    hp: r.readI32(),
    max_hp: r.readI32(),
    world_x: r.readI32(),
    world_y: r.readI32(),
    screen_x: uiReadF32(r, "unit screen_x"),
    screen_y: uiReadF32(r, "unit screen_y"),
    hovered: r.readBool(),
    name: readText(r, "unit name"),
  };
}

export function encodeQueryUnitsResponse(msg: QueryUnitsResponse): Uint8Array {
  return uiEncode((w) => {
    uiWriteCount(w, msg.units.length, MAX_QUERY_UNITS, "unit");
    for (const u of msg.units) writeHudUnit(w, u);
  });
}

export function decodeQueryUnitsResponse(data: Uint8Array): QueryUnitsResponse {
  return uiDecode(data, (r) => {
    const n = uiReadCount(r, MAX_QUERY_UNITS, "unit");
    const units: HudUnitSnapshot[] = [];
    for (let i = 0; i < n; i++) units.push(readHudUnit(r));
    return { units };
  });
}

/** `mod:hud.query_hero` request: the version byte only. */
export function encodeQueryHeroRequest(): Uint8Array {
  return uiEncode(() => {});
}

export function decodeQueryHeroRequest(data: Uint8Array): void {
  uiDecode(data, () => undefined);
}

export function encodeQueryHeroResponse(msg: HudHeroSnapshot): Uint8Array {
  return uiEncode((w) => {
    writeU32(w, msg.unit_id, "hero unit_id");
    writeU8(w, msg.class_id, "hero class_id");
    writeU16(w, msg.level, "hero level");
    writeI32(w, msg.hp, "hero hp");
    writeI32(w, msg.max_hp, "hero max_hp");
    writeI32(w, msg.mp, "hero mp");
    writeI32(w, msg.max_mp, "hero max_mp");
    writeI32(w, msg.stamina, "hero stamina");
    writeI32(w, msg.max_stamina, "hero max_stamina");
    writeI32(w, msg.world_x, "hero world_x");
    writeI32(w, msg.world_y, "hero world_y");
    writeU32(w, msg.area_id, "hero area_id");
    writeU32(w, msg.flags, "hero flags");
    uiWriteCount(w, msg.active_states.length, MAX_ACTIVE_STATES, "active state");
    for (const s of msg.active_states) writeU16(w, s, "active state");
  });
}

export function decodeQueryHeroResponse(data: Uint8Array): HudHeroSnapshot {
  return uiDecode(data, (r) => {
    const unit_id = r.readU32();
    const class_id = r.readU8();
    const level = r.readU16();
    const hp = r.readI32();
    const max_hp = r.readI32();
    const mp = r.readI32();
    const max_mp = r.readI32();
    const stamina = r.readI32();
    const max_stamina = r.readI32();
    const world_x = r.readI32();
    const world_y = r.readI32();
    const area_id = r.readU32();
    const flags = r.readU32();
    const n = uiReadCount(r, MAX_ACTIVE_STATES, "active state");
    const active_states: number[] = [];
    for (let i = 0; i < n; i++) active_states.push(r.readU16());
    return { unit_id, class_id, level, hp, max_hp, mp, max_mp, stamina, max_stamina, world_x, world_y, area_id, flags, active_states };
  });
}

/** `mod:automap.query_explored` request: the version byte only. */
export function encodeQueryExploredRequest(): Uint8Array {
  return uiEncode(() => {});
}

/** 13-byte response: `[abi=1][level_id u32 LE][explored u32 LE][total u32 LE]`. */
export function encodeQueryExploredResponse(msg: QueryExploredResponse): Uint8Array {
  return uiEncode((w) => {
    writeU32(w, msg.level_id, "level_id");
    writeU32(w, msg.explored, "explored");
    writeU32(w, msg.total, "total");
  });
}

export function decodeQueryExploredResponse(data: Uint8Array): QueryExploredResponse {
  return uiDecode(data, (r) => ({ level_id: r.readU32(), explored: r.readU32(), total: r.readU32() }));
}

// ---------------------------------------------------------------------------
// Hook payloads (JSON)
// ---------------------------------------------------------------------------

/** Payload of the `hud.tick` hook; answer with `mod:hud.*` service calls. */
export interface HudTickPayload {
  frame_index: number;
  dt_seconds: number;
  screen_w: number;
  screen_h: number;
  area_id: number;
}

/** Payload of the `input.action` hook; set `consumed` to swallow the action. */
export interface InputActionPayload {
  mod_id?: string | null;
  action: string;
  pressed: boolean;
  consumed?: boolean;
}

/** Payload of the `input.pad` hook; `buttons` is a bitmask, axes are in `-1.0..=1.0`. */
export interface InputPadPayload {
  buttons: number;
  left_x: number;
  left_y: number;
  right_x: number;
  right_y: number;
  left_trigger: number;
  right_trigger: number;
  consumed?: boolean;
}

/** Payload of the `ui.subtitle` hook; a callback may rewrite `text` or set `suppress`. */
export interface UiSubtitlePayload {
  voice_key?: string | null;
  text: string;
  speaker: string | null;
  duration_ms: number;
  suppress?: boolean;
}

// ---------------------------------------------------------------------------
// Service helpers (synchronous `dispatch_hook` calls)
// ---------------------------------------------------------------------------

/** The slice of `D2RHostBridge` the UI service helpers need. */
export type UiServiceHost = Pick<D2RHostBridge, "dispatchHook">;

/** Replace retained layer `layer_id`; `false` when the host rejected the call. */
export function hudSetLayer(host: UiServiceHost, layer_id: string, commands: HudCommand[]): boolean {
  return host.dispatchHook(SVC_HUD_SET_LAYER, encodeSetLayer({ layer_id, commands })) !== null;
}

/** Remove retained layer `layer_id`; `false` when the host rejected the call. */
export function hudClearLayer(host: UiServiceHost, layer_id: string): boolean {
  return host.dispatchHook(SVC_HUD_CLEAR_LAYER, encodeClearLayer({ layer_id })) !== null;
}

/** Spawn a batch of floating texts; `false` when the host rejected the call. */
export function hudSpawnFloats(host: UiServiceHost, floats: FloatText[]): boolean {
  return host.dispatchHook(SVC_HUD_SPAWN_FLOAT, encodeSpawnFloats({ floats })) !== null;
}

/** Query units visible to the HUD; `null` when the host rejected the call. */
export function hudQueryUnits(host: UiServiceHost, request: QueryUnitsRequest): QueryUnitsResponse | null {
  const out = host.dispatchHook(SVC_HUD_QUERY_UNITS, encodeQueryUnitsRequest(request));
  return out === null ? null : decodeQueryUnitsResponse(out);
}

/** Query the local player's vitals; `null` when the host rejected the call. */
export function hudQueryHero(host: UiServiceHost): HudHeroSnapshot | null {
  const out = host.dispatchHook(SVC_HUD_QUERY_HERO, encodeQueryHeroRequest());
  return out === null ? null : decodeQueryHeroResponse(out);
}

/** Query explored/total room counts of the current level; `null` when the host rejected the call. */
export function automapQueryExplored(host: UiServiceHost): QueryExploredResponse | null {
  const out = host.dispatchHook(SVC_AUTOMAP_QUERY_EXPLORED, encodeQueryExploredRequest());
  return out === null ? null : decodeQueryExploredResponse(out);
}
