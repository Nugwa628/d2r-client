//! Project server-confirmed Paladin auras for the world host. Selection sends no cast.
//! Read `aurastate` for skills.txt rows with `charclass` pal and `aura` 1. Resolve the state through
//! states.txt and apply the same `aura`, `nooverlays` and `notondead` checks as Meditation
//! (state 48, `super::confirmed_meditation`). Packets 0xA7, 0xA8 and 0xAA confirm active states.
//!
//! Off switch: `D2R_CLIENT_CONFIRMED_AURAS=0`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const ENV: &str = "D2R_CLIENT_CONFIRMED_AURAS";
const MEDITATION_STATE: u16 = super::confirmed_meditation::STATE;

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(ENV).map_or(true, |v| v.trim() != "0"))
}

/// states.txt row id -> the Paladin aura skill whose `aurastate` names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuraStates {
    by_state: BTreeMap<u16, u16>,
    states: Vec<u16>,
}

fn table<'a>(text: &'a str, file: &str) -> Result<(Vec<&'a str>, Vec<Vec<&'a str>>), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    let header = lines.next().ok_or(format!("{file}: empty"))?.split('\t').map(str::trim).collect();
    Ok((header, lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()).collect()))
}

impl AuraStates {
    pub fn parse(skills: &str, states: &str) -> Result<Self, String> {
        let (sh, srows) = table(states, "states.txt")?;
        let col = |h: &[&str], file: &str, n: &str| h.iter().position(|c| *c == n).ok_or_else(|| format!("{file}: no column {n}"));
        let (sname, sid) = (col(&sh, "states.txt", "state")?, col(&sh, "states.txt", "*ID")?);
        let mut ids = BTreeMap::new();
        for (index, r) in srows.iter().enumerate() {
            let cell = |c: usize| r.get(c).copied().unwrap_or("");
            if cell(sid) != index.to_string() {
                return Err(format!("states.txt row {index}: *ID {:?} is not the row index", cell(sid)));
            }
            if let Ok(id) = u16::try_from(index) {
                ids.insert(cell(sname).to_string(), id);
            }
        }
        let (kh, krows) = table(skills, "skills.txt")?;
        let (kid, class, aura, aurastate) = (
            col(&kh, "skills.txt", "*Id")?,
            col(&kh, "skills.txt", "charclass")?,
            col(&kh, "skills.txt", "aura")?,
            col(&kh, "skills.txt", "aurastate")?,
        );
        let mut out = Self::default();
        for r in &krows {
            let cell = |c: usize| r.get(c).copied().unwrap_or("");
            if cell(class) != "pal" || cell(aura) != "1" {
                continue;
            }
            let (Some(&state), Ok(skill)) = (ids.get(cell(aurastate)), cell(kid).parse::<u16>()) else { continue };
            // Meditation names its state for the cue rule (`own_cue`); its overlay has its own draw.
            if out.by_state.insert(state, skill).is_none() && state != MEDITATION_STATE {
                out.states.push(state);
            }
        }
        out.states.sort_unstable();
        Ok(out)
    }

    /// The drawn aura states (Meditation excluded: `super::confirmed_meditation`).
    pub fn states(&self) -> &[u16] {
        &self.states
    }

    /// The Paladin aura skill whose `aurastate` is `state` (Meditation included).
    pub fn skill(&self, state: u16) -> Option<u16> {
        self.by_state.get(&state).copied()
    }

    /// The `aurastate` of the Paladin aura `skill`.
    pub fn state_of(&self, skill: u16) -> Option<u16> {
        self.by_state.iter().find(|&(_, &s)| s == skill).map(|(&state, _)| state)
    }
}

/// Restrict activation cues to the local player's selected auras. Return None to use ordinary state
/// cues when the table or local player is missing or `D2R_CLIENT_AURA_CUE_OWN=0`.
///
/// For 17 of 20 Paladin auras, `auratargetstate` matches `aurastate`. The sounds.txt `Defer Inst`
/// setting suppresses overlapping voices but allows later starts. Keep later recipients silent here.
/// Whether retail plays a cue for those recipients remains unknown.
pub fn own_cue(world: &crate::world::ClientWorld) -> Option<OwnCue> {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("D2R_CLIENT_AURA_CUE_OWN").map_or(true, |v| v.trim() != "0")) {
        return None;
    }
    let table = installed()?;
    let player = world.player_id?;
    let state = |skill: Option<u16>| skill.and_then(|s| table.state_of(s));
    Some(OwnCue {
        own: (0, player),
        selected: [state(world.hud.left_skill), state(world.hud.right_skill)],
        auras: table.by_state.keys().copied().collect(),
        aura_casters: aura_casters(world.monsters.units().filter_map(|m| Some((m.id.0, m.unique_info()?.umods.as_slice())))),
    })
}

/// `monumod.txt` row 30 `aura` (Aura Enchanted; `xfer` 0).
pub const UMOD_AURA: u8 = 30;

/// The monsters (server ids, sorted) whose unique section carries [`UMOD_AURA`]: the casters of a monster aura.
/// An Aura Enchanted unique plays its own aura state's `onsound` once when it newly gets the state (a refresh is
/// silent, a new state after 0xA9 plays again), as the hero's own aura does; its minions only receive the state and
/// stay silent. Off: `D2R_CLIENT_AURA_CUE_CASTER=0` (every monster aura state silent).
pub fn aura_casters<'a>(units: impl Iterator<Item = (u32, &'a [u8])>) -> Vec<u32> {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("D2R_CLIENT_AURA_CUE_CASTER").map_or(true, |v| v.trim() != "0")) {
        return Vec::new();
    }
    let mut out: Vec<u32> = units.filter(|(_, umods)| umods.contains(&UMOD_AURA)).map(|(id, _)| id).collect();
    out.sort_unstable();
    out
}

/// [`own_cue`] for one state frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnCue {
    /// (unit type, id) of the local player.
    pub own: (u8, u32),
    /// The `aurastate` of the selected left / right skill.
    pub selected: [Option<u16>; 2],
    /// Every Paladin aura state (Meditation included).
    pub auras: Vec<u16>,
    /// Aura Enchanted monsters (server ids, sorted), the casters of their aura ([`aura_casters`]).
    pub aura_casters: Vec<u32>,
}

impl OwnCue {
    /// Whether the onsound of `state` set on `unit` stays silent: an aura state that is not the local player's own
    /// selected aura and not an Aura Enchanted monster caster's own aura.
    pub fn silent(&self, unit: (u8, u32), state: u16) -> bool {
        if unit.0 == 1 && self.aura_casters.binary_search(&unit.1).is_ok() {
            return false;
        }
        self.auras.contains(&state) && (unit != self.own || !self.selected.contains(&Some(state)))
    }

    /// True when `state` is a Paladin aura state currently selected on the local player's left or right hand.
    pub fn is_own_selected(&self, unit: (u8, u32), state: u16) -> bool {
        self.auras.contains(&state) && unit == self.own && self.selected.contains(&Some(state))
    }
}

/// The installed table, read once; None (logged once): no aura state is drawn.
pub fn installed() -> Option<&'static AuraStates> {
    static TABLE: OnceLock<Option<AuraStates>> = OnceLock::new();
    TABLE.get_or_init(|| {
        use d2r_assets::item_catalog::CatalogFiles;
        let files = d2r_assets::gamefiles::active()?;
        let read = |rel: &str| CatalogFiles::read(files, rel).and_then(|b| String::from_utf8(b).map_err(|e| e.to_string()));
        read(crate::casts::SKILLS)
            .and_then(|skills| Ok((skills, read(super::STATES_TXT)?)))
            .and_then(|(skills, states)| AuraStates::parse(&skills, &states))
            .inspect(|t| eprintln!("confirmed auras: {} Paladin aura states drawn from the server state", t.states.len()))
            .inspect_err(|e| eprintln!("confirmed auras: no aura states ({e}); only Meditation is drawn"))
            .ok()
    }).as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paladin_aura_rows_name_their_states_without_meditation() {
        let mut states = String::from("state\t*ID\n");
        for i in 0..50 {
            let name = match i {
                33 => "might".to_string(),
                48 => "meditation".to_string(),
                49 => "fanaticism".to_string(),
                _ => format!("s{i}"),
            };
            states.push_str(&format!("{name}\t{i}\n"));
        }
        let skills = "skill\t*Id\tcharclass\taura\taurastate\n\
            Might\t98\tpal\t1\tmight\n\
            Meditation\t120\tpal\t1\tmeditation\n\
            Fanaticism\t122\tpal\t1\tfanaticism\n\
            Holy Fire\t102\tpal\t1\t\n\
            Battle Orders\t149\tbar\t0\tmight\n";
        let t = AuraStates::parse(skills, &states).unwrap();
        assert_eq!(t.states(), [33, 49]);
        assert_eq!((t.skill(33), t.skill(49), t.skill(48)), (Some(98), Some(122), Some(120)));
        assert_eq!((t.state_of(98), t.state_of(120), t.state_of(149)), (Some(33), Some(48), None));
        assert!(AuraStates::parse(skills, &states.replace("might\t33", "might\t34")).is_err(), "*ID must be the row");
    }
}
