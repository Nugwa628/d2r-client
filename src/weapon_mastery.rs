//! Connected Character presentation from the local player's confirmed passive state lists.
//! Select the attack's melee or throwing stat and take the highest positive value
//! whose item-type layer matches the weapon.
//! The stat layer is the server's item-type numbering ([`Numbering`]). The weapon is checked
//! against that wire type, not against the installed skill's `passiveitype` (installed Blade
//! Mastery `blde` covers daggers; a classic server's state carries a sword layer).

use std::collections::BTreeMap;

use d2_gs::unit_states::{SendWidth, UnitStates};

use crate::character_attack::{rows, MASTERY_MELEE_TH, MASTERY_THROW_TH};
use crate::character_damage::{ATTACK, MASTERY_MELEE_DMG, MASTERY_THROW_DMG};
use crate::live_items::{InstanceTail, Place};
use crate::resistance_items::Held;

pub(crate) const ITEM_TYPES_BIN: &str = "data/global/excel/itemtypes.bin";
pub(crate) const THROW: u16 = 2;
const CLAW_STATE: u16 = 152;

/// Installed item types that the server's item-type numbering does not count.
const UNNUMBERED_TYPES: [&str; 6] = ["warl", "blde", "sppl", "grim", "cjwl", "csch"];

/// How the server numbers the item type of a mastery stat (its param).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Numbering {
    /// A D2R-native server: the installed compiled item-type order (no Expansion separator). statecols: never a
    /// session's numbering (the realm server is 1.14d, `server_stats`); kept for the table tests.
    #[cfg_attr(not(test), allow(dead_code))]
    Installed,
    /// A classic server: the installed order without the rows in [`UNNUMBERED_TYPES`].
    Classic,
}

impl Numbering {
    /// The mastery stats' `Send Param Bits` in this server's itemstatcost.txt.
    fn param_bits(self) -> u8 {
        match self {
            Numbering::Installed => 16,
            Numbering::Classic => 8,
        }
    }
}

/// Whether the session's stat ids and state send widths are the mastery stat layout of `numbering`.
pub(crate) fn wire_layout(
    numbering: Numbering, stat_id: impl Fn(&str) -> Option<u16>, width: impl Fn(u16) -> Option<SendWidth>,
) -> bool {
    STATS.into_iter().all(|(name, stat)| {
        stat_id(name) == Some(stat) && width(stat).is_some_and(|width| {
            width.bits == 11 && width.param_bits == numbering.param_bits() && width.signed
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClawContext {
    Outside,
    KnownZero,
    NeedsState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Melee,
    Throw,
}

const MASTERY_SKILLS: [(u16, u16, &str, Mode); 6] = [
    (127, 74, "blde", Mode::Melee),
    (128, 75, "axe", Mode::Melee),
    (129, 76, "blun", Mode::Melee),
    (134, 77, "pole", Mode::Melee),
    (135, 78, "thro", Mode::Throw),
    (136, 79, "spea", Mode::Melee),
];

struct Passive {
    state: u16,
    kind: &'static str,
    mode: Mode,
}

struct Action {
    mode: Mode,
    includes: Vec<String>,
    excludes: Vec<String>,
}

pub struct Rules {
    claw: bool,
    passives: Vec<Passive>,
    actions: BTreeMap<u16, Action>,
    throwable: BTreeMap<String, bool>,
    /// Item-type code by wire layer; `None` when a classic numbering misses an unnumbered row.
    wire_types: Option<Vec<String>>,
    /// itemtypes.txt `Equiv1` / `Equiv2` by code.
    equiv: BTreeMap<String, [String; 2]>,
}

fn cell<'a>(header: &[&str], row: &[&'a str], name: &str) -> Option<&'a str> {
    row.get(header.iter().position(|&column| column == name)?).copied()
}

impl Rules {
    pub(crate) fn parse(
        itemtypes: &str, compiled_types: &[u8], skills: &str, states: &str, numbering: Numbering,
    ) -> Option<Self> {
        // Installed 3.3 itemtypes.bin records have a four-byte code at offset zero. Cross-check
        // every text code in compiled order before trusting any index or Throwable flag.
        const RECORD_BYTES: usize = 232;
        let (header, types) = rows(itemtypes);
        let mut types = types.iter().filter(|row| row.first().copied() != Some("Expansion"));
        let (count, records) = compiled_types.split_at_checked(4)?;
        let count = u32::from_le_bytes(count.try_into().ok()?) as usize;
        if records.len().checked_div(RECORD_BYTES)? != count || records.len() % RECORD_BYTES != 0 {
            return None;
        }
        let mut layers = BTreeMap::new();
        let mut throwable = BTreeMap::new();
        let mut wire_types = Vec::new();
        let mut equiv = BTreeMap::new();
        for (index, record) in records.chunks_exact(RECORD_BYTES).enumerate() {
            let row = types.next()?;
            let code = cell(&header, row, "Code")?;
            let wire_code = std::str::from_utf8(&record[..4]).ok()?.trim_end_matches(['\0', ' ']);
            if wire_code != code {
                return None;
            }
            if numbering == Numbering::Installed || !UNNUMBERED_TYPES.contains(&code) {
                wire_types.push(code.to_owned());
            }
            if code.is_empty() {
                continue;
            }
            let parent = |key: &str| cell(&header, row, key).unwrap_or("").to_owned();
            equiv.insert(code.to_owned(), [parent("Equiv1"), parent("Equiv2")]);
            let can_throw = match cell(&header, row, "Throwable")? {
                "1" => true,
                "" | "0" => false,
                _ => return None,
            };
            if layers.insert(code, u16::try_from(index).ok()?).is_some() {
                return None;
            }
            throwable.insert(code.to_owned(), can_throw);
        }
        if types.next().is_some() {
            return None;
        }
        let wire_types = (numbering == Numbering::Installed || UNNUMBERED_TYPES.iter().all(|code| layers.contains_key(code)))
            .then_some(wire_types);

        let (skill_header, skills) = rows(skills);
        let (state_header, states) = rows(states);
        let claw = (|| {
            let mut matching = skills.iter().filter(|row| cell(&skill_header, row, "*Id") == Some("252"));
            let row = matching.next()?;
            let read = |key| cell(&skill_header, row, key);
            if matching.next().is_some() || read("charclass")? != "ass" || read("passive")? != "1"
                || read("passiveitype")? != "h2h" || read("passivestate")? != "clawmastery"
                || read("passivestat1")? != "passive_mastery_melee_th"
                || read("passivestat2")? != "passive_mastery_melee_dmg"
            {
                return None;
            }
            let mut matching = states.iter().filter(|row| cell(&state_header, row, "state") == Some("clawmastery"));
            let row = matching.next()?;
            (matching.next().is_none() && cell(&state_header, row, "*ID")?.parse().ok() == Some(CLAW_STATE)
                && cell(&state_header, row, "nosend")? == "" && layers.contains_key("h2h")).then_some(())
        })().is_some();
        let mut passives = Vec::new();
        for (skill, state, kind, mode) in MASTERY_SKILLS {
            let id = skill.to_string();
            let mut matching = skills.iter().filter(|row| cell(&skill_header, row, "*Id") == Some(id.as_str()));
            let row = matching.next()?;
            let read = |key: &str| cell(&skill_header, row, key);
            if matching.next().is_some() || read("charclass")? != "bar" || read("passive")? != "1"
                || read("passiveitype")? != kind
            {
                return None;
            }
            let expected = match mode {
                Mode::Melee => ["passive_mastery_melee_th", "passive_mastery_melee_dmg"],
                Mode::Throw => ["passive_mastery_throw_th", "passive_mastery_throw_dmg"],
            };
            if [read("passivestat1")?, read("passivestat2")?] != expected {
                return None;
            }
            let name = read("passivestate")?;
            let mut matching = states.iter().filter(|row| cell(&state_header, row, "state") == Some(name));
            let row = matching.next()?;
            if matching.next().is_some() || cell(&state_header, row, "*ID")?.parse().ok() != Some(state)
                || cell(&state_header, row, "nosend")? != ""
            {
                return None;
            }
            if !layers.contains_key(kind) {
                return None;
            }
            passives.push(Passive { state, kind, mode });
        }

        let mut actions = BTreeMap::new();
        for row in &skills {
            let read = |key: &str| cell(&skill_header, row, key);
            let Some(skill) = read("*Id").and_then(|id| id.parse().ok()) else { continue };
            let Some(action) = Action::read(skill, read) else { continue };
            if actions.insert(skill, action).is_some() {
                return None;
            }
        }
        Some(Self { claw, passives, actions, throwable, wire_types, equiv })
    }

    /// The item type of a mastery stat's wire layer when it is `kind` or one of its installed subtypes.
    fn wire_type(&self, param: u32, kind: &str) -> Option<&str> {
        let code = self.wire_types.as_ref()?.get(usize::try_from(param).ok()?)?.as_str();
        let mut open: Vec<&str> = [code].into_iter().filter(|code| !code.is_empty()).collect();
        let mut seen = Vec::new();
        while let Some(next) = open.pop() {
            if next == kind {
                return Some(code);
            }
            if seen.contains(&next) {
                continue;
            }
            seen.push(next);
            open.extend(self.equiv.get(next).into_iter().flatten().map(String::as_str).filter(|parent| !parent.is_empty()));
        }
        None
    }
}

impl Action {
    fn read<'a>(skill: u16, read: impl Fn(&str) -> Option<&'a str>) -> Option<Self> {
        if !matches!(read("weapsel")?, "" | "0") || !matches!(read("Kick")?, "" | "0")
            || ["itypeb1", "itypeb2", "itypeb3", "etypeb1", "etypeb2"].into_iter().any(|key| read(key) != Some(""))
        {
            return None;
        }
        let range = read("range")?;
        let anim = read("anim")?;
        let first = read("itypea1")?;
        let mode = match (skill, range, anim, first) {
            (ATTACK, "both", "A1", "weap") => Mode::Melee,
            (THROW, "rng", "TH", "thro") if read("SrcDam")? == "128" => Mode::Throw,
            (_, "h2h", "A1" | "A2", "mele" | "weap" | "spea") => Mode::Melee,
            _ => return None,
        };
        let codes = |names: &[&str]| {
            names.iter().filter_map(|name| read(name)).filter(|code| !code.is_empty()).map(str::to_owned).collect()
        };
        Some(Self {
            mode,
            includes: codes(&["itypea1", "itypea2", "itypea3"]),
            excludes: codes(&["etypea1", "etypea2"]),
        })
    }
}

/// One snapshot of the joined local player and of the same installed item catalog used by the sheet.
pub struct Inputs<'a> {
    pub claw: ClawContext,
    pub rules: Option<&'a Rules>,
    pub states: Option<&'a UnitStates>,
    pub primary_type: &'a dyn Fn(u32) -> Option<&'a str>,
    pub is_type: &'a dyn Fn(u32, &str) -> Option<bool>,
    pub current_weapon: bool,
}

impl Inputs<'_> {
    pub(crate) fn has_passive_state(&self) -> bool {
        self.states.is_some_and(|states| states.has(CLAW_STATE) || MASTERY_SKILLS.iter().any(|&(_, state, _, _)| states.has(state)))
    }

    pub(crate) fn missing_claw_state(&self, skill: u16, weapon: &Held) -> bool {
        skill == ATTACK && self.claw == ClawContext::NeedsState
            && (self.is_type)(weapon.id, "h2h") != Some(false)
            && !self.states.is_some_and(|states| states.has(CLAW_STATE))
    }

    fn action(&self, skill: u16, weapon: &Held) -> Option<&Action> {
        let rules = self.rules?;
        let action = rules.actions.get(&skill)?;
        if !self.current_weapon {
            return None;
        }
        let mut included = false;
        for code in &action.includes {
            included |= (self.is_type)(weapon.id, code)?;
        }
        for code in &action.excludes {
            if (self.is_type)(weapon.id, code)? {
                return None;
            }
        }
        if !included {
            return None;
        }
        if action.mode == Mode::Throw {
            // descdam 3 is the ordinary throw. The explicit left-hand and dual-wield
            // handlers need separate hand/merge rules. Only a sole right-arm weapon qualifies.
            if weapon.place != Place::Equipped(4)
                || !*rules.throwable.get((self.primary_type)(weapon.id)?)?
                || !matches!(weapon.tail, InstanceTail::Decoded { tail, .. } if tail.quantity.value().is_some_and(|quantity| quantity > 0))
            {
                return None;
            }
        }
        Some(action)
    }

    pub(crate) fn is_throw(&self, skill: u16, weapon: &Held) -> bool {
        self.action(skill, weapon).is_some_and(|action| action.mode == Mode::Throw)
    }

    pub(crate) fn bonus(
        &self, skill: u16, weapon: &Held, stats: [u16; 2], state_count: [usize; 2],
    ) -> Option<i32> {
        let mode = self.action(skill, weapon)?.mode;
        let index = usize::from(mode == Mode::Throw);
        let stat = stats[index];
        let states = self.states?;
        if let Some(values) = states.observe_state(CLAW_STATE)? {
            if self.claw == ClawContext::Outside || skill != ATTACK || state_count != [1, 0]
                || MASTERY_SKILLS.iter().any(|&(_, state, _, _)| states.has(state))
                || values.iter().any(|value| !matches!(value.stat, 342..=344))
            {
                return None;
            }
            let value = values.iter().find(|value| value.stat == stat)?;
            let rules = self.rules?;
            if !rules.claw || !(1..1023).contains(&value.value) {
                return None;
            }
            let kind = rules.wire_type(value.param, "h2h")?;
            return Some(if (self.is_type)(weapon.id, kind)? { value.value } else { 0 });
        }
        if self.claw != ClawContext::Outside && MASTERY_SKILLS.iter().any(|&(_, state, _, _)| states.has(state)) {
            return None;
        }
        let mut reported = 0;
        let mut bonus = 0;
        for passive in self.rules?.passives.iter().filter(|passive| passive.mode == mode) {
            let Some(values) = states.observe_state(passive.state)? else { continue };
            let mut matching = values.iter().filter(|value| value.stat == stat);
            let value = matching.next()?;
            // Installed mastery AR/damage is signed 11-bit with a 16-bit param. A wire
            // endpoint may be a saturation and an active state without a stat is incomplete.
            if matching.next().is_some() || !(1..1023).contains(&value.value) {
                return None;
            }
            let kind = self.rules?.wire_type(value.param, passive.kind)?;
            reported += 1;
            if (self.is_type)(weapon.id, kind)? {
                bonus = bonus.max(value.value);
            }
        }
        (reported == state_count[index]).then_some(bonus)
    }
}

/// The exact installed stat ids and state widths consumed by this display.
pub(crate) const STATS: [(&str, u16); 4] = [
    ("passive_mastery_melee_th", MASTERY_MELEE_TH),
    ("passive_mastery_melee_dmg", MASTERY_MELEE_DMG),
    ("passive_mastery_throw_th", MASTERY_THROW_TH),
    ("passive_mastery_throw_dmg", MASTERY_THROW_DMG),
];

#[cfg(test)]
mod panel_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::resistance_items::Types;
    use d2_gs::unit_states::{StateMessage, StateStat};
    use d2_items::items::{ItemFlags, ItemQuality};
    use d2r_assets::item_catalog::{WireNames, WireRow};

    pub(crate) const PLAYER: u32 = 7;

    /// Installed compiled order, trimmed: `warl` among the class rows and the appended rows are
    /// not on the wire, so swor is layer 2 and h2h layer 9 there.
    const TYPES: [(&str, &str, &str, &str); 17] = [
        ("weap", "", "", ""), ("mele", "weap", "", ""), ("swor", "blde", "", ""), ("knif", "blde", "", ""),
        ("axe", "mele", "", ""), ("blun", "mele", "", ""), ("pole", "sppl", "", ""), ("spea", "sppl", "", ""),
        ("thro", "weap", "", "1"), ("warl", "", "", ""), ("h2h", "mele", "assn", ""), ("assn", "", "", ""),
        ("blde", "mele", "", ""), ("sppl", "mele", "", ""), ("grim", "", "", ""), ("cjwl", "", "", ""),
        ("csch", "", "", ""),
    ];
    pub(crate) const SWOR: u32 = 2;
    pub(crate) const AXE: u32 = 4;
    pub(crate) const BLUN: u32 = 5;
    pub(crate) const POLE: u32 = 6;
    pub(crate) const SPEA: u32 = 7;
    pub(crate) const THRO: u32 = 8;
    const H2H: u32 = 9;
    /// The installed compiled index of `blde`, which is not a wire layer.
    const INSTALLED_BLDE: u32 = 12;

    fn tables(types: &[(&str, &str, &str, &str)]) -> (String, Vec<u8>, String, String) {
        let mut text = String::from("ItemType\tCode\tEquiv1\tEquiv2\tThrowable\n");
        let mut bin = u32::try_from(types.len()).unwrap().to_le_bytes().to_vec();
        for (i, (code, e1, e2, throw)) in types.iter().enumerate() {
            if i == 9 {
                text.push_str("Expansion\t\t\t\t\n");
            }
            text.push_str(&format!("t{i}\t{code}\t{e1}\t{e2}\t{throw}\n"));
            let mut record = [0u8; 232];
            record[..code.len()].copy_from_slice(code.as_bytes());
            bin.extend(record);
        }
        let header = "skill\t*Id\tcharclass\tpassive\tpassiveitype\tpassivestate\tpassivestat1\tpassivestat2\tweapsel\tKick\trange\tanim\titypea1\titypea2\titypea3\tetypea1\tetypea2\titypeb1\titypeb2\titypeb3\tetypeb1\tetypeb2\tSrcDam";
        let mut skills = vec![header.to_owned(), "Attack\t0\t\t\t\t\t\t\t\t\tboth\tA1\tweap\t\t\ttpot\t\t\t\t\t\t\t128".to_owned()];
        for (id, class, kind, state, th, dmg) in [
            (127, "bar", "blde", "blademastery", "passive_mastery_melee_th", "passive_mastery_melee_dmg"),
            (128, "bar", "axe", "axemastery", "passive_mastery_melee_th", "passive_mastery_melee_dmg"),
            (129, "bar", "blun", "macemastery", "passive_mastery_melee_th", "passive_mastery_melee_dmg"),
            (134, "bar", "pole", "polearmmastery", "passive_mastery_melee_th", "passive_mastery_melee_dmg"),
            (135, "bar", "thro", "throwingmastery", "passive_mastery_throw_th", "passive_mastery_throw_dmg"),
            (136, "bar", "spea", "spearmastery", "passive_mastery_melee_th", "passive_mastery_melee_dmg"),
            (252, "ass", "h2h", "clawmastery", "passive_mastery_melee_th", "passive_mastery_melee_dmg"),
        ] {
            skills.push(format!("s{id}\t{id}\t{class}\t1\t{kind}\t{state}\t{th}\t{dmg}\t\t\tnone\tSC\t\t\t\t\t\t\t\t\t\t\t"));
        }
        let states = "state\t*ID\tnosend\nblademastery\t74\t\naxemastery\t75\t\nmacemastery\t76\t\npolearmmastery\t77\t\nthrowingmastery\t78\t\nspearmastery\t79\t\nclawmastery\t152\t\n";
        (text, bin, skills.join("\n") + "\n", states.to_owned())
    }

    pub(crate) fn authored_rules() -> Rules {
        let (text, bin, skills, states) = tables(&TYPES);
        Rules::parse(&text, &bin, &skills, &states, Numbering::Classic).expect("authored mastery tables")
    }

    /// The server's mastery states for a Barbarian with every mastery: `(state, stat, layer, value)`.
    pub(crate) fn barbarian_states(layers: [u32; 6]) -> UnitStates {
        let [swor, axe, blun, pole, thro, spea] = layers;
        let rows = [(74, 342, swor, 180), (75, 342, axe, 150), (76, 342, blun, 140), (77, 342, pole, 130), (78, 345, thro, 120), (79, 342, spea, 110)];
        let states = rows.iter().map(|&(state, stat, param, value)| {
            (state, Some(vec![StateStat { stat, param, value }, StateStat { stat: stat + 1, param, value: value / 2 }]))
        }).collect();
        let mut out = UnitStates::new(0, PLAYER);
        out.apply(&StateMessage::All { unit_type: 0, unit_id: PLAYER, states });
        out
    }

    pub(crate) fn weapon(id: u32, tail: &InstanceTail) -> Held<'_> {
        Held {
            id,
            code: Some("xyz"),
            place: Place::Equipped(4),
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Magic),
            row: WireRow::NotDecoded,
            names: WireNames::Magic { prefix: 0, suffix: 0 },
            tail,
            types: Some(Types { weapon: true, ..Types::default() }),
            secondary_weapon: false,
        }
    }

    /// Weapon ids of the fixtures and their installed type chains.
    pub(crate) const SWORD: u32 = 1;
    pub(crate) const DAGGER: u32 = 2;
    pub(crate) const HAND_AXE: u32 = 3;
    pub(crate) const KATAR: u32 = 4;
    pub(crate) const BOW: u32 = 5;
    pub(crate) fn chain(id: u32) -> Option<&'static [&'static str]> {
        Some(match id {
            SWORD => &["swor", "blde", "mele", "weap"],
            DAGGER => &["knif", "blde", "mele", "weap"],
            HAND_AXE => &["axe", "mele", "weap"],
            KATAR => &["h2h", "mele", "assn", "weap"],
            BOW => &["bow", "miss", "weap"],
            _ => return None,
        })
    }

    fn bonus(rules: &Rules, states: &UnitStates, claw: ClawContext, id: u32, stat: [u16; 2]) -> Option<i32> {
        let is_type = |id: u32, code: &str| chain(id).map(|chain| chain.contains(&code));
        let primary_type = |id: u32| chain(id).map(|chain| chain[0]);
        let inputs = Inputs { claw, rules: Some(rules), states: Some(states), primary_type: &primary_type, is_type: &is_type, current_weapon: true };
        let all = states.stats()?;
        let count = stat.map(|stat| all.iter().filter(|value| value.stat == stat).count());
        inputs.bonus(ATTACK, &weapon(id, &InstanceTail::NotDecoded), stat, count)
    }

    #[test]
    fn wire_layers_skip_the_unnumbered_installed_rows() {
        let rules = authored_rules();
        assert_eq!(rules.wire_types.as_ref().map(Vec::len), Some(11));
        assert_eq!(rules.wire_type(SWOR, "blde"), Some("swor"), "a sword layer belongs to Blade Mastery");
        assert_eq!(rules.wire_type(H2H, "h2h"), Some("h2h"));
        assert_eq!(rules.wire_type(AXE, "blde"), None, "another mastery's layer");
        assert_eq!(rules.wire_type(INSTALLED_BLDE, "blde"), None, "the installed index is not a wire layer");
        assert_eq!(rules.wire_type(0, ""), None);
        let without: Vec<_> = TYPES.iter().copied().filter(|t| t.0 != "csch").collect();
        let (text, bin, skills, states) = tables(&without);
        let rules = Rules::parse(&text, &bin, &skills, &states, Numbering::Classic).unwrap();
        assert_eq!(rules.wire_type(SWOR, "blde"), None, "an unnumbered row missing from the install: no numbering");
        let rules = Rules::parse(&text, &bin, &skills, &states, Numbering::Installed).unwrap();
        assert_eq!(rules.wire_type(INSTALLED_BLDE, "blde"), Some("blde"), "a native server numbers every installed row");
        assert_eq!(rules.wire_type(H2H, "h2h"), None, "the native index of the classic claw layer is warl");
    }

    #[test]
    fn mastery_stats_accept_the_layout_of_the_session_server() {
        let isc = |param: u8| format!(
            "Stat	ID	Signed	Send Bits	Send Param Bits
{}",
            STATS.iter().map(|(name, id)| format!("{name}	{id}	1	11	{param}
")).collect::<String>(),
        );
        let stat_id = |name: &str| STATS.iter().find(|s| s.0 == name).map(|s| s.1);
        let layout = |numbering, param| {
            let widths = crate::server_stats::parse_send_widths(&isc(param)).unwrap();
            wire_layout(numbering, stat_id, |stat| widths.get(&stat).copied())
        };
        assert!(layout(Numbering::Classic, 8), "a classic server's table");
        assert!(layout(Numbering::Installed, 16), "the installed table on a native server");
        assert!(!layout(Numbering::Classic, 16) && !layout(Numbering::Installed, 8), "mixed layouts");
        assert!(!wire_layout(Numbering::Classic, |_| None, |_| None), "unknown stats");
    }

    #[test]
    fn barbarian_masteries_follow_the_wire_layer_of_each_state() {
        let rules = authored_rules();
        let states = barbarian_states([SWOR, AXE, BLUN, POLE, THRO, SPEA]);
        let melee = [342, 345];
        assert_eq!(bonus(&rules, &states, ClawContext::Outside, SWORD, melee), Some(180), "Crystal Sword: the sword layer");
        assert_eq!(bonus(&rules, &states, ClawContext::Outside, HAND_AXE, melee), Some(150));
        assert_eq!(bonus(&rules, &states, ClawContext::Outside, DAGGER, melee), Some(0), "a dagger is not a sword on the wire");
        assert_eq!(bonus(&rules, &states, ClawContext::Outside, BOW, melee), Some(0), "no mastery for the weapon");
        assert_eq!(bonus(&rules, &states, ClawContext::Outside, SWORD, [343, 346]), Some(90), "the damage stat");
        // The installed layers (blde at its compiled index) are not what the server sends.
        let installed = barbarian_states([INSTALLED_BLDE, AXE, BLUN, POLE, THRO, SPEA]);
        assert_eq!(bonus(&rules, &installed, ClawContext::Outside, SWORD, melee), None);
        // A state whose layer is another mastery's type is not confirmed.
        let swapped = barbarian_states([AXE, SWOR, BLUN, POLE, THRO, SPEA]);
        assert_eq!(bonus(&rules, &swapped, ClawContext::Outside, SWORD, melee), None);
        // An unknown weapon type stays unconfirmed.
        assert_eq!(bonus(&rules, &states, ClawContext::Outside, 99, melee), None);
    }

    #[test]
    fn claw_mastery_reads_the_wire_claw_layer() {
        let rules = authored_rules();
        let claw = |param| {
            let mut states = UnitStates::new(0, PLAYER);
            let stats = vec![StateStat { stat: 342, param, value: 60 }, StateStat { stat: 343, param, value: 40 }];
            states.apply(&StateMessage::All { unit_type: 0, unit_id: PLAYER, states: vec![(CLAW_STATE, Some(stats))] });
            states
        };
        assert_eq!(bonus(&rules, &claw(H2H), ClawContext::NeedsState, KATAR, [342, 345]), Some(60));
        assert_eq!(bonus(&rules, &claw(H2H), ClawContext::NeedsState, SWORD, [342, 345]), Some(0));
        assert_eq!(bonus(&rules, &claw(H2H + 1), ClawContext::NeedsState, KATAR, [342, 345]), None, "the installed h2h index");
    }

    struct Raw(BTreeMap<&'static str, Vec<u8>>);

    impl d2r_assets::item_catalog::CatalogFiles for Raw {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).cloned().ok_or_else(|| format!("{rel}: not read"))
        }
        fn contains(&self, rel: &str) -> bool {
            self.0.contains_key(rel)
        }
    }

    #[test]
    #[ignore = "requires installed D2R tables"]
    fn installed_tables_number_the_server_mastery_layers() {
        use d2r_assets::item_catalog::{ItemCatalog, ItemCode};
        let mut casc = d2r_assets::casc::CascSource::locate().expect("installed D2R data");
        let mut raw = BTreeMap::new();
        for path in [d2r_assets::item_catalog::ITEMTYPES, ITEM_TYPES_BIN, "data/global/excel/skills.txt", "data/global/excel/states.txt",
                     "data/global/excel/weapons.txt", "data/global/excel/armor.txt", "data/global/excel/misc.txt"] {
            raw.insert(path, casc.read_raw(path).unwrap());
        }
        let text = |path: &str| String::from_utf8_lossy(&raw[path]).into_owned();
        let rules = Rules::parse(&text(d2r_assets::item_catalog::ITEMTYPES), &raw[ITEM_TYPES_BIN],
                                 &text("data/global/excel/skills.txt"), &text("data/global/excel/states.txt"), Numbering::Classic).expect("installed rules");
        assert!(rules.claw);
        // The layers the server writes on its mastery states.
        let wire = [(30, "blde", "swor"), (28, "axe", "axe"), (57, "blun", "blun"), (34, "pole", "pole"), (48, "thro", "thro"), (33, "spea", "spea"), (67, "h2h", "h2h")];
        for (param, kind, code) in wire {
            assert_eq!(rules.wire_type(param, kind), Some(code), "layer {param}");
        }
        assert_eq!(rules.wire_types.as_ref().map(Vec::len), Some(103));
        assert_eq!(rules.wire_type(104, "blde"), None, "installed blde index");
        assert_eq!(rules.wire_type(68, "h2h"), None, "installed h2h index");

        let catalog = ItemCatalog::load(&Raw(raw), "enUS");
        let codes = [(SWORD, "crs"), (DAGGER, "dgr"), (HAND_AXE, "hax"), (KATAR, "ktr"), (BOW, "sbw")];
        let entry = |id: u32| codes.iter().find(|c| c.0 == id).and_then(|c| ItemCode::new(c.1)).and_then(|code| catalog.resolve(&code));
        let is_type = |id: u32, code: &str| entry(id).filter(|e| !e.type_chain.is_empty()).map(|e| e.is_type(code));
        let primary_type = |id: u32| entry(id).map(|e| e.type_code.as_str());
        let states = barbarian_states([30, 28, 57, 34, 48, 33]);
        let all = states.stats().unwrap();
        let count = [342, 345].map(|stat| all.iter().filter(|value| value.stat == stat).count());
        let inputs = Inputs { claw: ClawContext::Outside, rules: Some(&rules), states: Some(&states), primary_type: &primary_type, is_type: &is_type, current_weapon: true };
        let tail = InstanceTail::NotDecoded;
        let b = |id| inputs.bonus(ATTACK, &weapon(id, &tail), [342, 345], count);
        assert_eq!(b(SWORD), Some(180), "Crystal Sword");
        assert_eq!(b(HAND_AXE), Some(150), "Hand Axe");
        assert_eq!(b(DAGGER), Some(0), "Dagger: installed blde, wire swor");
        assert_eq!(b(BOW), Some(0), "Short Bow: no mastery");
    }
}
