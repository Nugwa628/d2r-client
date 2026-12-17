//! Typed `UiAbiV1` HUD layer builders, binary codecs, host service wrappers and hook payload helpers.
//!
//! Every UI ABI message is `[ui_abi_ver: u8 = 1]` plus a service-specific body in the SDK's
//! little-endian binary idioms. Hard caps are enforced on encode and decode before any allocation
//! sized by an untrusted count. The `hud.tick`, `input.action`, `input.pad` and `ui.subtitle` hook
//! payloads are JSON and are handled through [`json::JsonCodec`].

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::abi::host_call_service;
use crate::binary::{BinReader, BinWriter};

pub use self::json::JsonCodec;

/// Version written as byte 0 of every UI ABI message.
pub const UI_ABI_VERSION: u8 = 1;

pub const MAX_LAYER_COMMANDS: usize = 4096;
pub const MAX_FLOATS: usize = 256;
pub const MAX_TEXT_BYTES: usize = 256;
pub const MAX_ID_BYTES: usize = 128;
pub const MAX_ICON_SLOTS: usize = 256;
pub const MAX_QUERY_UNITS: usize = 1024;
pub const MAX_ACTIVE_STATES: usize = 256;

pub const SVC_HUD_SET_LAYER: &str = "mod:hud.set_layer";
pub const SVC_HUD_CLEAR_LAYER: &str = "mod:hud.clear_layer";
pub const SVC_HUD_SPAWN_FLOAT: &str = "mod:hud.spawn_float";
pub const SVC_HUD_QUERY_UNITS: &str = "mod:hud.query_units";
pub const SVC_HUD_QUERY_HERO: &str = "mod:hud.query_hero";
pub const SVC_AUTOMAP_QUERY_EXPLORED: &str = "mod:automap.query_explored";

pub const HOOK_HUD_TICK: &str = "hud.tick";
pub const HOOK_INPUT_ACTION: &str = "input.action";
pub const HOOK_INPUT_PAD: &str = "input.pad";
pub const HOOK_UI_SUBTITLE: &str = "ui.subtitle";

type R<T> = Result<T, String>;

pub(crate) fn put_f32(w: &mut BinWriter, v: f32, what: &str) -> R<()> {
    if !v.is_finite() {
        return Err(format!("{what} must be finite"));
    }
    w.write_f32(v);
    Ok(())
}

pub(crate) fn get_f32(r: &mut BinReader<'_>, what: &str) -> R<f32> {
    let v = r.read_f32()?;
    if !v.is_finite() {
        return Err(format!("{what} must be finite"));
    }
    Ok(v)
}

fn put_str(w: &mut BinWriter, s: &str, cap: usize, what: &str) -> R<()> {
    if s.len() > cap {
        return Err(format!("{what} is {} bytes (max {cap})", s.len()));
    }
    w.write_str(s)
}

fn get_str(r: &mut BinReader<'_>, cap: usize, what: &str) -> R<String> {
    let len = usize::from(r.read_u16()?);
    if len > cap {
        return Err(format!("{what} is {len} bytes (max {cap})"));
    }
    let bytes = r.read_raw(len)?;
    core::str::from_utf8(bytes)
        .map(ToOwned::to_owned)
        .map_err(|e| format!("{what} is not valid UTF-8: {e}"))
}

pub(crate) fn put_text(w: &mut BinWriter, s: &str, what: &str) -> R<()> {
    put_str(w, s, MAX_TEXT_BYTES, what)
}

pub(crate) fn get_text(r: &mut BinReader<'_>, what: &str) -> R<String> {
    get_str(r, MAX_TEXT_BYTES, what)
}

pub(crate) fn put_id(w: &mut BinWriter, s: &str, what: &str) -> R<()> {
    put_str(w, s, MAX_ID_BYTES, what)
}

pub(crate) fn get_id(r: &mut BinReader<'_>, what: &str) -> R<String> {
    get_str(r, MAX_ID_BYTES, what)
}

pub(crate) fn put_count(w: &mut BinWriter, n: usize, cap: usize, what: &str) -> R<()> {
    if n > cap {
        return Err(format!("{what} count {n} exceeds max {cap}"));
    }
    w.write_u16(n as u16);
    Ok(())
}

pub(crate) fn get_count(r: &mut BinReader<'_>, cap: usize, what: &str) -> R<usize> {
    let n = usize::from(r.read_u16()?);
    if n > cap {
        return Err(format!("{what} count {n} exceeds max {cap}"));
    }
    Ok(n)
}

pub(crate) fn put_opt<T>(
    w: &mut BinWriter,
    v: &Option<T>,
    put: impl FnOnce(&mut BinWriter, &T) -> R<()>,
) -> R<()> {
    match v {
        Some(inner) => {
            w.write_bool(true);
            put(w, inner)
        }
        None => {
            w.write_bool(false);
            Ok(())
        }
    }
}

pub(crate) fn get_opt<T>(
    r: &mut BinReader<'_>,
    get: impl FnOnce(&mut BinReader<'_>) -> R<T>,
) -> R<Option<T>> {
    if r.read_bool()? { get(r).map(Some) } else { Ok(None) }
}

pub(crate) fn bad_tag(what: &str, tag: u8) -> String {
    format!("invalid {what} discriminant {tag}")
}

fn read_header(r: &mut BinReader<'_>) -> R<()> {
    let ver = r.read_u8()?;
    if ver != UI_ABI_VERSION {
        return Err(format!("unsupported UI ABI version {ver} (expected {UI_ABI_VERSION})"));
    }
    Ok(())
}

/// A version-prefixed UI ABI message with a canonical binary encoding.
pub trait UiAbiCodec: Sized {
    fn write_body(&self, w: &mut BinWriter) -> R<()>;
    fn read_body(r: &mut BinReader<'_>) -> R<Self>;

    /// Encodes `[UI_ABI_VERSION]` + body, enforcing every hard cap.
    fn encode(&self) -> R<Vec<u8>> {
        let mut w = BinWriter::new();
        w.write_u8(UI_ABI_VERSION);
        self.write_body(&mut w)?;
        Ok(w.into_bytes())
    }

    /// Decodes a message, rejecting wrong versions, truncation, bad tags, cap overruns and trailing bytes.
    fn decode(data: &[u8]) -> R<Self> {
        let mut r = BinReader::new(data);
        read_header(&mut r)?;
        let v = Self::read_body(&mut r)?;
        r.finish()?;
        Ok(v)
    }
}

/// Layout anchor: nine screen points followed by six named UI rectangles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Anchor {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
    AutomapInfo,
    Inventory,
    Stash,
    Vendor,
    Character,
    Belt,
}

impl Anchor {
    pub const ALL: [Anchor; 15] = [
        Anchor::TopLeft,
        Anchor::TopCenter,
        Anchor::TopRight,
        Anchor::MiddleLeft,
        Anchor::Center,
        Anchor::MiddleRight,
        Anchor::BottomLeft,
        Anchor::BottomCenter,
        Anchor::BottomRight,
        Anchor::AutomapInfo,
        Anchor::Inventory,
        Anchor::Stash,
        Anchor::Vendor,
        Anchor::Character,
        Anchor::Belt,
    ];

    pub fn to_tag(self) -> u8 {
        self as u8
    }

    pub fn from_tag(tag: u8) -> R<Self> {
        Self::ALL.get(usize::from(tag)).copied().ok_or_else(|| bad_tag("anchor", tag))
    }
}

/// An [`Anchor`] plus a pixel offset from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchoredPos {
    pub anchor: Anchor,
    pub dx: f32,
    pub dy: f32,
}

impl AnchoredPos {
    pub fn new(anchor: Anchor, dx: f32, dy: f32) -> Self {
        Self { anchor, dx, dy }
    }

    fn write(&self, w: &mut BinWriter) -> R<()> {
        w.write_u8(self.anchor.to_tag());
        put_f32(w, self.dx, "anchor dx")?;
        put_f32(w, self.dy, "anchor dy")
    }

    fn read(r: &mut BinReader<'_>) -> R<Self> {
        let anchor = Anchor::from_tag(r.read_u8()?)?;
        let dx = get_f32(r, "anchor dx")?;
        let dy = get_f32(r, "anchor dy")?;
        Ok(Self { anchor, dx, dy })
    }
}

/// Horizontal text alignment relative to the anchored position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

impl TextAlign {
    fn from_tag(tag: u8) -> R<Self> {
        match tag {
            0 => Ok(Self::Left),
            1 => Ok(Self::Center),
            2 => Ok(Self::Right),
            other => Err(bad_tag("text align", other)),
        }
    }
}

/// Slot fill order of an [`HudCommand::IconStrip`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripFill {
    RowMajor,
    ColMajor,
}

impl StripFill {
    fn from_tag(tag: u8) -> R<Self> {
        match tag {
            0 => Ok(Self::RowMajor),
            1 => Ok(Self::ColMajor),
            other => Err(bad_tag("strip fill", other)),
        }
    }
}

/// One slot of an icon strip (for example a buff icon with an expiry).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconSlot {
    pub sprite: String,
    pub label: String,
    pub expires_at_ms: Option<u64>,
    pub value: Option<String>,
}

impl IconSlot {
    fn write(&self, w: &mut BinWriter) -> R<()> {
        put_id(w, &self.sprite, "icon slot sprite")?;
        put_text(w, &self.label, "icon slot label")?;
        put_opt(w, &self.expires_at_ms, |w, v| {
            w.write_u64(*v);
            Ok(())
        })?;
        put_opt(w, &self.value, |w, v| put_text(w, v, "icon slot value"))
    }

    fn read(r: &mut BinReader<'_>) -> R<Self> {
        Ok(Self {
            sprite: get_id(r, "icon slot sprite")?,
            label: get_text(r, "icon slot label")?,
            expires_at_ms: get_opt(r, |r| r.read_u64())?,
            value: get_opt(r, |r| get_text(r, "icon slot value"))?,
        })
    }
}

/// When a unit health bar is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitBarMode {
    Damaged,
    Hovered,
    Always,
}

impl UnitBarMode {
    fn from_tag(tag: u8) -> R<Self> {
        match tag {
            0 => Ok(Self::Damaged),
            1 => Ok(Self::Hovered),
            2 => Ok(Self::Always),
            other => Err(bad_tag("unit bar mode", other)),
        }
    }
}

/// Declarative rule drawing health bars over units; `colours` is indexed by rarity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnitBarRule {
    pub mode: UnitBarMode,
    pub rarity_mask: u8,
    pub w: f32,
    pub h: f32,
    pub up: f32,
    pub colours: [u32; 6],
}

impl UnitBarRule {
    fn write(&self, w: &mut BinWriter) -> R<()> {
        w.write_u8(self.mode as u8);
        w.write_u8(self.rarity_mask);
        put_f32(w, self.w, "unit bar w")?;
        put_f32(w, self.h, "unit bar h")?;
        put_f32(w, self.up, "unit bar up")?;
        self.colours.iter().for_each(|c| w.write_u32(*c));
        Ok(())
    }

    fn read(r: &mut BinReader<'_>) -> R<Self> {
        let mode = UnitBarMode::from_tag(r.read_u8()?)?;
        let rarity_mask = r.read_u8()?;
        let w = get_f32(r, "unit bar w")?;
        let h = get_f32(r, "unit bar h")?;
        let up = get_f32(r, "unit bar up")?;
        let mut colours = [0u32; 6];
        for c in &mut colours {
            *c = r.read_u32()?;
        }
        Ok(Self { mode, rarity_mask, w, h, up, colours })
    }
}

/// Where a floating text is anchored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FloatAnchor {
    Unit { unit_id: u32 },
    World { x: f32, y: f32 },
}

/// Short-lived rising text (damage numbers, pickups).
#[derive(Clone, Debug, PartialEq)]
pub struct FloatText {
    pub anchor: FloatAnchor,
    pub text: String,
    pub rgba: u32,
    pub pt: f32,
    pub ttl_ms: u32,
    pub rise: f32,
}

impl FloatText {
    fn write(&self, w: &mut BinWriter) -> R<()> {
        match self.anchor {
            FloatAnchor::Unit { unit_id } => {
                w.write_u8(0);
                w.write_u32(unit_id);
            }
            FloatAnchor::World { x, y } => {
                w.write_u8(1);
                put_f32(w, x, "float world x")?;
                put_f32(w, y, "float world y")?;
            }
        }
        put_text(w, &self.text, "float text")?;
        w.write_u32(self.rgba);
        put_f32(w, self.pt, "float pt")?;
        w.write_u32(self.ttl_ms);
        put_f32(w, self.rise, "float rise")
    }

    fn read(r: &mut BinReader<'_>) -> R<Self> {
        let anchor = match r.read_u8()? {
            0 => FloatAnchor::Unit { unit_id: r.read_u32()? },
            1 => FloatAnchor::World { x: get_f32(r, "float world x")?, y: get_f32(r, "float world y")? },
            other => return Err(bad_tag("float anchor", other)),
        };
        Ok(Self {
            anchor,
            text: get_text(r, "float text")?,
            rgba: r.read_u32()?,
            pt: get_f32(r, "float pt")?,
            ttl_ms: r.read_u32()?,
            rise: get_f32(r, "float rise")?,
        })
    }
}

/// One retained draw command inside a HUD layer.
#[derive(Clone, Debug, PartialEq)]
pub enum HudCommand {
    Rect { pos: AnchoredPos, w: f32, h: f32, fill: u32, border: u32, border_width: f32 },
    Text { pos: AnchoredPos, text: String, rgba: u32, pt: f32, align: TextAlign },
    Sprite { pos: AnchoredPos, sheet: String, frame: u32, tint: u32, w: f32, h: f32 },
    Bar { pos: AnchoredPos, w: f32, h: f32, fraction: f32, fg: u32, bg: u32, border: u32 },
    IconStrip { pos: AnchoredPos, cols: u16, rows: u16, fill: StripFill, slots: Vec<IconSlot> },
    UnitBarRule(UnitBarRule),
    FloatText(FloatText),
}

impl HudCommand {
    fn write(&self, w: &mut BinWriter) -> R<()> {
        match self {
            Self::Rect { pos, w: rw, h, fill, border, border_width } => {
                w.write_u8(1);
                pos.write(w)?;
                put_f32(w, *rw, "rect w")?;
                put_f32(w, *h, "rect h")?;
                w.write_u32(*fill);
                w.write_u32(*border);
                put_f32(w, *border_width, "rect border_width")
            }
            Self::Text { pos, text, rgba, pt, align } => {
                w.write_u8(2);
                pos.write(w)?;
                put_text(w, text, "text")?;
                w.write_u32(*rgba);
                put_f32(w, *pt, "text pt")?;
                w.write_u8(*align as u8);
                Ok(())
            }
            Self::Sprite { pos, sheet, frame, tint, w: sw, h } => {
                w.write_u8(3);
                pos.write(w)?;
                put_id(w, sheet, "sprite sheet")?;
                w.write_u32(*frame);
                w.write_u32(*tint);
                put_f32(w, *sw, "sprite w")?;
                put_f32(w, *h, "sprite h")
            }
            Self::Bar { pos, w: bw, h, fraction, fg, bg, border } => {
                w.write_u8(4);
                pos.write(w)?;
                put_f32(w, *bw, "bar w")?;
                put_f32(w, *h, "bar h")?;
                put_f32(w, *fraction, "bar fraction")?;
                w.write_u32(*fg);
                w.write_u32(*bg);
                w.write_u32(*border);
                Ok(())
            }
            Self::IconStrip { pos, cols, rows, fill, slots } => {
                w.write_u8(5);
                pos.write(w)?;
                w.write_u16(*cols);
                w.write_u16(*rows);
                w.write_u8(*fill as u8);
                put_count(w, slots.len(), MAX_ICON_SLOTS, "icon strip slot")?;
                slots.iter().try_for_each(|s| s.write(w))
            }
            Self::UnitBarRule(rule) => {
                w.write_u8(6);
                rule.write(w)
            }
            Self::FloatText(f) => {
                w.write_u8(7);
                f.write(w)
            }
        }
    }

    fn read(r: &mut BinReader<'_>) -> R<Self> {
        match r.read_u8()? {
            1 => Ok(Self::Rect {
                pos: AnchoredPos::read(r)?,
                w: get_f32(r, "rect w")?,
                h: get_f32(r, "rect h")?,
                fill: r.read_u32()?,
                border: r.read_u32()?,
                border_width: get_f32(r, "rect border_width")?,
            }),
            2 => Ok(Self::Text {
                pos: AnchoredPos::read(r)?,
                text: get_text(r, "text")?,
                rgba: r.read_u32()?,
                pt: get_f32(r, "text pt")?,
                align: TextAlign::from_tag(r.read_u8()?)?,
            }),
            3 => Ok(Self::Sprite {
                pos: AnchoredPos::read(r)?,
                sheet: get_id(r, "sprite sheet")?,
                frame: r.read_u32()?,
                tint: r.read_u32()?,
                w: get_f32(r, "sprite w")?,
                h: get_f32(r, "sprite h")?,
            }),
            4 => Ok(Self::Bar {
                pos: AnchoredPos::read(r)?,
                w: get_f32(r, "bar w")?,
                h: get_f32(r, "bar h")?,
                fraction: get_f32(r, "bar fraction")?,
                fg: r.read_u32()?,
                bg: r.read_u32()?,
                border: r.read_u32()?,
            }),
            5 => {
                let pos = AnchoredPos::read(r)?;
                let cols = r.read_u16()?;
                let rows = r.read_u16()?;
                let fill = StripFill::from_tag(r.read_u8()?)?;
                let n = get_count(r, MAX_ICON_SLOTS, "icon strip slot")?;
                let slots = (0..n).map(|_| IconSlot::read(r)).collect::<R<Vec<_>>>()?;
                Ok(Self::IconStrip { pos, cols, rows, fill, slots })
            }
            6 => Ok(Self::UnitBarRule(UnitBarRule::read(r)?)),
            7 => Ok(Self::FloatText(FloatText::read(r)?)),
            other => Err(bad_tag("hud command", other)),
        }
    }
}

/// `mod:hud.set_layer` request: replaces the retained layer `layer_id` with `commands`.
#[derive(Clone, Debug, PartialEq)]
pub struct SetLayer {
    pub layer_id: String,
    pub commands: Vec<HudCommand>,
}

impl UiAbiCodec for SetLayer {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_id(w, &self.layer_id, "layer id")?;
        put_count(w, self.commands.len(), MAX_LAYER_COMMANDS, "layer command")?;
        self.commands.iter().try_for_each(|c| c.write(w))
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        let layer_id = get_id(r, "layer id")?;
        let n = get_count(r, MAX_LAYER_COMMANDS, "layer command")?;
        let commands = (0..n).map(|_| HudCommand::read(r)).collect::<R<Vec<_>>>()?;
        Ok(Self { layer_id, commands })
    }
}

/// `mod:hud.clear_layer` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearLayer {
    pub layer_id: String,
}

impl UiAbiCodec for ClearLayer {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_id(w, &self.layer_id, "layer id")
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        Ok(Self { layer_id: get_id(r, "layer id")? })
    }
}

/// `mod:hud.spawn_float` request: a single float is a batch of one.
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnFloats {
    pub floats: Vec<FloatText>,
}

impl SpawnFloats {
    pub fn single(float: FloatText) -> Self {
        Self { floats: vec![float] }
    }
}

impl UiAbiCodec for SpawnFloats {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_count(w, self.floats.len(), MAX_FLOATS, "float")?;
        self.floats.iter().try_for_each(|f| f.write(w))
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        let n = get_count(r, MAX_FLOATS, "float")?;
        let floats = (0..n).map(|_| FloatText::read(r)).collect::<R<Vec<_>>>()?;
        Ok(Self { floats })
    }
}

/// `mod:hud.query_units` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryUnitsRequest {
    pub max_units: u16,
    pub include_corpses: bool,
    pub hovered_only: bool,
}

impl UiAbiCodec for QueryUnitsRequest {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        if usize::from(self.max_units) > MAX_QUERY_UNITS {
            return Err(format!("max_units {} exceeds max {MAX_QUERY_UNITS}", self.max_units));
        }
        w.write_u16(self.max_units);
        w.write_bool(self.include_corpses);
        w.write_bool(self.hovered_only);
        Ok(())
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        let max_units = r.read_u16()?;
        if usize::from(max_units) > MAX_QUERY_UNITS {
            return Err(format!("max_units {max_units} exceeds max {MAX_QUERY_UNITS}"));
        }
        Ok(Self { max_units, include_corpses: r.read_bool()?, hovered_only: r.read_bool()? })
    }
}

/// One unit as seen by the HUD; `flags` uses the `WORLD_UNIT_FLAG_*` bits of [`crate::binary`].
#[derive(Clone, Debug, PartialEq)]
pub struct HudUnitSnapshot {
    pub unit_id: u32,
    pub unit_type: u8,
    pub class_id: u16,
    pub rarity: u8,
    pub flags: u8,
    pub hp: i32,
    pub max_hp: i32,
    pub world_x: i32,
    pub world_y: i32,
    pub screen_x: f32,
    pub screen_y: f32,
    pub hovered: bool,
    pub name: String,
}

impl HudUnitSnapshot {
    fn write(&self, w: &mut BinWriter) -> R<()> {
        w.write_u32(self.unit_id);
        w.write_u8(self.unit_type);
        w.write_u16(self.class_id);
        w.write_u8(self.rarity);
        w.write_u8(self.flags);
        w.write_i32(self.hp);
        w.write_i32(self.max_hp);
        w.write_i32(self.world_x);
        w.write_i32(self.world_y);
        put_f32(w, self.screen_x, "unit screen_x")?;
        put_f32(w, self.screen_y, "unit screen_y")?;
        w.write_bool(self.hovered);
        put_text(w, &self.name, "unit name")
    }

    fn read(r: &mut BinReader<'_>) -> R<Self> {
        Ok(Self {
            unit_id: r.read_u32()?,
            unit_type: r.read_u8()?,
            class_id: r.read_u16()?,
            rarity: r.read_u8()?,
            flags: r.read_u8()?,
            hp: r.read_i32()?,
            max_hp: r.read_i32()?,
            world_x: r.read_i32()?,
            world_y: r.read_i32()?,
            screen_x: get_f32(r, "unit screen_x")?,
            screen_y: get_f32(r, "unit screen_y")?,
            hovered: r.read_bool()?,
            name: get_text(r, "unit name")?,
        })
    }
}

/// `mod:hud.query_units` response.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryUnitsResponse {
    pub units: Vec<HudUnitSnapshot>,
}

impl UiAbiCodec for QueryUnitsResponse {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        put_count(w, self.units.len(), MAX_QUERY_UNITS, "unit")?;
        self.units.iter().try_for_each(|u| u.write(w))
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        let n = get_count(r, MAX_QUERY_UNITS, "unit")?;
        let units = (0..n).map(|_| HudUnitSnapshot::read(r)).collect::<R<Vec<_>>>()?;
        Ok(Self { units })
    }
}

/// `mod:hud.query_hero` request (empty body).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueryHeroRequest;

impl UiAbiCodec for QueryHeroRequest {
    fn write_body(&self, _w: &mut BinWriter) -> R<()> {
        Ok(())
    }

    fn read_body(_r: &mut BinReader<'_>) -> R<Self> {
        Ok(Self)
    }
}

/// `mod:hud.query_hero` response: the local player's vitals and position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HudHeroSnapshot {
    pub unit_id: u32,
    pub class_id: u8,
    pub level: u16,
    pub hp: i32,
    pub max_hp: i32,
    pub mp: i32,
    pub max_mp: i32,
    pub stamina: i32,
    pub max_stamina: i32,
    pub world_x: i32,
    pub world_y: i32,
    pub area_id: u32,
    pub flags: u32,
    pub active_states: Vec<u16>,
}

impl UiAbiCodec for HudHeroSnapshot {
    fn write_body(&self, w: &mut BinWriter) -> R<()> {
        w.write_u32(self.unit_id);
        w.write_u8(self.class_id);
        w.write_u16(self.level);
        w.write_i32(self.hp);
        w.write_i32(self.max_hp);
        w.write_i32(self.mp);
        w.write_i32(self.max_mp);
        w.write_i32(self.stamina);
        w.write_i32(self.max_stamina);
        w.write_i32(self.world_x);
        w.write_i32(self.world_y);
        w.write_u32(self.area_id);
        w.write_u32(self.flags);
        put_count(w, self.active_states.len(), MAX_ACTIVE_STATES, "active state")?;
        self.active_states.iter().for_each(|s| w.write_u16(*s));
        Ok(())
    }

    fn read_body(r: &mut BinReader<'_>) -> R<Self> {
        let unit_id = r.read_u32()?;
        let class_id = r.read_u8()?;
        let level = r.read_u16()?;
        let hp = r.read_i32()?;
        let max_hp = r.read_i32()?;
        let mp = r.read_i32()?;
        let max_mp = r.read_i32()?;
        let stamina = r.read_i32()?;
        let max_stamina = r.read_i32()?;
        let world_x = r.read_i32()?;
        let world_y = r.read_i32()?;
        let area_id = r.read_u32()?;
        let flags = r.read_u32()?;
        let n = get_count(r, MAX_ACTIVE_STATES, "active state")?;
        let active_states = (0..n).map(|_| r.read_u16()).collect::<R<Vec<_>>>()?;
        Ok(Self {
            unit_id,
            class_id,
            level,
            hp,
            max_hp,
            mp,
            max_mp,
            stamina,
            max_stamina,
            world_x,
            world_y,
            area_id,
            flags,
            active_states,
        })
    }
}

/// `mod:automap.query_explored` response: `[abi_ver=1][level_id: u32][explored: u32][total: u32]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutomapExplored {
    pub level_id: u32,
    pub explored: u32,
    pub total: u32,
}

impl AutomapExplored {
    /// Decodes the 13-byte response; the automap ABI shares byte 0 with [`UI_ABI_VERSION`].
    pub fn decode(bytes: &[u8]) -> R<Self> {
        let mut r = BinReader::new(bytes);
        read_header(&mut r)?;
        let v = Self { level_id: r.read_u32()?, explored: r.read_u32()?, total: r.read_u32()? };
        r.finish()?;
        Ok(v)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = BinWriter::with_capacity(13);
        w.write_u8(UI_ABI_VERSION);
        w.write_u32(self.level_id);
        w.write_u32(self.explored);
        w.write_u32(self.total);
        w.into_bytes()
    }

    /// Fraction of rooms explored in `0.0..=1.0` (`0.0` when the level has no rooms).
    pub fn fraction(&self) -> f32 {
        if self.total == 0 { 0.0 } else { self.explored as f32 / self.total as f32 }
    }
}

/// Calls `mod:hud.set_layer`, replacing the retained layer.
pub fn set_layer(layer: &SetLayer) -> R<()> {
    host_call_service(SVC_HUD_SET_LAYER, &layer.encode()?).map(drop)
}

/// Calls `mod:hud.clear_layer`.
pub fn clear_layer(layer_id: &str) -> R<()> {
    let req = ClearLayer { layer_id: layer_id.to_owned() };
    host_call_service(SVC_HUD_CLEAR_LAYER, &req.encode()?).map(drop)
}

/// Calls `mod:hud.spawn_float` with a batch of floating texts.
pub fn spawn_floats(floats: &SpawnFloats) -> R<()> {
    host_call_service(SVC_HUD_SPAWN_FLOAT, &floats.encode()?).map(drop)
}

/// Calls `mod:hud.spawn_float` with one floating text.
pub fn spawn_float(float: FloatText) -> R<()> {
    spawn_floats(&SpawnFloats::single(float))
}

/// Calls `mod:hud.query_units`.
pub fn query_units(request: &QueryUnitsRequest) -> R<QueryUnitsResponse> {
    QueryUnitsResponse::decode(&host_call_service(SVC_HUD_QUERY_UNITS, &request.encode()?)?)
}

/// Calls `mod:hud.query_hero`.
pub fn query_hero() -> R<HudHeroSnapshot> {
    HudHeroSnapshot::decode(&host_call_service(SVC_HUD_QUERY_HERO, &QueryHeroRequest.encode()?)?)
}

/// Calls `mod:automap.query_explored` (request is the bare ABI byte).
pub fn query_explored() -> R<AutomapExplored> {
    AutomapExplored::decode(&host_call_service(SVC_AUTOMAP_QUERY_EXPLORED, &[UI_ABI_VERSION])?)
}

/// Per-frame payload of the `hud.tick` hook.
#[derive(Clone, Debug, PartialEq)]
pub struct HudTickPayload {
    pub frame_index: u64,
    pub dt_seconds: f32,
    pub screen_w: u32,
    pub screen_h: u32,
    pub area_id: u32,
}

/// Payload of the `input.action` hook; a callback sets `consumed` to swallow the action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputActionPayload {
    pub mod_id: Option<String>,
    pub action: String,
    pub pressed: bool,
    pub consumed: bool,
}

/// Payload of the `input.pad` hook; `buttons` is a bitmask and axes are in `-1.0..=1.0`.
#[derive(Clone, Debug, PartialEq)]
pub struct InputPadPayload {
    pub buttons: u32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub consumed: bool,
}

/// Payload of the `ui.subtitle` hook; a callback may rewrite `text` or set `suppress`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiSubtitlePayload {
    pub voice_key: Option<String>,
    pub text: String,
    pub speaker: Option<String>,
    pub duration_ms: u32,
    pub suppress: bool,
}

impl JsonCodec for HudTickPayload {
    fn to_json_value(&self) -> json::Value {
        json::Value::object([
            ("frame_index", json::Value::from(self.frame_index)),
            ("dt_seconds", json::Value::from(self.dt_seconds)),
            ("screen_w", json::Value::from(self.screen_w)),
            ("screen_h", json::Value::from(self.screen_h)),
            ("area_id", json::Value::from(self.area_id)),
        ])
    }

    fn from_json_value(v: &json::Value) -> R<Self> {
        Ok(Self {
            frame_index: v.field("frame_index")?.to_u64()?,
            dt_seconds: v.field("dt_seconds")?.to_f32()?,
            screen_w: v.field("screen_w")?.to_uint()?,
            screen_h: v.field("screen_h")?.to_uint()?,
            area_id: v.field("area_id")?.to_uint()?,
        })
    }
}

impl JsonCodec for InputActionPayload {
    fn to_json_value(&self) -> json::Value {
        json::Value::object([
            ("mod_id", json::Value::from(self.mod_id.as_deref())),
            ("action", json::Value::from(self.action.as_str())),
            ("pressed", json::Value::Bool(self.pressed)),
            ("consumed", json::Value::Bool(self.consumed)),
        ])
    }

    fn from_json_value(v: &json::Value) -> R<Self> {
        Ok(Self {
            mod_id: v.opt_field("mod_id")?.map(json::Value::to_string_owned).transpose()?,
            action: v.field("action")?.to_string_owned()?,
            pressed: v.field("pressed")?.to_bool()?,
            consumed: v.opt_field("consumed")?.map(json::Value::to_bool).transpose()?.unwrap_or(false),
        })
    }
}

impl JsonCodec for InputPadPayload {
    fn to_json_value(&self) -> json::Value {
        json::Value::object([
            ("buttons", json::Value::from(self.buttons)),
            ("left_x", json::Value::from(self.left_x)),
            ("left_y", json::Value::from(self.left_y)),
            ("right_x", json::Value::from(self.right_x)),
            ("right_y", json::Value::from(self.right_y)),
            ("left_trigger", json::Value::from(self.left_trigger)),
            ("right_trigger", json::Value::from(self.right_trigger)),
            ("consumed", json::Value::Bool(self.consumed)),
        ])
    }

    fn from_json_value(v: &json::Value) -> R<Self> {
        Ok(Self {
            buttons: v.field("buttons")?.to_uint()?,
            left_x: v.field("left_x")?.to_f32()?,
            left_y: v.field("left_y")?.to_f32()?,
            right_x: v.field("right_x")?.to_f32()?,
            right_y: v.field("right_y")?.to_f32()?,
            left_trigger: v.field("left_trigger")?.to_f32()?,
            right_trigger: v.field("right_trigger")?.to_f32()?,
            consumed: v.opt_field("consumed")?.map(json::Value::to_bool).transpose()?.unwrap_or(false),
        })
    }
}

impl JsonCodec for UiSubtitlePayload {
    fn to_json_value(&self) -> json::Value {
        json::Value::object([
            ("voice_key", json::Value::from(self.voice_key.as_deref())),
            ("text", json::Value::from(self.text.as_str())),
            ("speaker", json::Value::from(self.speaker.as_deref())),
            ("duration_ms", json::Value::from(self.duration_ms)),
            ("suppress", json::Value::Bool(self.suppress)),
        ])
    }

    fn from_json_value(v: &json::Value) -> R<Self> {
        Ok(Self {
            voice_key: v.opt_field("voice_key")?.map(json::Value::to_string_owned).transpose()?,
            text: v.field("text")?.to_string_owned()?,
            speaker: v.opt_field("speaker")?.map(json::Value::to_string_owned).transpose()?,
            duration_ms: v.field("duration_ms")?.to_uint()?,
            suppress: v.opt_field("suppress")?.map(json::Value::to_bool).transpose()?.unwrap_or(false),
        })
    }
}

/// Minimal `no_std` JSON value, parser and serializer for hook payloads.
///
/// Output matches `serde_json` for the shapes the hooks use: compact, struct field order preserved,
/// `Option::None` as `null`, floats printed shortest-round-trip with a `.0` suffix when integral.
pub mod json {
    use alloc::borrow::ToOwned;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write as _;

    type R<T> = Result<T, String>;

    const MAX_DEPTH: usize = 32;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Number {
        U64(u64),
        I64(i64),
        F32(f32),
        F64(f64),
    }

    #[derive(Clone, Debug, PartialEq)]
    pub enum Value {
        Null,
        Bool(bool),
        Number(Number),
        String(String),
        Array(Vec<Value>),
        Object(Vec<(String, Value)>),
    }

    impl From<u64> for Value {
        fn from(v: u64) -> Self {
            Value::Number(Number::U64(v))
        }
    }

    impl From<u32> for Value {
        fn from(v: u32) -> Self {
            Value::Number(Number::U64(u64::from(v)))
        }
    }

    impl From<u16> for Value {
        fn from(v: u16) -> Self {
            Value::Number(Number::U64(u64::from(v)))
        }
    }

    impl From<u8> for Value {
        fn from(v: u8) -> Self {
            Value::Number(Number::U64(u64::from(v)))
        }
    }

    impl From<i32> for Value {
        fn from(v: i32) -> Self {
            Value::Number(Number::I64(i64::from(v)))
        }
    }

    impl From<i16> for Value {
        fn from(v: i16) -> Self {
            Value::Number(Number::I64(i64::from(v)))
        }
    }

    impl From<f32> for Value {
        fn from(v: f32) -> Self {
            if v.is_finite() { Value::Number(Number::F32(v)) } else { Value::Null }
        }
    }

    impl From<&str> for Value {
        fn from(v: &str) -> Self {
            Value::String(v.to_owned())
        }
    }

    impl From<Option<&str>> for Value {
        fn from(v: Option<&str>) -> Self {
            v.map_or(Value::Null, Value::from)
        }
    }

    impl Value {
        pub fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
            Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
        }

        pub fn array<T: Into<Value>>(items: impl IntoIterator<Item = T>) -> Value {
            Value::Array(items.into_iter().map(Into::into).collect())
        }

        /// A present, non-null field of an object.
        pub fn field(&self, key: &str) -> R<&Value> {
            self.opt_field(key)?.ok_or_else(|| format!("missing field `{key}`"))
        }

        /// A field that may be absent or `null`; errors only when `self` is not an object.
        pub fn opt_field(&self, key: &str) -> R<Option<&Value>> {
            match self {
                Value::Object(fields) => {
                    Ok(fields.iter().find(|(k, _)| k == key).map(|(_, v)| v).filter(|v| **v != Value::Null))
                }
                _ => Err(format!("expected an object while reading `{key}`")),
            }
        }

        pub fn to_bool(&self) -> R<bool> {
            match self {
                Value::Bool(b) => Ok(*b),
                other => Err(format!("expected a boolean, found {}", other.kind())),
            }
        }

        pub fn to_string_owned(&self) -> R<String> {
            match self {
                Value::String(s) => Ok(s.clone()),
                other => Err(format!("expected a string, found {}", other.kind())),
            }
        }

        pub fn to_array(&self) -> R<&[Value]> {
            match self {
                Value::Array(items) => Ok(items),
                other => Err(format!("expected an array, found {}", other.kind())),
            }
        }

        pub fn to_u64(&self) -> R<u64> {
            match self {
                Value::Number(Number::U64(v)) => Ok(*v),
                Value::Number(Number::I64(v)) => u64::try_from(*v).map_err(|_| format!("{v} is negative")),
                other => Err(format!("expected an unsigned integer, found {}", other.kind())),
            }
        }

        /// Reads an unsigned integer into any narrower unsigned type, rejecting overflow.
        pub fn to_uint<T: TryFrom<u64>>(&self) -> R<T> {
            let v = self.to_u64()?;
            T::try_from(v).map_err(|_| format!("{v} is out of range"))
        }

        pub fn to_i64(&self) -> R<i64> {
            match self {
                Value::Number(Number::I64(v)) => Ok(*v),
                Value::Number(Number::U64(v)) => i64::try_from(*v).map_err(|_| format!("{v} is out of range")),
                other => Err(format!("expected an integer, found {}", other.kind())),
            }
        }

        pub fn to_int<T: TryFrom<i64>>(&self) -> R<T> {
            let v = self.to_i64()?;
            T::try_from(v).map_err(|_| format!("{v} is out of range"))
        }

        pub fn to_f32(&self) -> R<f32> {
            match self {
                Value::Number(Number::U64(v)) => Ok(*v as f32),
                Value::Number(Number::I64(v)) => Ok(*v as f32),
                Value::Number(Number::F32(v)) => Ok(*v),
                Value::Number(Number::F64(v)) => Ok(*v as f32),
                other => Err(format!("expected a number, found {}", other.kind())),
            }
        }

        fn kind(&self) -> &'static str {
            match self {
                Value::Null => "null",
                Value::Bool(_) => "a boolean",
                Value::Number(_) => "a number",
                Value::String(_) => "a string",
                Value::Array(_) => "an array",
                Value::Object(_) => "an object",
            }
        }

        pub fn write_to(&self, out: &mut String) {
            match self {
                Value::Null => out.push_str("null"),
                Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                Value::Number(n) => write_number(*n, out),
                Value::String(s) => write_string(s, out),
                Value::Array(items) => {
                    out.push('[');
                    for (i, item) in items.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        item.write_to(out);
                    }
                    out.push(']');
                }
                Value::Object(fields) => {
                    out.push('{');
                    for (i, (k, v)) in fields.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        write_string(k, out);
                        out.push(':');
                        v.write_to(out);
                    }
                    out.push('}');
                }
            }
        }

        pub fn to_json_string(&self) -> String {
            let mut out = String::new();
            self.write_to(&mut out);
            out
        }
    }

    fn write_number(n: Number, out: &mut String) {
        let start = out.len();
        let _ = match n {
            Number::U64(v) => write!(out, "{v}"),
            Number::I64(v) => write!(out, "{v}"),
            Number::F32(v) => write!(out, "{v}"),
            Number::F64(v) => write!(out, "{v}"),
        };
        if matches!(n, Number::F32(_) | Number::F64(_)) && !out[start..].contains(['.', 'e', 'E']) {
            out.push_str(".0");
        }
    }

    fn write_string(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{08}' => out.push_str("\\b"),
                '\u{0C}' => out.push_str("\\f"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }

    /// Parses one complete JSON document, rejecting trailing non-whitespace.
    pub fn parse(text: &str) -> R<Value> {
        let mut p = Parser { src: text.as_bytes(), pos: 0 };
        let v = p.value(0)?;
        p.skip_ws();
        if p.pos != p.src.len() {
            return Err(format!("trailing characters at offset {}", p.pos));
        }
        Ok(v)
    }

    struct Parser<'a> {
        src: &'a [u8],
        pos: usize,
    }

    impl Parser<'_> {
        fn skip_ws(&mut self) {
            while matches!(self.src.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                self.pos += 1;
            }
        }

        fn peek(&self) -> Option<u8> {
            self.src.get(self.pos).copied()
        }

        fn expect(&mut self, b: u8) -> R<()> {
            if self.peek() == Some(b) {
                self.pos += 1;
                Ok(())
            } else {
                Err(format!("expected `{}` at offset {}", b as char, self.pos))
            }
        }

        fn literal(&mut self, word: &str, v: Value) -> R<Value> {
            if self.src[self.pos..].starts_with(word.as_bytes()) {
                self.pos += word.len();
                Ok(v)
            } else {
                Err(format!("invalid literal at offset {}", self.pos))
            }
        }

        fn value(&mut self, depth: usize) -> R<Value> {
            if depth > MAX_DEPTH {
                return Err("JSON nesting too deep".to_owned());
            }
            self.skip_ws();
            match self.peek() {
                None => Err("unexpected end of JSON".to_owned()),
                Some(b'n') => self.literal("null", Value::Null),
                Some(b't') => self.literal("true", Value::Bool(true)),
                Some(b'f') => self.literal("false", Value::Bool(false)),
                Some(b'"') => self.string().map(Value::String),
                Some(b'[') => {
                    self.pos += 1;
                    let mut items = Vec::new();
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        return Ok(Value::Array(items));
                    }
                    loop {
                        items.push(self.value(depth + 1)?);
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b']') => {
                                self.pos += 1;
                                return Ok(Value::Array(items));
                            }
                            _ => return Err(format!("expected `,` or `]` at offset {}", self.pos)),
                        }
                    }
                }
                Some(b'{') => {
                    self.pos += 1;
                    let mut fields = Vec::new();
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        return Ok(Value::Object(fields));
                    }
                    loop {
                        self.skip_ws();
                        let key = self.string()?;
                        self.skip_ws();
                        self.expect(b':')?;
                        fields.push((key, self.value(depth + 1)?));
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b'}') => {
                                self.pos += 1;
                                return Ok(Value::Object(fields));
                            }
                            _ => return Err(format!("expected `,` or `}}` at offset {}", self.pos)),
                        }
                    }
                }
                Some(b'-' | b'0'..=b'9') => self.number(),
                Some(c) => Err(format!("unexpected `{}` at offset {}", c as char, self.pos)),
            }
        }

        fn number(&mut self) -> R<Value> {
            let start = self.pos;
            while matches!(self.peek(), Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
                self.pos += 1;
            }
            let text = core::str::from_utf8(&self.src[start..self.pos]).map_err(|e| format!("{e}"))?;
            let bad = || format!("invalid number `{text}` at offset {start}");
            if !text.contains(['.', 'e', 'E']) {
                if let Ok(v) = text.parse::<u64>() {
                    return Ok(Value::Number(Number::U64(v)));
                }
                if let Ok(v) = text.parse::<i64>() {
                    return Ok(Value::Number(Number::I64(v)));
                }
            }
            let v: f64 = text.parse().map_err(|_| bad())?;
            if !v.is_finite() {
                return Err(bad());
            }
            Ok(Value::Number(Number::F64(v)))
        }

        fn hex4(&mut self) -> R<u32> {
            let end = self.pos + 4;
            let digits = self.src.get(self.pos..end).ok_or("truncated \\u escape")?;
            let text = core::str::from_utf8(digits).map_err(|e| format!("{e}"))?;
            let v = u32::from_str_radix(text, 16).map_err(|_| format!("invalid \\u escape `{text}`"))?;
            self.pos = end;
            Ok(v)
        }

        fn string(&mut self) -> R<String> {
            self.expect(b'"')?;
            let mut out = String::new();
            loop {
                let start = self.pos;
                while !matches!(self.peek(), Some(b'"' | b'\\') | None) {
                    self.pos += 1;
                }
                let chunk = core::str::from_utf8(&self.src[start..self.pos]).map_err(|e| format!("{e}"))?;
                if chunk.chars().any(|c| (c as u32) < 0x20) {
                    return Err("unescaped control character in string".to_owned());
                }
                out.push_str(chunk);
                match self.peek() {
                    None => return Err("unterminated string".to_owned()),
                    Some(b'"') => {
                        self.pos += 1;
                        return Ok(out);
                    }
                    _ => {
                        self.pos += 1;
                        let esc = self.peek().ok_or("unterminated escape")?;
                        self.pos += 1;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\u{08}'),
                            b'f' => out.push('\u{0C}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let hi = self.hex4()?;
                                let cp = if (0xD800..0xDC00).contains(&hi) {
                                    if !self.src[self.pos..].starts_with(b"\\u") {
                                        return Err("unpaired surrogate in string".to_owned());
                                    }
                                    self.pos += 2;
                                    let lo = self.hex4()?;
                                    if !(0xDC00..0xE000).contains(&lo) {
                                        return Err("invalid low surrogate in string".to_owned());
                                    }
                                    0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                                } else {
                                    hi
                                };
                                out.push(char::from_u32(cp).ok_or("invalid unicode escape")?);
                            }
                            other => return Err(format!("invalid escape `\\{}`", other as char)),
                        }
                    }
                }
            }
        }
    }

    /// Typed JSON mapping for a hook payload or event.
    pub trait JsonCodec: Sized {
        fn to_json_value(&self) -> Value;
        fn from_json_value(v: &Value) -> R<Self>;

        fn to_json(&self) -> String {
            self.to_json_value().to_json_string()
        }

        fn from_json(text: &str) -> R<Self> {
            Self::from_json_value(&parse(text)?)
        }

        /// Decodes a hook payload delivered as UTF-8 bytes.
        fn from_json_bytes(bytes: &[u8]) -> R<Self> {
            Self::from_json(core::str::from_utf8(bytes).map_err(|e| format!("payload is not valid UTF-8: {e}"))?)
        }

        fn to_json_bytes(&self) -> Vec<u8> {
            self.to_json().into_bytes()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden fixtures copied byte-for-byte from the authoritative `UiAbiV1` spec (`ui_abi::golden`).
    pub(crate) mod golden {
        pub const SET_LAYER_BYTES: &[u8] = &[
            0x01, 0x03, 0x00, 0x68, 0x75, 0x64, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00,
            0x80, 0x40, 0x00, 0x00, 0x00, 0x41, 0x00, 0x00, 0xC8, 0x42, 0x00, 0x00,
            0xA0, 0x41, 0x44, 0x33, 0x22, 0x11, 0xDD, 0xCC, 0xBB, 0xAA, 0x00, 0x00,
            0x80, 0x3F, 0x02, 0x0E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0xC0,
            0x02, 0x00, 0x48, 0x69, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x40, 0x41,
            0x01, 0x05, 0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04,
            0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x04, 0x00, 0x62, 0x75, 0x66, 0x66,
            0x01, 0x00, 0x42, 0x01, 0x88, 0x13, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x01, 0x02, 0x00, 0x78, 0x32, 0x06, 0x01, 0x3F, 0x00, 0x00, 0x20, 0x42,
            0x00, 0x00, 0x80, 0x40, 0x00, 0x00, 0x70, 0x42, 0x01, 0x00, 0x00, 0x00,
            0x02, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
            0x05, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00,
        ];
        pub const CLEAR_LAYER_BYTES: &[u8] = &[0x01, 0x03, 0x00, 0x68, 0x75, 0x64];
        pub const SPAWN_FLOATS_BYTES: &[u8] = &[
            0x01, 0x02, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x03, 0x00, 0x2D, 0x31,
            0x32, 0xFF, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x60, 0x41, 0xDC, 0x05, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x42, 0x01, 0x00, 0x00, 0xC0, 0x3F, 0x00, 0x00,
            0x00, 0xC0, 0x02, 0x00, 0x2B, 0x31, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0x00,
            0x20, 0x41, 0x20, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3F,
        ];
        pub const QUERY_UNITS_REQUEST_BYTES: &[u8] = &[0x01, 0x40, 0x00, 0x00, 0x01];
        pub const QUERY_UNITS_RESPONSE_BYTES: &[u8] = &[
            0x01, 0x01, 0x00, 0x04, 0x03, 0x02, 0x01, 0x01, 0x02, 0x01, 0x02, 0x05,
            0xEE, 0x02, 0x00, 0x00, 0xE8, 0x03, 0x00, 0x00, 0xF4, 0xFF, 0xFF, 0xFF,
            0x22, 0x00, 0x00, 0x00, 0x00, 0x40, 0xA0, 0x43, 0x00, 0x00, 0x70, 0x43,
            0x01, 0x06, 0x00, 0x46, 0x61, 0x6C, 0x6C, 0x65, 0x6E,
        ];
        pub const QUERY_HERO_RESPONSE_BYTES: &[u8] = &[
            0x01, 0x01, 0x00, 0x00, 0x00, 0x03, 0x63, 0x00, 0xB0, 0x04, 0x00, 0x00,
            0xDC, 0x05, 0x00, 0x00, 0x2C, 0x01, 0x00, 0x00, 0x90, 0x01, 0x00, 0x00,
            0xC8, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x14, 0x00, 0x00,
            0xE6, 0xEC, 0xFF, 0xFF, 0x28, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x80,
            0x02, 0x00, 0x09, 0x00, 0x02, 0x01,
        ];
    }

    fn golden_set_layer() -> SetLayer {
        SetLayer {
            layer_id: "hud".to_owned(),
            commands: vec![
                HudCommand::Rect {
                    pos: AnchoredPos::new(Anchor::TopLeft, 4.0, 8.0),
                    w: 100.0,
                    h: 20.0,
                    fill: 0x11223344,
                    border: 0xAABBCCDD,
                    border_width: 1.0,
                },
                HudCommand::Text {
                    pos: AnchoredPos::new(Anchor::Belt, 0.0, -2.5),
                    text: "Hi".to_owned(),
                    rgba: 0xFFFFFFFF,
                    pt: 12.0,
                    align: TextAlign::Center,
                },
                HudCommand::IconStrip {
                    pos: AnchoredPos::new(Anchor::AutomapInfo, 0.0, 0.0),
                    cols: 4,
                    rows: 1,
                    fill: StripFill::ColMajor,
                    slots: vec![IconSlot {
                        sprite: "buff".to_owned(),
                        label: "B".to_owned(),
                        expires_at_ms: Some(5000),
                        value: Some("x2".to_owned()),
                    }],
                },
                HudCommand::UnitBarRule(UnitBarRule {
                    mode: UnitBarMode::Hovered,
                    rarity_mask: 0x3F,
                    w: 40.0,
                    h: 4.0,
                    up: 60.0,
                    colours: [1, 2, 3, 4, 5, 6],
                }),
            ],
        }
    }

    fn golden_spawn_floats() -> SpawnFloats {
        SpawnFloats {
            floats: vec![
                FloatText {
                    anchor: FloatAnchor::Unit { unit_id: 7 },
                    text: "-12".to_owned(),
                    rgba: 0xFF0000FF,
                    pt: 14.0,
                    ttl_ms: 1500,
                    rise: 32.0,
                },
                FloatText {
                    anchor: FloatAnchor::World { x: 1.5, y: -2.0 },
                    text: "+1".to_owned(),
                    rgba: 0x00FF00FF,
                    pt: 10.0,
                    ttl_ms: 800,
                    rise: 0.5,
                },
            ],
        }
    }

    fn golden_units() -> QueryUnitsResponse {
        QueryUnitsResponse {
            units: vec![HudUnitSnapshot {
                unit_id: 0x0102_0304,
                unit_type: 1,
                class_id: 258,
                rarity: 2,
                flags: 0b101,
                hp: 750,
                max_hp: 1000,
                world_x: -12,
                world_y: 34,
                screen_x: 320.5,
                screen_y: 240.0,
                hovered: true,
                name: "Fallen".to_owned(),
            }],
        }
    }

    fn golden_hero() -> HudHeroSnapshot {
        HudHeroSnapshot {
            unit_id: 1,
            class_id: 3,
            level: 99,
            hp: 1200,
            max_hp: 1500,
            mp: 300,
            max_mp: 400,
            stamina: 200,
            max_stamina: 256,
            world_x: 5120,
            world_y: -4890,
            area_id: 40,
            flags: 0x8000_0001,
            active_states: vec![9, 0x0102],
        }
    }

    fn check_golden<T: UiAbiCodec + PartialEq + core::fmt::Debug>(value: &T, bytes: &[u8]) {
        assert_eq!(value.encode().unwrap(), bytes, "encode");
        assert_eq!(&T::decode(bytes).unwrap(), value, "decode");
    }

    #[test]
    fn golden_vectors_are_byte_exact_both_ways() {
        check_golden(&golden_set_layer(), golden::SET_LAYER_BYTES);
        check_golden(&ClearLayer { layer_id: "hud".to_owned() }, golden::CLEAR_LAYER_BYTES);
        check_golden(&golden_spawn_floats(), golden::SPAWN_FLOATS_BYTES);
        check_golden(
            &QueryUnitsRequest { max_units: 64, include_corpses: false, hovered_only: true },
            golden::QUERY_UNITS_REQUEST_BYTES,
        );
        check_golden(&golden_units(), golden::QUERY_UNITS_RESPONSE_BYTES);
        check_golden(&golden_hero(), golden::QUERY_HERO_RESPONSE_BYTES);
        assert_eq!(QueryHeroRequest.encode().unwrap(), [UI_ABI_VERSION]);
    }

    #[test]
    fn every_command_variant_and_anchor_round_trips() {
        let pos = AnchoredPos::new(Anchor::Center, 1.5, -2.5);
        let commands = vec![
            HudCommand::Rect { pos, w: 10.0, h: 5.0, fill: 1, border: 2, border_width: 0.5 },
            HudCommand::Sprite { pos, sheet: "icons".to_owned(), frame: 12, tint: 0xFFFFFFFF, w: 24.0, h: 24.0 },
            HudCommand::Bar { pos, w: 80.0, h: 6.0, fraction: 0.75, fg: 3, bg: 4, border: 5 },
            HudCommand::FloatText(golden_spawn_floats().floats[1].clone()),
            HudCommand::IconStrip {
                pos,
                cols: 3,
                rows: 2,
                fill: StripFill::RowMajor,
                slots: vec![IconSlot {
                    sprite: "a".to_owned(),
                    label: "A".to_owned(),
                    expires_at_ms: Some(u64::MAX),
                    value: None,
                }],
            },
        ];
        let layer = SetLayer { layer_id: "l".to_owned(), commands };
        assert_eq!(SetLayer::decode(&layer.encode().unwrap()).unwrap(), layer);
        for (i, anchor) in Anchor::ALL.iter().enumerate() {
            assert_eq!(anchor.to_tag(), i as u8);
            assert_eq!(Anchor::from_tag(i as u8).unwrap(), *anchor);
        }
        assert!(Anchor::from_tag(15).is_err());
    }

    #[test]
    fn decode_rejects_bad_version_truncation_trailing_and_bad_tags() {
        let mut bad = golden::CLEAR_LAYER_BYTES.to_vec();
        bad[0] = 2;
        assert!(ClearLayer::decode(&bad).unwrap_err().contains("unsupported UI ABI version"));
        let full = golden::SET_LAYER_BYTES;
        for cut in 0..full.len() {
            assert!(SetLayer::decode(&full[..cut]).is_err(), "cut at {cut}");
        }
        let mut trailing = full.to_vec();
        trailing.push(0);
        assert!(SetLayer::decode(&trailing).is_err());
        let mut tag = full.to_vec();
        tag[8] = 9;
        assert!(SetLayer::decode(&tag).unwrap_err().contains("hud command"));
    }

    #[test]
    fn caps_and_non_finite_floats_are_enforced_on_encode_and_decode() {
        let long = "x".repeat(MAX_TEXT_BYTES + 1);
        let text = HudCommand::Text {
            pos: AnchoredPos::new(Anchor::Center, 0.0, 0.0),
            text: long,
            rgba: 0,
            pt: 1.0,
            align: TextAlign::Left,
        };
        assert!(SetLayer { layer_id: "l".to_owned(), commands: vec![text] }.encode().is_err());
        assert!(ClearLayer { layer_id: "i".repeat(MAX_ID_BYTES + 1) }.encode().is_err());
        let rect = |w: f32| HudCommand::Rect {
            pos: AnchoredPos::new(Anchor::Center, 0.0, 0.0),
            w,
            h: 1.0,
            fill: 0,
            border: 0,
            border_width: 0.0,
        };
        assert!(SetLayer { layer_id: "l".to_owned(), commands: vec![rect(f32::NAN)] }.encode().is_err());
        let many = SetLayer { layer_id: "l".to_owned(), commands: vec![rect(1.0); MAX_LAYER_COMMANDS + 1] };
        assert!(many.encode().is_err());
        assert!(SetLayer::decode(&[UI_ABI_VERSION, 0x01, 0x00, b'l', 0x01, 0x10]).is_err(), "count above cap");
        let over = QueryUnitsRequest { max_units: (MAX_QUERY_UNITS + 1) as u16, include_corpses: false, hovered_only: false };
        assert!(over.encode().is_err());
    }

    #[test]
    fn automap_explored_round_trips_the_13_byte_layout() {
        let e = AutomapExplored { level_id: 0x0102_0304, explored: 2, total: 4 };
        let bytes = e.encode();
        assert_eq!(bytes.len(), 13);
        assert_eq!(bytes[..5], [1, 4, 3, 2, 1]);
        assert_eq!(AutomapExplored::decode(&bytes).unwrap(), e);
        assert_eq!(e.fraction(), 0.5);
        assert_eq!(AutomapExplored { level_id: 1, explored: 0, total: 0 }.fraction(), 0.0);
        assert!(AutomapExplored::decode(&bytes[..12]).is_err());
    }

    #[test]
    fn service_wrappers_validate_before_calling_the_host() {
        assert!(set_layer(&SetLayer { layer_id: "i".repeat(MAX_ID_BYTES + 1), commands: Vec::new() })
            .unwrap_err()
            .contains("layer id"));
        assert!(set_layer(&golden_set_layer()).unwrap_err().contains(SVC_HUD_SET_LAYER));
        assert!(clear_layer("hud").is_err());
        assert!(query_hero().is_err());
        assert!(query_explored().is_err());
    }

    #[test]
    fn hook_payloads_round_trip_with_serde_compatible_json() {
        let tick = HudTickPayload { frame_index: u64::MAX, dt_seconds: 0.016, screen_w: 1920, screen_h: 1080, area_id: 40 };
        assert_eq!(
            tick.to_json(),
            r#"{"frame_index":18446744073709551615,"dt_seconds":0.016,"screen_w":1920,"screen_h":1080,"area_id":40}"#
        );
        assert_eq!(HudTickPayload::from_json(&tick.to_json()).unwrap(), tick);

        let action = InputActionPayload {
            mod_id: Some("sample.mod".to_owned()),
            action: "toggle_map".to_owned(),
            pressed: true,
            consumed: false,
        };
        assert_eq!(
            action.to_json(),
            r#"{"mod_id":"sample.mod","action":"toggle_map","pressed":true,"consumed":false}"#
        );
        assert_eq!(InputActionPayload::from_json(&action.to_json()).unwrap(), action);
        let defaults = InputActionPayload::from_json(r#"{"action":"a","pressed":false}"#).unwrap();
        assert_eq!((defaults.mod_id, defaults.consumed), (None, false));

        let pad = InputPadPayload {
            buttons: 0x0000_8001,
            left_x: -1.0,
            left_y: 0.25,
            right_x: 0.0,
            right_y: 0.5,
            left_trigger: 0.0,
            right_trigger: 1.0,
            consumed: true,
        };
        assert_eq!(
            pad.to_json(),
            r#"{"buttons":32769,"left_x":-1.0,"left_y":0.25,"right_x":0.0,"right_y":0.5,"left_trigger":0.0,"right_trigger":1.0,"consumed":true}"#
        );
        assert_eq!(InputPadPayload::from_json_bytes(&pad.to_json_bytes()).unwrap(), pad);

        let sub = UiSubtitlePayload {
            voice_key: Some("cain_intro".to_owned()),
            text: "Stay \"awhile\"\n\u{e9}".to_owned(),
            speaker: None,
            duration_ms: 2500,
            suppress: false,
        };
        assert_eq!(
            sub.to_json(),
            "{\"voice_key\":\"cain_intro\",\"text\":\"Stay \\\"awhile\\\"\\n\u{e9}\",\"speaker\":null,\"duration_ms\":2500,\"suppress\":false}"
        );
        assert_eq!(UiSubtitlePayload::from_json(&sub.to_json()).unwrap(), sub);
        let sparse = UiSubtitlePayload::from_json(r#"{"text":"t","speaker":null,"duration_ms":1}"#).unwrap();
        assert_eq!((sparse.voice_key, sparse.suppress), (None, false));
    }

    #[test]
    fn json_parser_handles_escapes_unknown_fields_and_rejects_garbage() {
        let sub = UiSubtitlePayload::from_json(
            r#" {"extra":[1,{"a":null}],"text":"a\u00e9\ud83d\ude00\/\t","speaker":"S","duration_ms":7} "#,
        )
        .unwrap();
        assert_eq!(sub.text, "a\u{e9}\u{1F600}/\t");
        assert_eq!(sub.speaker.as_deref(), Some("S"));
        for bad in [
            "",
            "{",
            r#"{"text":"t","duration_ms":1}x"#,
            r#"{"text":"t","speaker":null,"duration_ms":-1}"#,
            r#"{"text":"t","speaker":null,"duration_ms":4294967296}"#,
            r#"{"text":"\ud800","speaker":null,"duration_ms":1}"#,
            r#"{"speaker":null,"duration_ms":1}"#,
            "[1]",
        ] {
            assert!(UiSubtitlePayload::from_json(bad).is_err(), "{bad}");
        }
        let deep = "[".repeat(64) + &"]".repeat(64);
        assert!(json::parse(&deep).is_err());
    }
}
