// Typed `UiAbiV1` panel codecs mirroring `d2_mod::ui_abi` byte-for-byte, plus `mod:ui.panel.*` service helpers.
// Object shapes match the serde JSON of the Rust types (`type` discriminants in snake_case).

import {
  BinReader,
  BinWriter,
  MAX_ID_BYTES,
  MAX_PANEL_CHILDREN,
  MAX_PANEL_DEPTH,
  MAX_PANEL_NODES,
  MAX_PANEL_ROWS,
  MAX_PANEL_TABS,
  MAX_TEXT_BYTES,
  SVC_UI_PANEL_CLOSE,
  SVC_UI_PANEL_OPEN,
  SVC_UI_PANEL_SET_ROWS,
  SVC_UI_PANEL_SET_TREE,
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
import type { UiServiceHost } from "./hud";

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

/** One node of a declarative panel tree. */
export type PanelNode =
  | { type: "window"; id: string; title: string; w: number; h: number; children: PanelNode[] }
  | { type: "tab_bar"; id: string; tabs: string[]; selected: number }
  | { type: "list"; id: string; virtual_count: number; search: boolean; row_height: number }
  | { type: "text_block"; id: string; text: string; rgba: number }
  | { type: "button"; id: string; label: string; enabled: boolean }
  | { type: "row"; id: string; children: PanelNode[] };

/** One materialised row of a virtual list. */
export interface PanelRow {
  index: number;
  text: string;
  sprite?: string | null;
  rgba: number;
}

/** What happened inside a panel. */
export type PanelEventKind =
  | { type: "button_click"; node_id: string }
  | { type: "tab_select"; node_id: string; index: number }
  | { type: "list_scroll"; node_id: string; first_visible: number }
  | { type: "list_select"; node_id: string; index: number }
  | { type: "search_change"; node_id: string; text: string }
  | { type: "close" };

/** A user interaction in panel `panel_id`, delivered through the `ui.panel.event` hook. */
export interface PanelEvent {
  panel_id: string;
  kind: PanelEventKind;
}

/** Payload of the `ui.panel.event` hook. */
export interface UiPanelEventPayload {
  event: PanelEvent;
}

/** `mod:ui.panel.open` request. */
export interface OpenPanel {
  panel_id: string;
}

/** `mod:ui.panel.close` request. */
export interface ClosePanel {
  panel_id: string;
}

/** `mod:ui.panel.set_tree` request: replaces the whole tree of `panel_id`. */
export interface SetPanelTree {
  panel_id: string;
  root: PanelNode;
}

/** `mod:ui.panel.set_rows` request: materialises rows of the virtual list `list_id`. */
export interface SetPanelRows {
  panel_id: string;
  list_id: string;
  rows: PanelRow[];
}

// ---------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------

export function panelWindow(id: string, title: string, w: number, h: number, children: PanelNode[] = []): PanelNode {
  return { type: "window", id, title, w, h, children };
}

export function panelTabBar(id: string, tabs: string[], selected = 0): PanelNode {
  return { type: "tab_bar", id, tabs, selected };
}

export function panelList(id: string, virtual_count: number, row_height: number, search = false): PanelNode {
  return { type: "list", id, virtual_count, search, row_height };
}

export function panelTextBlock(id: string, text: string, rgba = 0xffffffff): PanelNode {
  return { type: "text_block", id, text, rgba };
}

export function panelButton(id: string, label: string, enabled = true): PanelNode {
  return { type: "button", id, label, enabled };
}

export function panelRow(id: string, children: PanelNode[] = []): PanelNode {
  return { type: "row", id, children };
}

// ---------------------------------------------------------------------------
// Codecs
// ---------------------------------------------------------------------------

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

function writeU32(w: BinWriter, v: number, what: string): void {
  w.writeU32(uiInt(v, 0, 0xffff_ffff, what));
}

function writeU16(w: BinWriter, v: number, what: string): void {
  w.writeU16(uiInt(v, 0, 0xffff, what));
}

function writeF32(w: BinWriter, v: number, what: string): void {
  w.writeF32(uiF32(v, what));
}

interface NodeCounter {
  nodes: number;
}

function enter(depth: number, counter: NodeCounter): void {
  if (depth > MAX_PANEL_DEPTH) {
    throw new RangeError(`panel tree deeper than ${MAX_PANEL_DEPTH}`);
  }
  counter.nodes += 1;
  if (counter.nodes > MAX_PANEL_NODES) {
    throw new RangeError(`panel tree has more than ${MAX_PANEL_NODES} nodes`);
  }
}

function writeNode(w: BinWriter, node: PanelNode, depth: number, counter: NodeCounter): void {
  enter(depth, counter);
  switch (node.type) {
    case "window":
      w.writeU8(1);
      writeId(w, node.id, "panel node id");
      writeText(w, node.title, "window title");
      writeF32(w, node.w, "window w");
      writeF32(w, node.h, "window h");
      uiWriteCount(w, node.children.length, MAX_PANEL_CHILDREN, "panel child");
      for (const c of node.children) writeNode(w, c, depth + 1, counter);
      return;
    case "tab_bar":
      w.writeU8(2);
      writeId(w, node.id, "panel node id");
      uiWriteCount(w, node.tabs.length, MAX_PANEL_TABS, "tab");
      for (const t of node.tabs) writeText(w, t, "tab title");
      writeU16(w, node.selected, "tab selected");
      return;
    case "list":
      w.writeU8(3);
      writeId(w, node.id, "panel node id");
      writeU32(w, node.virtual_count, "list virtual_count");
      w.writeBool(node.search);
      writeF32(w, node.row_height, "list row_height");
      return;
    case "text_block":
      w.writeU8(4);
      writeId(w, node.id, "panel node id");
      writeText(w, node.text, "text block");
      writeU32(w, node.rgba, "text block rgba");
      return;
    case "button":
      w.writeU8(5);
      writeId(w, node.id, "panel node id");
      writeText(w, node.label, "button label");
      w.writeBool(node.enabled);
      return;
    case "row":
      w.writeU8(6);
      writeId(w, node.id, "panel node id");
      uiWriteCount(w, node.children.length, MAX_PANEL_CHILDREN, "panel child");
      for (const c of node.children) writeNode(w, c, depth + 1, counter);
      return;
    default: {
      const unknown: never = node;
      throw new RangeError(`invalid panel node ${JSON.stringify(unknown)}`);
    }
  }
}

function readChildren(r: BinReader, depth: number, counter: NodeCounter): PanelNode[] {
  const n = uiReadCount(r, MAX_PANEL_CHILDREN, "panel child");
  const children: PanelNode[] = [];
  for (let i = 0; i < n; i++) children.push(readNode(r, depth + 1, counter));
  return children;
}

function readNode(r: BinReader, depth: number, counter: NodeCounter): PanelNode {
  enter(depth, counter);
  const tag = r.readU8();
  switch (tag) {
    case 1: {
      const id = readId(r, "panel node id");
      const title = readText(r, "window title");
      const w = uiReadF32(r, "window w");
      const h = uiReadF32(r, "window h");
      return { type: "window", id, title, w, h, children: readChildren(r, depth, counter) };
    }
    case 2: {
      const id = readId(r, "panel node id");
      const n = uiReadCount(r, MAX_PANEL_TABS, "tab");
      const tabs: string[] = [];
      for (let i = 0; i < n; i++) tabs.push(readText(r, "tab title"));
      return { type: "tab_bar", id, tabs, selected: r.readU16() };
    }
    case 3:
      return {
        type: "list",
        id: readId(r, "panel node id"),
        virtual_count: r.readU32(),
        search: r.readBool(),
        row_height: uiReadF32(r, "list row_height"),
      };
    case 4:
      return { type: "text_block", id: readId(r, "panel node id"), text: readText(r, "text block"), rgba: r.readU32() };
    case 5:
      return { type: "button", id: readId(r, "panel node id"), label: readText(r, "button label"), enabled: r.readBool() };
    case 6: {
      const id = readId(r, "panel node id");
      return { type: "row", id, children: readChildren(r, depth, counter) };
    }
    default:
      throw new RangeError(`invalid panel node discriminant ${tag}`);
  }
}

function writePanelRow(w: BinWriter, row: PanelRow): void {
  writeU32(w, row.index, "row index");
  writeText(w, row.text, "row text");
  w.writeOpt(row.sprite, (ww, s) => writeId(ww, s, "row sprite"));
  writeU32(w, row.rgba, "row rgba");
}

function readPanelRow(r: BinReader): PanelRow {
  const index = r.readU32();
  const text = readText(r, "row text");
  const sprite = r.readOpt((rr) => readId(rr, "row sprite")) ?? null;
  const rgba = r.readU32();
  return { index, text, sprite, rgba };
}

export function encodeOpenPanel(msg: OpenPanel): Uint8Array {
  return uiEncode((w) => writeId(w, msg.panel_id, "panel id"));
}

export function decodeOpenPanel(data: Uint8Array): OpenPanel {
  return uiDecode(data, (r) => ({ panel_id: readId(r, "panel id") }));
}

export function encodeClosePanel(msg: ClosePanel): Uint8Array {
  return uiEncode((w) => writeId(w, msg.panel_id, "panel id"));
}

export function decodeClosePanel(data: Uint8Array): ClosePanel {
  return uiDecode(data, (r) => ({ panel_id: readId(r, "panel id") }));
}

export function encodeSetPanelTree(msg: SetPanelTree): Uint8Array {
  return uiEncode((w) => {
    writeId(w, msg.panel_id, "panel id");
    writeNode(w, msg.root, 1, { nodes: 0 });
  });
}

export function decodeSetPanelTree(data: Uint8Array): SetPanelTree {
  return uiDecode(data, (r) => {
    const panel_id = readId(r, "panel id");
    return { panel_id, root: readNode(r, 1, { nodes: 0 }) };
  });
}

export function encodeSetPanelRows(msg: SetPanelRows): Uint8Array {
  return uiEncode((w) => {
    writeId(w, msg.panel_id, "panel id");
    writeId(w, msg.list_id, "list id");
    uiWriteCount(w, msg.rows.length, MAX_PANEL_ROWS, "panel row");
    for (const row of msg.rows) writePanelRow(w, row);
  });
}

export function decodeSetPanelRows(data: Uint8Array): SetPanelRows {
  return uiDecode(data, (r) => {
    const panel_id = readId(r, "panel id");
    const list_id = readId(r, "list id");
    const n = uiReadCount(r, MAX_PANEL_ROWS, "panel row");
    const rows: PanelRow[] = [];
    for (let i = 0; i < n; i++) rows.push(readPanelRow(r));
    return { panel_id, list_id, rows };
  });
}

export function encodePanelEvent(msg: PanelEvent): Uint8Array {
  return uiEncode((w) => {
    writeId(w, msg.panel_id, "panel id");
    const k = msg.kind;
    switch (k.type) {
      case "button_click":
        w.writeU8(1);
        writeId(w, k.node_id, "node id");
        return;
      case "tab_select":
        w.writeU8(2);
        writeId(w, k.node_id, "node id");
        writeU16(w, k.index, "tab index");
        return;
      case "list_scroll":
        w.writeU8(3);
        writeId(w, k.node_id, "node id");
        writeU32(w, k.first_visible, "list first_visible");
        return;
      case "list_select":
        w.writeU8(4);
        writeId(w, k.node_id, "node id");
        writeU32(w, k.index, "list index");
        return;
      case "search_change":
        w.writeU8(5);
        writeId(w, k.node_id, "node id");
        writeText(w, k.text, "search text");
        return;
      case "close":
        w.writeU8(6);
        return;
      default: {
        const unknown: never = k;
        throw new RangeError(`invalid panel event ${JSON.stringify(unknown)}`);
      }
    }
  });
}

export function decodePanelEvent(data: Uint8Array): PanelEvent {
  return uiDecode(data, (r) => {
    const panel_id = readId(r, "panel id");
    const tag = r.readU8();
    let kind: PanelEventKind;
    switch (tag) {
      case 1:
        kind = { type: "button_click", node_id: readId(r, "node id") };
        break;
      case 2:
        kind = { type: "tab_select", node_id: readId(r, "node id"), index: r.readU16() };
        break;
      case 3:
        kind = { type: "list_scroll", node_id: readId(r, "node id"), first_visible: r.readU32() };
        break;
      case 4:
        kind = { type: "list_select", node_id: readId(r, "node id"), index: r.readU32() };
        break;
      case 5:
        kind = { type: "search_change", node_id: readId(r, "node id"), text: readText(r, "search text") };
        break;
      case 6:
        kind = { type: "close" };
        break;
      default:
        throw new RangeError(`invalid panel event discriminant ${tag}`);
    }
    return { panel_id, kind };
  });
}

// ---------------------------------------------------------------------------
// Service helpers (synchronous `dispatch_hook` calls)
// ---------------------------------------------------------------------------

/** Open panel `panel_id`; `false` when the host rejected the call. */
export function panelOpen(host: UiServiceHost, panel_id: string): boolean {
  return host.dispatchHook(SVC_UI_PANEL_OPEN, encodeOpenPanel({ panel_id })) !== null;
}

/** Close panel `panel_id`; `false` when the host rejected the call. */
export function panelClose(host: UiServiceHost, panel_id: string): boolean {
  return host.dispatchHook(SVC_UI_PANEL_CLOSE, encodeClosePanel({ panel_id })) !== null;
}

/** Replace the whole tree of `panel_id`; `false` when the host rejected the call. */
export function panelSetTree(host: UiServiceHost, panel_id: string, root: PanelNode): boolean {
  return host.dispatchHook(SVC_UI_PANEL_SET_TREE, encodeSetPanelTree({ panel_id, root })) !== null;
}

/** Materialise rows of the virtual list `list_id`; `false` when the host rejected the call. */
export function panelSetRows(host: UiServiceHost, panel_id: string, list_id: string, rows: PanelRow[]): boolean {
  return host.dispatchHook(SVC_UI_PANEL_SET_ROWS, encodeSetPanelRows({ panel_id, list_id, rows })) !== null;
}
