//! Combat telemetry client helpers: stream subscription and hover services plus typed hook event payloads.
//!
//! Mirrors the client-visible surface of the `combat-telemetry` builtin: the C2S request frames
//! (`[0x01][streams: u8]` subscribe, `[0x02][unit_id: u32 LE]` hover) are sent through the
//! `mod:combat-telemetry.*` services, and each decoded server message arrives as a JSON event on a
//! `mod:combat-telemetry.*` hook (see the `HOOK_*` constants).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::abi::host_call_service;
use crate::hud::json::{JsonCodec, Value};

pub const SVC_COMBAT_TELEMETRY_SUBSCRIBE: &str = "mod:combat-telemetry.subscribe";
pub const SVC_COMBAT_TELEMETRY_HOVER: &str = "mod:combat-telemetry.hover";

/// Hook dispatched for a decoded [`BuffDiffEvent`].
pub const HOOK_BUFF_DIFF: &str = "mod:combat-telemetry.buff_diff";
/// Hook dispatched for a decoded [`BuffTimersEvent`].
pub const HOOK_BUFF_TIMERS: &str = "mod:combat-telemetry.buff_timers";
/// Hook dispatched for every record of a decoded damage batch ([`DamageEvent`]).
pub const HOOK_DAMAGE: &str = "mod:combat-telemetry.damage";
/// Hook dispatched for a decoded [`MonsterInfoEvent`].
pub const HOOK_MONSTER_INFO: &str = "mod:combat-telemetry.monster_info";

/// Wire tag of the C2S subscribe frame.
pub const SUB_SUBSCRIBE: u8 = 0x01;
/// Wire tag of the C2S hover frame.
pub const SUB_HOVER: u8 = 0x02;

/// Stream bit: buff diffs and timers.
pub const STREAM_BUFFS: u8 = 1;
/// Stream bit: floating damage records.
pub const STREAM_DAMAGE: u8 = 2;
/// Stream bit: monster display info.
pub const STREAM_MONSTER: u8 = 4;
/// Every stream.
pub const STREAM_ALL: u8 = STREAM_BUFFS | STREAM_DAMAGE | STREAM_MONSTER;

type R<T> = Result<T, String>;

/// Encodes the C2S subscribe frame; a stream bit outside [`STREAM_ALL`] is rejected.
pub fn encode_subscribe(streams: u8) -> R<Vec<u8>> {
    if streams & !STREAM_ALL != 0 {
        return Err(format!("unknown telemetry stream bits 0x{:02X}", streams & !STREAM_ALL));
    }
    Ok(alloc::vec![SUB_SUBSCRIBE, streams])
}

/// Encodes the C2S hover frame.
pub fn encode_hover(unit_id: u32) -> Vec<u8> {
    let mut out = alloc::vec![SUB_HOVER];
    out.extend_from_slice(&unit_id.to_le_bytes());
    out
}

/// Calls `mod:combat-telemetry.subscribe`, replacing the subscribed stream set.
pub fn subscribe(streams: u8) -> R<()> {
    host_call_service(SVC_COMBAT_TELEMETRY_SUBSCRIBE, &encode_subscribe(streams)?).map(drop)
}

/// Calls `mod:combat-telemetry.hover`, asking for a monster's stats and resistances.
pub fn hover(unit_id: u32) -> R<()> {
    host_call_service(SVC_COMBAT_TELEMETRY_HOVER, &encode_hover(unit_id)).map(drop)
}

/// A state and the frames until it expires (`0` = untimed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateTimer {
    pub state: u16,
    pub remaining_frames: u32,
}

impl JsonCodec for StateTimer {
    fn to_json_value(&self) -> Value {
        Value::object([("state", self.state.into()), ("remaining_frames", self.remaining_frames.into())])
    }

    fn from_json_value(v: &Value) -> R<Self> {
        Ok(Self { state: v.field("state")?.to_uint()?, remaining_frames: v.field("remaining_frames")?.to_uint()? })
    }
}

/// Buff states that appeared and vanished on `unit` since the last diff.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuffDiffEvent {
    pub unit: u32,
    pub added: Vec<u16>,
    pub removed: Vec<u16>,
}

/// Every timed or untimed state currently active on `unit`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuffTimersEvent {
    pub unit: u32,
    pub timers: Vec<StateTimer>,
}

/// One damage record; an element that took no damage is `0`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DamageEvent {
    pub victim: u32,
    pub hit_flags: u16,
    pub physical: u32,
    pub magic: u32,
    pub fire: u32,
    pub cold: u32,
    pub lightning: u32,
    pub poison: u32,
}

/// One resistance with its cap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResistPair {
    pub current: i16,
    pub max: i16,
}

/// A monster's display stats and resistances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonsterInfoEvent {
    pub unit: u32,
    pub class_id: u16,
    pub rarity: u8,
    pub alive: bool,
    pub hp: i32,
    /// Bit mask of immune elements in the order physical, magic, fire, cold, lightning, poison.
    pub immune: u8,
    pub physical: ResistPair,
    pub magic: ResistPair,
    pub fire: ResistPair,
    pub cold: ResistPair,
    pub lightning: ResistPair,
    pub poison: ResistPair,
}

impl MonsterInfoEvent {
    /// `true` when the element at `bit` (physical = 0 .. poison = 5) is immune.
    pub const fn is_immune(&self, bit: u8) -> bool {
        bit < 6 && self.immune & (1 << bit) != 0
    }
}

fn u16_array(items: &[u16]) -> Value {
    Value::array(items.iter().copied())
}

fn read_u16_array(v: &Value) -> R<Vec<u16>> {
    v.to_array()?.iter().map(|item| item.to_uint()).collect()
}

impl JsonCodec for BuffDiffEvent {
    fn to_json_value(&self) -> Value {
        Value::object([
            ("unit", self.unit.into()),
            ("added", u16_array(&self.added)),
            ("removed", u16_array(&self.removed)),
        ])
    }

    fn from_json_value(v: &Value) -> R<Self> {
        Ok(Self {
            unit: v.field("unit")?.to_uint()?,
            added: read_u16_array(v.field("added")?)?,
            removed: read_u16_array(v.field("removed")?)?,
        })
    }
}

impl JsonCodec for BuffTimersEvent {
    fn to_json_value(&self) -> Value {
        Value::object([
            ("unit", self.unit.into()),
            ("timers", Value::Array(self.timers.iter().map(JsonCodec::to_json_value).collect())),
        ])
    }

    fn from_json_value(v: &Value) -> R<Self> {
        Ok(Self {
            unit: v.field("unit")?.to_uint()?,
            timers: v.field("timers")?.to_array()?.iter().map(StateTimer::from_json_value).collect::<R<Vec<_>>>()?,
        })
    }
}

impl JsonCodec for DamageEvent {
    fn to_json_value(&self) -> Value {
        Value::object([
            ("victim", self.victim.into()),
            ("hit_flags", self.hit_flags.into()),
            ("physical", self.physical.into()),
            ("magic", self.magic.into()),
            ("fire", self.fire.into()),
            ("cold", self.cold.into()),
            ("lightning", self.lightning.into()),
            ("poison", self.poison.into()),
        ])
    }

    fn from_json_value(v: &Value) -> R<Self> {
        Ok(Self {
            victim: v.field("victim")?.to_uint()?,
            hit_flags: v.field("hit_flags")?.to_uint()?,
            physical: v.field("physical")?.to_uint()?,
            magic: v.field("magic")?.to_uint()?,
            fire: v.field("fire")?.to_uint()?,
            cold: v.field("cold")?.to_uint()?,
            lightning: v.field("lightning")?.to_uint()?,
            poison: v.field("poison")?.to_uint()?,
        })
    }
}

impl JsonCodec for ResistPair {
    fn to_json_value(&self) -> Value {
        Value::object([("current", self.current.into()), ("max", self.max.into())])
    }

    fn from_json_value(v: &Value) -> R<Self> {
        Ok(Self { current: v.field("current")?.to_int()?, max: v.field("max")?.to_int()? })
    }
}

impl JsonCodec for MonsterInfoEvent {
    fn to_json_value(&self) -> Value {
        Value::object([
            ("unit", self.unit.into()),
            ("class_id", self.class_id.into()),
            ("rarity", self.rarity.into()),
            ("alive", Value::Bool(self.alive)),
            ("hp", self.hp.into()),
            ("immune", self.immune.into()),
            ("physical", self.physical.to_json_value()),
            ("magic", self.magic.to_json_value()),
            ("fire", self.fire.to_json_value()),
            ("cold", self.cold.to_json_value()),
            ("lightning", self.lightning.to_json_value()),
            ("poison", self.poison.to_json_value()),
        ])
    }

    fn from_json_value(v: &Value) -> R<Self> {
        Ok(Self {
            unit: v.field("unit")?.to_uint()?,
            class_id: v.field("class_id")?.to_uint()?,
            rarity: v.field("rarity")?.to_uint()?,
            alive: v.field("alive")?.to_bool()?,
            hp: v.field("hp")?.to_int()?,
            immune: v.field("immune")?.to_uint()?,
            physical: ResistPair::from_json_value(v.field("physical")?)?,
            magic: ResistPair::from_json_value(v.field("magic")?)?,
            fire: ResistPair::from_json_value(v.field("fire")?)?,
            cold: ResistPair::from_json_value(v.field("cold")?)?,
            lightning: ResistPair::from_json_value(v.field("lightning")?)?,
            poison: ResistPair::from_json_value(v.field("poison")?)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn round_trip<T: JsonCodec + PartialEq + core::fmt::Debug>(value: &T, expected: &str) {
        assert_eq!(value.to_json(), expected);
        assert_eq!(&T::from_json(expected).unwrap(), value);
        assert_eq!(&T::from_json_bytes(&value.to_json_bytes()).unwrap(), value);
    }

    #[test]
    fn hook_ids_and_service_ids_are_locked() {
        assert_eq!(HOOK_BUFF_DIFF, "mod:combat-telemetry.buff_diff");
        assert_eq!(HOOK_BUFF_TIMERS, "mod:combat-telemetry.buff_timers");
        assert_eq!(HOOK_DAMAGE, "mod:combat-telemetry.damage");
        assert_eq!(HOOK_MONSTER_INFO, "mod:combat-telemetry.monster_info");
        assert_eq!(SVC_COMBAT_TELEMETRY_SUBSCRIBE, "mod:combat-telemetry.subscribe");
        assert_eq!(SVC_COMBAT_TELEMETRY_HOVER, "mod:combat-telemetry.hover");
    }

    #[test]
    fn json_events_match_the_serde_shapes() {
        round_trip(&BuffDiffEvent { unit: 1, added: vec![8], removed: vec![3] }, r#"{"unit":1,"added":[8],"removed":[3]}"#);
        round_trip(
            &BuffTimersEvent { unit: 1, timers: vec![StateTimer { state: 3, remaining_frames: 250 }] },
            r#"{"unit":1,"timers":[{"state":3,"remaining_frames":250}]}"#,
        );
        round_trip(
            &DamageEvent { victim: 900, hit_flags: 32, physical: 40, fire: 7, ..Default::default() },
            r#"{"victim":900,"hit_flags":32,"physical":40,"magic":0,"fire":7,"cold":0,"lightning":0,"poison":0}"#,
        );
        let info = MonsterInfoEvent {
            unit: 244,
            class_id: 42,
            rarity: 2,
            alive: true,
            hp: 900,
            immune: 8,
            cold: ResistPair { current: 100, max: 75 },
            lightning: ResistPair { current: -20, max: 75 },
            ..Default::default()
        };
        round_trip(
            &info,
            concat!(
                r#"{"unit":244,"class_id":42,"rarity":2,"alive":true,"hp":900,"immune":8,"#,
                r#""physical":{"current":0,"max":0},"magic":{"current":0,"max":0},"#,
                r#""fire":{"current":0,"max":0},"cold":{"current":100,"max":75},"#,
                r#""lightning":{"current":-20,"max":75},"poison":{"current":0,"max":0}}"#
            ),
        );
        assert!(info.is_immune(3) && !info.is_immune(2) && !info.is_immune(6));
    }

    #[test]
    fn empty_timers_and_unknown_fields_decode() {
        round_trip(&BuffTimersEvent { unit: 9, timers: Vec::new() }, r#"{"unit":9,"timers":[]}"#);
        let diff = BuffDiffEvent::from_json(r#"{"unit":2,"added":[],"removed":[5],"extra":true}"#).unwrap();
        assert_eq!(diff, BuffDiffEvent { unit: 2, added: Vec::new(), removed: vec![5] });
    }

    #[test]
    fn json_decode_rejects_out_of_range_and_malformed_events() {
        for bad in [
            r#"{"unit":1,"added":[65536],"removed":[]}"#,
            r#"{"unit":-1,"added":[],"removed":[]}"#,
            r#"{"unit":1,"added":[],"removed":"x"}"#,
            r#"{"unit":1,"added":[]}"#,
            "{",
        ] {
            assert!(BuffDiffEvent::from_json(bad).is_err(), "{bad}");
        }
        let resist = r#"{"current":40000,"max":0}"#;
        assert!(ResistPair::from_json(resist).is_err());
    }

    #[test]
    fn request_frames_match_the_wire_spec() {
        assert_eq!(encode_subscribe(STREAM_ALL).unwrap(), [0x01, 0x07]);
        assert_eq!(encode_subscribe(STREAM_BUFFS | STREAM_MONSTER).unwrap(), [0x01, 0x05]);
        assert!(encode_subscribe(8).is_err());
        assert_eq!(encode_hover(0x0102_0304), [0x02, 0x04, 0x03, 0x02, 0x01]);
    }

    #[test]
    fn service_wrappers_validate_before_calling_the_host() {
        assert!(subscribe(0x80).unwrap_err().contains("stream bits"));
        assert!(subscribe(STREAM_ALL).unwrap_err().contains(SVC_COMBAT_TELEMETRY_SUBSCRIBE));
        assert!(hover(1).unwrap_err().contains(SVC_COMBAT_TELEMETRY_HOVER));
    }
}
