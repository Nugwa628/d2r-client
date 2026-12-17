//! Typed declarative panel trees, panel events, `mod:ui.panel.*` service wrappers and the `ui.panel.event` hook helper.
//!
//! Panels share the `UiAbiV1` binary framing and hard caps of [`crate::hud`]; the tree is validated
//! against [`MAX_PANEL_NODES`], [`MAX_PANEL_DEPTH`], [`MAX_PANEL_CHILDREN`] and [`MAX_PANEL_TABS`]
//! on both encode and decode.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::abi::host_call_service;
use crate::binary::{BinReader, BinWriter};
use crate::hud::{
    UiAbiCodec, bad_tag, get_count, get_f32, get_id, get_opt, get_text, json, put_count, put_f32,
    put_id, put_opt, put_text,
};

pub use crate::hud::JsonCodec;

/// Maximum number of nodes in one panel tree.
pub const MAX_PANEL_NODES: usize = 1024;
/// Maximum nesting depth of a panel tree (root = depth 1).
pub const MAX_PANEL_DEPTH: usize = 8;
/// Maximum number of children of one container node.
pub const MAX_PANEL_CHILDREN: usize = 256;
/// Maximum number of tabs in one [`PanelNode::TabBar`].
pub const MAX_PANEL_TABS: usize = 32;
/// Maximum number of rows in one `set_rows` request.
pub const MAX_PANEL_ROWS: usize = 1024;

pub const SVC_UI_PANEL_OPEN: &str = "mod:ui.panel.open";
pub const SVC_UI_PANEL_CLOSE: &str = "mod:ui.panel.close";
pub const SVC_UI_PANEL_SET_TREE: &str = "mod:ui.panel.set_tree";
pub const SVC_UI_PANEL_SET_ROWS: &str = "mod:ui.panel.set_rows";

pub const HOOK_UI_PANEL_EVENT: &str = "ui.panel.event";

type R<T> = Result<T, String>;

/// One node of a declarative panel tree.
#[derive(Clone, Debug, PartialEq)]
pub enum PanelNode {
    Window { id: String, title: String, w: f32, h: f32, children: Vec<PanelNode> },
    TabBar { id: String, tabs: Vec<String>, selected: u16 },
    List { id: String, virtual_count: u32, search: bool, row_height: f32 },
    TextBlock { id: String, text: String, rgba: u32 },
    Button { id: String, label: String, enabled: bool },
    Row { id: String, children: Vec<PanelNode> },
}

impl PanelNode {
    fn write(&self, w: &mut BinWriter, depth: usize, nodes: &mut usize) -> R<()> {
        if depth > MAX_PANEL_DEPTH {
            return Err(format!("panel tree deeper than {MAX_PANEL_DEPTH}"));
        }
        *nodes += 1;
        if *nodes > MAX_PANEL_NODES {
            return Err(format!("panel tree has more than {MAX_PANEL_NODES} nodes"));
        }
        match self {
            Self::Window { id, title, w: ww, h, children } => {
                w.write_u8(1);
                put_id(w, id, "panel node id")?;
                put_text(w, title, "window title")?;
                put_f32(w, *ww, "window w")?;
                put_f32(w, *h, "window h")?;
                put_count(w, children.len(), MAX_PANEL_CHILDREN, "panel child")?;
                children.iter().try_for_each(|c| c.write(w, depth + 1, nodes))
            }
            Self::TabBar { id, tabs, selected } => {
                w.write_u8(2);
                put_id(w, id, "panel node id")?;
                put_count(w, tabs.len(), MAX_PANEL_TABS, "tab")?;
                tabs.iter().try_for_each(|t| put_text(w, t, "tab title"))?;
                w.write_u16(*selected);
                Ok(())
            }
            Self::List { id, virtual_count, search, row_height } => {
                w.write_u8(3);
                put_id(w, id, "panel node id")?;
                w.write_u32(*virtual_count);
                w.write_bool(*search);
                put_f32(w, *row_height, "list row_height")
            }
            Self::TextBlock { id, text, rgba } => {
                w.write_u8(4);
                put_id(w, id, "panel node id")?;
                put_text(w, text, "text block")?;
                w.write_u32(*rgba);
                Ok(())
            }
            Self::Button { id, label, enabled } => {
                w.write_u8(5);
                put_id(w, id, "panel node id")?;
                put_text(w, label, "button label")?;
                w.write_bool(*enabled);
                Ok(())
            }
            Self::Row { id, children } => {
                w.write_u8(6);
                put_id(w, id, "panel node id")?;
                put_count(w, children.len(), MAX_PANEL_CHILDREN, "panel child")?;
                children.iter().try_for_each(|c| c.write(w, depth + 1, nodes))
            }
        }
    }

    fn read(r: &mut BinReader<'_>, depth: usize, nodes: &mut usize) -> R<Self> {
        if depth > MAX_PANEL_DEPTH {
            return Err(format!("panel tree deeper than {MAX_PANEL_DEPTH}"));
        }
        *nodes += 1;
        if *nodes > MAX_PANEL_NODES {
            return Err(format!("panel tree has more than {MAX_PANEL_NODES} nodes"));
        }
        let read_children = |r: &mut BinReader<'_>, nodes: &mut usize| -> R<Vec<PanelNode>> {
            let n = get_count(r, MAX_PANEL_CHILDREN, "panel child")?;
            (0..n).map(|_| PanelNode::read(r, depth + 1, nodes)).collect()
        };
        match r.read_u8()? {
            1 => Ok(Self::Window {
                id: get_id(r, "panel node id")?,
                title: get_text(r, "window title")?,
                w: get_f32(r, "window w")?,
                h: get_f32(r, "window h")?,
                children: read_children(r, nodes)?,
            }),
            2 => {
                let id = get_id(r, "panel node id")?;
                let n = get_count(r, MAX_PANEL_TABS, "tab")?;
                let tabs = (0..n).map(|_| get_text(r, "tab title")).collect::<R<Vec<_>>>()?;
                Ok(Self::TabBar { id, tabs, selected: r.read_u16()? })
            }
            3 => Ok(Self::List {
                id: get_id(r, "panel node id")?,
                virtual_count: r.read_u32()?,
                search: r.read_bool()?,
                row_height: get_f32(r, "list row_height")?,
            }),
            4 => Ok(Self::TextBlock {
                id: get_id(r, "panel node id")?,
                text: get_text(r, "text block")?,
                rgba: r.read_u32()?,
            }),
            5 => Ok(Self::Button {
                id: get_id(r, "panel node id")?,
                label: get_text(r, "button label")?,
                enabled: r.read_bool()?,
            }),
            6 => Ok(Self::Row { id: get_id(r, "panel node id")?, children: read_children(r, nodes)? }),
            other => Err(bad_tag("panel node", other)),
        }
    }
}

/// One materialised row of a virtual list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelRow {
    pub index: u32,
    pub text: String,
    pub sprite: Option<String>,
    pub rgba: u32,
}

impl PanelRow {
    fn write(&self, w: &mut BinWriter) -> R<()> {
        w.write_u32(self.index);
        put_text(w, &self.text, "row text")?;
        put_opt(w, &self.sprite, |w, s| put_id(w, s, "row sprite"))?;
        w.write_u32(self.rgba);
        Ok(())
    }

    fn read(r: &mut BinReader<'_>) -> R<Self> {
        Ok(Self {
            index: r.read_u32()?,
            text: get_text(r, "row text")?,
            sprite: get_opt(r, |r| get_id(r, "row sprite"))?,
            rgba: r.read_u32()?,
        })
    }
}

/// `mod:ui.panel.open` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPanel {
    pub panel_id: String,
}

impl UiAbiCodec for OpenPanel {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_id(w, &self.panel_id, "panel id")
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        Ok(Self { panel_id: get_id(r, "panel id")? })
    }
}

/// `mod:ui.panel.close` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosePanel {
    pub panel_id: String,
}

impl UiAbiCodec for ClosePanel {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_id(w, &self.panel_id, "panel id")
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        Ok(Self { panel_id: get_id(r, "panel id")? })
    }
}

/// `mod:ui.panel.set_tree` request: replaces the whole tree of `panel_id`.
#[derive(Clone, Debug, PartialEq)]
pub struct SetPanelTree {
    pub panel_id: String,
    pub root: PanelNode,
}

impl UiAbiCodec for SetPanelTree {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_id(w, &self.panel_id, "panel id")?;
        self.root.write(w, 1, &mut 0)
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        let panel_id = get_id(r, "panel id")?;
        let root = PanelNode::read(r, 1, &mut 0)?;
        Ok(Self { panel_id, root })
    }
}

/// `mod:ui.panel.set_rows` request: materialises rows of the virtual list `list_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetPanelRows {
    pub panel_id: String,
    pub list_id: String,
    pub rows: Vec<PanelRow>,
}

impl UiAbiCodec for SetPanelRows {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_id(w, &self.panel_id, "panel id")?;
        put_id(w, &self.list_id, "list id")?;
        put_count(w, self.rows.len(), MAX_PANEL_ROWS, "panel row")?;
        self.rows.iter().try_for_each(|row| row.write(w))
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        let panel_id = get_id(r, "panel id")?;
        let list_id = get_id(r, "list id")?;
        let n = get_count(r, MAX_PANEL_ROWS, "panel row")?;
        let rows = (0..n).map(|_| PanelRow::read(r)).collect::<R<Vec<_>>>()?;
        Ok(Self { panel_id, list_id, rows })
    }
}

/// What happened inside a panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelEventKind {
    ButtonClick { node_id: String },
    TabSelect { node_id: String, index: u16 },
    ListScroll { node_id: String, first_visible: u32 },
    ListSelect { node_id: String, index: u32 },
    SearchChange { node_id: String, text: String },
    Close,
}

/// A user interaction in panel `panel_id`, delivered through the `ui.panel.event` hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelEvent {
    pub panel_id: String,
    pub kind: PanelEventKind,
}

impl UiAbiCodec for PanelEvent {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_id(w, &self.panel_id, "panel id")?;
        match &self.kind {
            PanelEventKind::ButtonClick { node_id } => {
                w.write_u8(1);
                put_id(w, node_id, "node id")
            }
            PanelEventKind::TabSelect { node_id, index } => {
                w.write_u8(2);
                put_id(w, node_id, "node id")?;
                w.write_u16(*index);
                Ok(())
            }
            PanelEventKind::ListScroll { node_id, first_visible } => {
                w.write_u8(3);
                put_id(w, node_id, "node id")?;
                w.write_u32(*first_visible);
                Ok(())
            }
            PanelEventKind::ListSelect { node_id, index } => {
                w.write_u8(4);
                put_id(w, node_id, "node id")?;
                w.write_u32(*index);
                Ok(())
            }
            PanelEventKind::SearchChange { node_id, text } => {
                w.write_u8(5);
                put_id(w, node_id, "node id")?;
                put_text(w, text, "search text")
            }
            PanelEventKind::Close => {
                w.write_u8(6);
                Ok(())
            }
        }
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        let panel_id = get_id(r, "panel id")?;
        let kind = match r.read_u8()? {
            1 => PanelEventKind::ButtonClick { node_id: get_id(r, "node id")? },
            2 => PanelEventKind::TabSelect { node_id: get_id(r, "node id")?, index: r.read_u16()? },
            3 => PanelEventKind::ListScroll { node_id: get_id(r, "node id")?, first_visible: r.read_u32()? },
            4 => PanelEventKind::ListSelect { node_id: get_id(r, "node id")?, index: r.read_u32()? },
            5 => PanelEventKind::SearchChange { node_id: get_id(r, "node id")?, text: get_text(r, "search text")? },
            6 => PanelEventKind::Close,
            other => return Err(bad_tag("panel event", other)),
        };
        Ok(Self { panel_id, kind })
    }
}

/// Calls `mod:ui.panel.open`.
pub fn open_panel(panel_id: &str) -> R<()> {
    host_call_service(SVC_UI_PANEL_OPEN, &OpenPanel { panel_id: panel_id.to_owned() }.encode()?).map(drop)
}

/// Calls `mod:ui.panel.close`.
pub fn close_panel(panel_id: &str) -> R<()> {
    host_call_service(SVC_UI_PANEL_CLOSE, &ClosePanel { panel_id: panel_id.to_owned() }.encode()?).map(drop)
}

/// Calls `mod:ui.panel.set_tree`, replacing the whole tree of the panel.
pub fn set_panel_tree(tree: &SetPanelTree) -> R<()> {
    host_call_service(SVC_UI_PANEL_SET_TREE, &tree.encode()?).map(drop)
}

/// Calls `mod:ui.panel.set_rows`, materialising rows of a virtual list.
pub fn set_panel_rows(rows: &SetPanelRows) -> R<()> {
    host_call_service(SVC_UI_PANEL_SET_ROWS, &rows.encode()?).map(drop)
}

/// Payload of the `ui.panel.event` hook: `{"event": {"panel_id": .., "kind": {"type": .., ..}}}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiPanelEventPayload {
    pub event: PanelEvent,
}

impl JsonCodec for PanelEventKind {
    fn to_json_value(&self) -> json::Value {
        use json::Value;
        match self {
            Self::ButtonClick { node_id } => {
                Value::object([("type", "button_click".into()), ("node_id", node_id.as_str().into())])
            }
            Self::TabSelect { node_id, index } => Value::object([
                ("type", "tab_select".into()),
                ("node_id", node_id.as_str().into()),
                ("index", (*index).into()),
            ]),
            Self::ListScroll { node_id, first_visible } => Value::object([
                ("type", "list_scroll".into()),
                ("node_id", node_id.as_str().into()),
                ("first_visible", (*first_visible).into()),
            ]),
            Self::ListSelect { node_id, index } => Value::object([
                ("type", "list_select".into()),
                ("node_id", node_id.as_str().into()),
                ("index", (*index).into()),
            ]),
            Self::SearchChange { node_id, text } => Value::object([
                ("type", "search_change".into()),
                ("node_id", node_id.as_str().into()),
                ("text", text.as_str().into()),
            ]),
            Self::Close => Value::object([("type", "close".into())]),
        }
    }

    fn from_json_value(v: &json::Value) -> R<Self> {
        let node_id = || v.field("node_id")?.to_string_owned();
        match v.field("type")?.to_string_owned()?.as_str() {
            "button_click" => Ok(Self::ButtonClick { node_id: node_id()? }),
            "tab_select" => Ok(Self::TabSelect { node_id: node_id()?, index: v.field("index")?.to_uint()? }),
            "list_scroll" => {
                Ok(Self::ListScroll { node_id: node_id()?, first_visible: v.field("first_visible")?.to_uint()? })
            }
            "list_select" => Ok(Self::ListSelect { node_id: node_id()?, index: v.field("index")?.to_uint()? }),
            "search_change" => {
                Ok(Self::SearchChange { node_id: node_id()?, text: v.field("text")?.to_string_owned()? })
            }
            "close" => Ok(Self::Close),
            other => Err(format!("unknown panel event type `{other}`")),
        }
    }
}

impl JsonCodec for PanelEvent {
    fn to_json_value(&self) -> json::Value {
        json::Value::object([
            ("panel_id", self.panel_id.as_str().into()),
            ("kind", self.kind.to_json_value()),
        ])
    }

    fn from_json_value(v: &json::Value) -> R<Self> {
        Ok(Self { panel_id: v.field("panel_id")?.to_string_owned()?, kind: PanelEventKind::from_json_value(v.field("kind")?)? })
    }
}

impl JsonCodec for UiPanelEventPayload {
    fn to_json_value(&self) -> json::Value {
        json::Value::object([("event", self.event.to_json_value())])
    }

    fn from_json_value(v: &json::Value) -> R<Self> {
        Ok(Self { event: PanelEvent::from_json_value(v.field("event")?)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::{MAX_ID_BYTES, MAX_TEXT_BYTES};
    use alloc::vec;

    /// Golden fixtures copied byte-for-byte from the authoritative `UiAbiV1` spec (`ui_abi::golden`).
    mod golden {
        pub const SET_PANEL_TREE_BYTES: &[u8] = &[
            0x01, 0x01, 0x00, 0x70, 0x01, 0x01, 0x00, 0x77, 0x01, 0x00, 0x54, 0x00,
            0x00, 0x96, 0x43, 0x00, 0x00, 0x48, 0x43, 0x03, 0x00, 0x02, 0x04, 0x00,
            0x74, 0x61, 0x62, 0x73, 0x02, 0x00, 0x01, 0x00, 0x41, 0x01, 0x00, 0x42,
            0x01, 0x00, 0x03, 0x01, 0x00, 0x6C, 0xA0, 0x86, 0x01, 0x00, 0x01, 0x00,
            0x00, 0x90, 0x41, 0x06, 0x01, 0x00, 0x72, 0x02, 0x00, 0x04, 0x01, 0x00,
            0x74, 0x02, 0x00, 0x68, 0x69, 0xFF, 0xFF, 0xFF, 0xFF, 0x05, 0x01, 0x00,
            0x62, 0x02, 0x00, 0x4F, 0x4B, 0x01,
        ];
        pub const SET_PANEL_ROWS_BYTES: &[u8] = &[
            0x01, 0x01, 0x00, 0x70, 0x01, 0x00, 0x6C, 0x02, 0x00, 0x05, 0x00, 0x00,
            0x00, 0x03, 0x00, 0x72, 0x6F, 0x77, 0x01, 0x02, 0x00, 0x69, 0x63, 0xFF,
            0xFF, 0xFF, 0xFF, 0x06, 0x00, 0x00, 0x00, 0x01, 0x00, 0x78, 0x00, 0x00,
            0x00, 0x00, 0x00,
        ];
        pub const PANEL_EVENT_BYTES: &[u8] = &[
            0x01, 0x01, 0x00, 0x70, 0x05, 0x01, 0x00, 0x6C, 0x03, 0x00, 0x61, 0x78,
            0x65,
        ];
    }

    fn s(v: &str) -> String {
        v.to_owned()
    }

    fn golden_tree() -> SetPanelTree {
        SetPanelTree {
            panel_id: s("p"),
            root: PanelNode::Window {
                id: s("w"),
                title: s("T"),
                w: 300.0,
                h: 200.0,
                children: vec![
                    PanelNode::TabBar { id: s("tabs"), tabs: vec![s("A"), s("B")], selected: 1 },
                    PanelNode::List { id: s("l"), virtual_count: 100_000, search: true, row_height: 18.0 },
                    PanelNode::Row {
                        id: s("r"),
                        children: vec![
                            PanelNode::TextBlock { id: s("t"), text: s("hi"), rgba: 0xFFFFFFFF },
                            PanelNode::Button { id: s("b"), label: s("OK"), enabled: true },
                        ],
                    },
                ],
            },
        }
    }

    fn golden_rows() -> SetPanelRows {
        SetPanelRows {
            panel_id: s("p"),
            list_id: s("l"),
            rows: vec![
                PanelRow { index: 5, text: s("row"), sprite: Some(s("ic")), rgba: 0xFFFFFFFF },
                PanelRow { index: 6, text: s("x"), sprite: None, rgba: 0 },
            ],
        }
    }

    fn golden_event() -> PanelEvent {
        PanelEvent { panel_id: s("p"), kind: PanelEventKind::SearchChange { node_id: s("l"), text: s("axe") } }
    }

    fn check_golden<T: UiAbiCodec + PartialEq + core::fmt::Debug>(value: &T, bytes: &[u8]) {
        assert_eq!(value.encode().unwrap(), bytes, "encode");
        assert_eq!(&T::decode(bytes).unwrap(), value, "decode");
    }

    #[test]
    fn golden_vectors_are_byte_exact_both_ways() {
        check_golden(&golden_tree(), golden::SET_PANEL_TREE_BYTES);
        check_golden(&golden_rows(), golden::SET_PANEL_ROWS_BYTES);
        check_golden(&golden_event(), golden::PANEL_EVENT_BYTES);
    }

    #[test]
    fn open_and_close_requests_match_the_clear_layer_framing() {
        assert_eq!(OpenPanel { panel_id: s("hud") }.encode().unwrap(), [0x01, 0x03, 0x00, b'h', b'u', b'd']);
        assert_eq!(ClosePanel::decode(&[0x01, 0x01, 0x00, b'p']).unwrap(), ClosePanel { panel_id: s("p") });
    }

    #[test]
    fn every_event_kind_round_trips_in_binary_and_json() {
        let kinds = [
            PanelEventKind::ButtonClick { node_id: s("b") },
            PanelEventKind::TabSelect { node_id: s("t"), index: 3 },
            PanelEventKind::ListScroll { node_id: s("l"), first_visible: 40 },
            PanelEventKind::ListSelect { node_id: s("l"), index: 7 },
            PanelEventKind::SearchChange { node_id: s("l"), text: s("axe") },
            PanelEventKind::Close,
        ];
        for kind in kinds {
            let ev = PanelEvent { panel_id: s("p"), kind };
            assert_eq!(PanelEvent::decode(&ev.encode().unwrap()).unwrap(), ev);
            assert_eq!(PanelEvent::from_json(&ev.to_json()).unwrap(), ev);
            let payload = UiPanelEventPayload { event: ev };
            assert_eq!(UiPanelEventPayload::from_json_bytes(&payload.to_json_bytes()).unwrap(), payload);
        }
    }

    #[test]
    fn panel_event_json_matches_the_serde_shape() {
        let payload = UiPanelEventPayload { event: golden_event() };
        assert_eq!(
            payload.to_json(),
            r#"{"event":{"panel_id":"p","kind":{"type":"search_change","node_id":"l","text":"axe"}}}"#
        );
        let close = UiPanelEventPayload { event: PanelEvent { panel_id: s("p"), kind: PanelEventKind::Close } };
        assert_eq!(close.to_json(), r#"{"event":{"panel_id":"p","kind":{"type":"close"}}}"#);
        assert!(UiPanelEventPayload::from_json(r#"{"event":{"panel_id":"p","kind":{"type":"nope"}}}"#).is_err());
        assert!(UiPanelEventPayload::from_json(r#"{"event":{"panel_id":"p","kind":{"type":"tab_select","node_id":"t","index":70000}}}"#).is_err());
    }

    #[test]
    fn tree_limits_apply_on_encode_and_decode() {
        let mut node = PanelNode::TextBlock { id: s("leaf"), text: s("x"), rgba: 0 };
        for depth in 0..MAX_PANEL_DEPTH {
            node = PanelNode::Row { id: format!("r{depth}"), children: vec![node] };
        }
        let too_deep = SetPanelTree { panel_id: s("p"), root: node };
        assert!(too_deep.encode().unwrap_err().contains("deeper"));
        let flat = |n: usize| SetPanelTree {
            panel_id: s("p"),
            root: PanelNode::Row {
                id: s("r"),
                children: (0..n).map(|i| PanelNode::Button { id: format!("b{i}"), label: s("x"), enabled: true }).collect(),
            },
        };
        assert!(flat(MAX_PANEL_CHILDREN).encode().is_ok());
        assert!(flat(MAX_PANEL_CHILDREN + 1).encode().is_err());
        let tabs = |n: usize| SetPanelTree {
            panel_id: s("p"),
            root: PanelNode::TabBar { id: s("t"), tabs: (0..n).map(|i| format!("{i}")).collect(), selected: 0 },
        };
        assert!(tabs(MAX_PANEL_TABS).encode().is_ok());
        assert!(tabs(MAX_PANEL_TABS + 1).encode().is_err());
        let rows = |n: usize| SetPanelRows {
            panel_id: s("p"),
            list_id: s("l"),
            rows: (0..n).map(|i| PanelRow { index: i as u32, text: s("x"), sprite: None, rgba: 0 }).collect(),
        };
        assert!(rows(MAX_PANEL_ROWS).encode().is_ok());
        assert!(rows(MAX_PANEL_ROWS + 1).encode().is_err());
        assert!(SetPanelRows::decode(&[0x01, 0x01, 0x00, b'p', 0x01, 0x00, b'l', 0x01, 0x04]).is_err(), "count above cap");
        let long = "x".repeat(MAX_TEXT_BYTES + 1);
        assert!(OpenPanel { panel_id: "i".repeat(MAX_ID_BYTES + 1) }.encode().is_err());
        assert!(PanelEvent { panel_id: s("p"), kind: PanelEventKind::SearchChange { node_id: s("l"), text: long } }
            .encode()
            .is_err());
    }

    #[test]
    fn decode_rejects_truncation_trailing_bytes_and_bad_tags() {
        for cut in 0..golden::SET_PANEL_TREE_BYTES.len() {
            assert!(SetPanelTree::decode(&golden::SET_PANEL_TREE_BYTES[..cut]).is_err(), "cut at {cut}");
        }
        let mut trailing = golden::PANEL_EVENT_BYTES.to_vec();
        trailing.push(0);
        assert!(PanelEvent::decode(&trailing).is_err());
        let mut tag = golden::PANEL_EVENT_BYTES.to_vec();
        tag[4] = 9;
        assert!(PanelEvent::decode(&tag).unwrap_err().contains("panel event"));
        let mut node_tag = golden::SET_PANEL_TREE_BYTES.to_vec();
        node_tag[4] = 9;
        assert!(SetPanelTree::decode(&node_tag).unwrap_err().contains("panel node"));
    }

    #[test]
    fn service_wrappers_validate_before_calling_the_host() {
        assert!(open_panel(&"i".repeat(MAX_ID_BYTES + 1)).unwrap_err().contains("panel id"));
        assert!(open_panel("p").unwrap_err().contains(SVC_UI_PANEL_OPEN));
        assert!(close_panel("p").unwrap_err().contains(SVC_UI_PANEL_CLOSE));
        assert!(set_panel_tree(&golden_tree()).unwrap_err().contains(SVC_UI_PANEL_SET_TREE));
        assert!(set_panel_rows(&golden_rows()).unwrap_err().contains(SVC_UI_PANEL_SET_ROWS));
    }
}
