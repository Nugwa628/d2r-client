//! Queue state overlay cues for the world host through [`super::Wire::take_state_overlays`].
//!
//! - Process each 0xA7, 0xA8 and listed 0xAA state, including refreshes. Skip generic overlays for
//!   `nooverlays`, for `notondead` on dead units and for monsters with monstats2 `noOvly`.
//!   Rows with overlay.txt `version` >= 100 require Expansion.
//! - The states.txt `aura` flag links overlays to their state. Suppress `castoverlay` when another
//!   linked state is active. Otherwise play the cast once (type 4, linked 9) before starting
//!   `overlay1`..`overlay4`. Without a cast the loops start immediately.
//! - Linked loops (type 8) persist through refreshes while the state remains active. Unlinked
//!   loops (type 3) restart on refresh and run until removed.
//! - 0xA9 plays `removerlay` once and removes the loops and their `1ofN` variants even if the state
//!   was absent. Leave the cast running. Unit removal (0x0A) and act load discard overlays.
//!
//! HOST POLICY: the unit seed is not known to the client: the `1ofN` row is `unit id % 1ofN`.
//! HYPOTHESIS (castoverlay): overlay.txt `Character` names the HD folder,
//! `data/hd/overlays/<Character>/<overlay>.json`.
//! Off switch: `D2R_CLIENT_STATE_OVERLAYS=0` (no cues; the state facts and sounds stay).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

#[cfg(feature = "world")]
mod backlight;
#[cfg(feature = "world")]
pub(super) use backlight::Backlight;

pub const OVERLAY_TXT: &str = "data/global/excel/overlay.txt";
pub const MONSTATS_TXT: &str = "data/global/excel/monstats.txt";
pub const MONSTATS2_TXT: &str = "data/global/excel/monstats2.txt";
pub const OFF_ENV: &str = "D2R_CLIENT_STATE_OVERLAYS";

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(OFF_ENV).map_or(true, |v| v.trim() != "0"))
}

/// The states.txt overlay columns of one row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayColumns {
    /// `aura`: the overlays are linked to the state (type 8 / 9).
    pub aura: bool,
    /// `nooverlays`: the generic rule draws nothing.
    pub no_overlays: bool,
    pub cast: Option<String>,
    /// `overlay1`..`overlay4`.
    pub holds: Vec<String>,
    /// `removerlay`.
    pub removal: Option<String>,
    /// The row's number has a state function here ([`function_name`]) but the row names another state: its columns decide.
    pub repurposed: bool,
}

/// The states.txt name of a state number whose overlays follow its own function instead of the row's columns.
fn function_name(state: u16) -> Option<&'static str> {
    Some(match state {
        14 => "bonearmor",
        31 => "venomclaws",
        62 => "openwounds",
        99 => "redeemed",
        117 => "maul",
        120 => "feralrage",
        122 => "progressive_damage",
        123 => "progressive_steal",
        124 => "progressive_other",
        125 => "progressive_fire",
        126 => "progressive_cold",
        127 => "progressive_lightning",
        139 => "wolf",
        140 => "bear",
        151 => "cyclonearmor",
        172 => "restinpeace",
        _ => return None,
    })
}

impl OverlayColumns {
    /// `state`: the row's place, which is the number the server sends.
    pub fn read(t: &d2r_audio::tables::Tsv, state: usize, r: &[String]) -> Self {
        let cell = |c: &str| Some(t.get(r, c).trim().to_owned()).filter(|s| !s.is_empty());
        let no_overlays = t.get(r, "nooverlays").trim() == "1";
        // `nooverlays = 1` rows use overlay3/4 as setfunc tier placeholders rather than simultaneous loop holds.
        let hold_cols: &[&str] = if no_overlays {
            &["overlay1", "overlay2"]
        } else {
            &["overlay1", "overlay2", "overlay3", "overlay4"]
        };
        Self {
            aura: t.get(r, "aura").trim() == "1",
            no_overlays,
            cast: cell("castoverlay"),
            holds: hold_cols.iter().copied().filter_map(cell).collect(),
            removal: cell("removerlay"),
            repurposed: u16::try_from(state).ok().and_then(function_name)
                .zip(cell("state")).is_some_and(|(own, name)| !name.eq_ignore_ascii_case(own)),
        }
    }
}

/// One cue by the classic rule (module notes), with states.txt overlay names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateOverlay {
    /// Play `cast` once, then `holds`. The `aura` flag determines `linked`.
    Set { unit: (u8, u32), state: u16, cast: Option<String>, holds: Vec<String>, linked: bool },
    /// Play `removal` once and remove `ends` with all their `1ofN` variants.
    Off { unit: (u8, u32), state: u16, removal: Option<String>, ends: Vec<String> },
    /// The unit left (0x0A): all its overlays end.
    Clear { unit: (u8, u32) },
    /// Act load: every overlay ends.
    ClearAll,
}

/// Assassin Martial Arts charge-up states (`states.txt` 122..127, `nooverlays = 1`, classic `setfunc 19`):
/// each state carries its live charge count (1..=3) in `itemstatcost` `progressive_*` stat `318..=323` on `0xA8`/`0xAA`.
fn progressive_state_spec(state: u16) -> Option<(u16, [&'static str; 3])> {
    match state {
        122 => Some((318, ["progressive_damage_1", "progressive_damage_2", "progressive_damage_3"])),
        123 => Some((319, ["progressive_steal_1", "progressive_steal_2", "progressive_steal_3"])),
        124 => Some((320, ["progressive_other_1", "progressive_other_2", "progressive_other_3"])),
        125 => Some((321, ["progressive_fire_1", "progressive_fire_2", "progressive_fire_3"])),
        126 => Some((322, ["progressive_cold_1", "progressive_cold_2", "progressive_cold_3"])),
        127 => Some((323, ["progressive_lightning_1", "progressive_lightning_2", "progressive_lightning_3"])),
        _ => None,
    }
}

/// Five orbiting charge tiers for Maul (117) and Feral Rage (120), states.txt `setfunc` 16.
const MAUL_TIERS: [&str; 5] = ["maul1", "maul2", "maul3", "maul4", "maul5"];
const FERAL_RAGE_TIERS: [&str; 5] = ["feralrage1", "feralrage2", "feralrage3", "feralrage4", "feralrage5"];

/// Infer Maul (117) or Feral Rage (120) charge tier (1..=5) from confirmed 0xA8/0xAA stats
/// (`skills.txt` 232 `lifedrainmindam` stat 60 = `4 * charges` / `progressive_steal` stat 319;
/// `skills.txt` 233 `damagepercent` stat 25 = `30 * charges` / `attackrate` stat 68 = `3 * charges` / `progressive_damage` stat 318).
pub fn druid_charge_tier(state: u16, stats: Option<&[d2_gs::unit_states::StateStat]>) -> usize {
    let Some(list) = stats else { return 1 };
    let val = |stat_id: u16| list.iter().find(|s| s.stat == stat_id).map(|s| s.value);
    let raw = match state {
        117 => val(318)
            .or_else(|| val(25).map(|v| (v + 15) / 30))
            .or_else(|| val(68).map(|v| (v + 1) / 3))
            .unwrap_or(1),
        120 => val(319)
            .or_else(|| val(60).map(|v| (v + 2) / 4))
            .unwrap_or(1),
        _ => 1,
    };
    raw.clamp(1, 5) as usize
}

/// States with `nooverlays = 1` whose classic `setfunc` adds explicit overlays:
/// - 14 `bonearmor` (`setfunc 6`): row `bonearmor_cast` + `bonearmor_front`
/// - 151 `cyclonearmor` (`setfunc 8`): `cyclonearmor1back` (only non-empty HD Cyclone Armor entity)
/// - 117 `maul` (`setfunc 16`): `maul1`..`maul5` (tiered orbiting green orb, handled in `on_set_with_stats`)
/// - 120 `feralrage` (`setfunc 16`): `feralrage1`..`feralrage5` (tiered orbiting red orb, handled in `on_set_with_stats`)
fn custom_state_holds(state: u16) -> Option<&'static [&'static str]> {
    match state {
        151 => Some(&["cyclonearmor1back"]),
        117 => Some(&MAUL_TIERS),
        120 => Some(&FERAL_RAGE_TIERS),
        // Open Wounds (states.txt 62, `cltactivefunc` 85) uses periodic `blood1` (`blood_small_01.json`).
        62 => Some(&["blood1"]),
        _ => None,
    }
}

/// Bone Armor (14, `setfunc` 6) and [`custom_state_holds`] use state-specific timing.
/// Whether their loops should wait for the cast remains unknown. A row that repurposes the number follows the generic timing.
pub fn own_state_function(state: u16, cols: Option<&OverlayColumns>) -> bool {
    !cols.is_some_and(|cols| cols.repurposed) && (state == 14 || custom_state_holds(state).is_some())
}

/// The cue of a set state (`None`: the generic rule draws nothing). `others_aura`: the unit holds another `aura` state.
pub fn on_set(unit: (u8, u32), state: u16, cols: &OverlayColumns, others_aura: bool) -> Option<StateOverlay> {
    if let Some(custom) = custom_state_holds(state).filter(|_| !cols.repurposed) {
        return Some(StateOverlay::Set {
            unit,
            state,
            cast: None,
            holds: custom.iter().map(|s| (*s).to_owned()).collect(),
            linked: cols.aura,
        });
    }
    if cols.no_overlays && (state != 14 || cols.repurposed) {
        return None;
    }
    let cast = cols.cast.clone().filter(|_| !(cols.aura && others_aura));
    (cast.is_some() || !cols.holds.is_empty()).then(|| StateOverlay::Set { unit, state, cast, holds: cols.holds.clone(), linked: cols.aura })
}

/// State-set overlay cues with wire `StateStat`s (handles tiered Martial Arts charge-up orbs `122..=127`
/// and Assassin Venom `31` `venomclaws` cast burst).
pub fn on_set_with_stats(
    unit: (u8, u32),
    state: u16,
    cols: &OverlayColumns,
    others_aura: bool,
    stats: Option<&[d2_gs::unit_states::StateStat]>,
) -> Vec<StateOverlay> {
    on_set_for_rules(unit, state, cols, others_aura, stats, crate::ruleset::d2r())
}

fn on_set_for_rules(
    unit: (u8, u32),
    state: u16,
    cols: &OverlayColumns,
    others_aura: bool,
    stats: Option<&[d2_gs::unit_states::StateStat]>,
    native: bool,
) -> Vec<StateOverlay> {
    if cols.repurposed {
        return on_set(unit, state, cols, others_aura).into_iter().collect();
    }
    if let Some((stat_id, tiers)) = progressive_state_spec(state) {
        let mut counts = stats.unwrap_or_default().iter().filter(|s| s.stat == stat_id);
        let first = counts.next();
        let charges = if native {
            // A release can keep the entire stack. Only the matching state stat tells us
            // the remaining tier. Retire a stale tier without playing a removal effect.
            let valid = first.filter(|s| s.param == 0 && (1..=3).contains(&s.value));
            let (Some(count), None) = (valid, counts.next()) else {
                return vec![StateOverlay::Off {
                    unit, state, removal: None, ends: tiers.into_iter().map(str::to_owned).collect(),
                }];
            };
            count.value as usize
        } else {
            first.map_or(1, |s| s.value.clamp(1, 3)) as usize
        };
        let active = tiers[charges - 1];
        let ends: Vec<String> = tiers.iter().filter(|&&name| name != active).map(|&name| name.to_owned()).collect();
        return vec![
            StateOverlay::Off { unit, state, removal: None, ends },
            StateOverlay::Set { unit, state, cast: None, holds: vec![active.to_owned()], linked: cols.aura },
        ];
    }
    if matches!(state, 117 | 120) {
        let tiers = if state == 117 { &MAUL_TIERS } else { &FERAL_RAGE_TIERS };
        let tier = druid_charge_tier(state, stats);
        let active = tiers[tier - 1];
        let ends: Vec<String> = tiers.iter().filter(|&&name| name != active).map(|&name| name.to_owned()).collect();
        return vec![
            StateOverlay::Off { unit, state, removal: None, ends },
            StateOverlay::Set { unit, state, cast: None, holds: vec![active.to_owned()], linked: cols.aura },
        ];
    }
    // Werewolf (223) and Werebear (228) states 139 and 140 play `wolf_into` and `bear_into`
    // (`overlay.txt` *ID 198/200 -> `vfx_druidmorph.particles`). Local hero dedupes against `Morph` in `unit_overlay_visual`.
    if state == 139 {
        return vec![StateOverlay::Set { unit, state, cast: Some("wolf_into".to_owned()), holds: Vec::new(), linked: false }];
    }
    if state == 140 {
        return vec![StateOverlay::Set { unit, state, cast: Some("bear_into".to_owned()), holds: Vec::new(), linked: false }];
    }
    if state == 31 {
        return vec![StateOverlay::Set { unit, state, cast: Some("venomclaws".to_owned()), holds: Vec::new(), linked: false }];
    }
    // States 99 (`redeemed`, Paladin Redemption 124) and 172 (`restinpeace`, Nature's Peace /
    // Tyrael's Might / Lawbringer) trigger the authentic `redemption` corpse soul-rise missile
    // (`data/hd/missiles/redemption_ghost.json` -> `T_FX_RedemptionGhost_Missile.particles`).
    if matches!(state, 99 | 172) {
        return vec![StateOverlay::Set { unit, state, cast: Some("redemption".to_owned()), holds: Vec::new(), linked: false }];
    }
    on_set(unit, state, cols, others_aura).into_iter().collect()
}

/// The cue of a removed state.
pub fn on_off(unit: (u8, u32), state: u16, cols: &OverlayColumns) -> Option<StateOverlay> {
    let own = |cols: &OverlayColumns| {
        (cols.removal.is_some() || !cols.holds.is_empty()).then(|| StateOverlay::Off { unit, state, removal: cols.removal.clone(), ends: cols.holds.clone() })
    };
    if cols.repurposed {
        return own(cols);
    }
    if let Some((_, tiers)) = progressive_state_spec(state) {
        return Some(StateOverlay::Off {
            unit,
            state,
            removal: cols.removal.clone(),
            ends: tiers.iter().map(|s| (*s).to_owned()).collect(),
        });
    }
    if let Some(custom) = custom_state_holds(state) {
        return Some(StateOverlay::Off {
            unit,
            state,
            removal: cols.removal.clone(),
            ends: custom.iter().map(|s| (*s).to_owned()).collect(),
        });
    }
    // Removing states 139 and 140 plays `wolf_undo` and `bear_undo` respectively.
    if state == 139 {
        return Some(StateOverlay::Off { unit, state, removal: Some("wolf_undo".to_owned()), ends: Vec::new() });
    }
    if state == 140 {
        return Some(StateOverlay::Off { unit, state, removal: Some("bear_undo".to_owned()), ends: Vec::new() });
    }
    own(cols)
}

/// One overlay.txt row as the world host draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayRef {
    /// Declared overlay.txt `*ID` for named cues (row position on legacy tables without one), or the incoming ID for a direct cue.
    pub id: u16,
    pub name: String,
    /// `data/hd/overlays/<Character>/<overlay>.json` (module notes, HYPOTHESIS).
    pub path: String,
}

/// A cue resolved through overlay.txt (`Wire::take_state_overlays`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateOverlayCue {
    /// Play `cast` once on the unit, then hold `holds` (at once without a cast). Linked: the holds run only while the
    /// unit has `state`, and a hold already running stays; unlinked: a hold that runs restarts, and it loops until an
    /// `Off` / `Clear` ends it.
    Set { unit: (u8, u32), state: u16, cast: Option<OverlayRef>, holds: Vec<OverlayRef>, linked: bool },
    /// Play `removal` once; end every overlay in `ends` (each `1ofN` row listed).
    Off { unit: (u8, u32), state: u16, removal: Option<OverlayRef>, ends: Vec<OverlayRef> },
    Clear { unit: (u8, u32) },
    ClearAll,
}

#[derive(Clone, Debug)]
struct OverlayRow {
    declared_id: Option<u16>,
    name: String,
    character: String,
    one_of_n: u16,
}

impl OverlayRow {
    fn reference(&self, id: u16) -> OverlayRef {
        OverlayRef { id, name: self.name.clone(), path: format!("data/hd/overlays/{}/{}.json", self.character, self.name) }
    }
}

/// overlay.txt by row and by name.
#[derive(Clone, Debug, Default)]
pub struct OverlayRows {
    rows: Vec<OverlayRow>,
    by_name: BTreeMap<String, u16>,
}

impl OverlayRows {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let t = d2r_audio::tables::Tsv::parse(bytes);
        for col in ["overlay", "Character", "1ofN"] {
            if !t.has(col) {
                return Err(format!("{OVERLAY_TXT}: no {col} column"));
            }
        }
        let rows: Vec<OverlayRow> = t
            .rows
            .iter()
            .map(|r| OverlayRow {
                declared_id: t.get(r, "*ID").trim().parse().ok(),
                name: t.get(r, "overlay").trim().to_owned(),
                character: t.get(r, "Character").trim().to_owned(),
                one_of_n: t.get(r, "1ofN").trim().parse().unwrap_or(1).max(1),
            })
            .collect();
        let mut by_name = BTreeMap::new();
        for (i, r) in rows.iter().enumerate() {
            if !r.name.is_empty() {
                by_name.entry(r.name.to_ascii_lowercase()).or_insert(i as u16);
            }
        }
        Ok(Self { rows, by_name })
    }

    pub fn installed() -> Option<&'static OverlayRows> {
        static ROWS: OnceLock<Option<OverlayRows>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        ROWS.get_or_init(|| match files.read(OVERLAY_TXT).map_err(|e| format!("{OVERLAY_TXT}: {e}")).and_then(|b| Self::parse(&b)) {
            Ok(rows) => Some(rows),
            Err(e) => {
                eprintln!("clientwire: state overlays off: {e}");
                None
            }
        })
        .as_ref()
    }

    fn named_at(&self, index: u16) -> Option<OverlayRef> {
        let row = self.rows.get(usize::from(index))?;
        Some(row.reference(row.declared_id.unwrap_or(index)))
    }

    /// Direct numeric cues retain the receiver's existing row-position convention.
    pub fn by_id(&self, id: u16) -> Option<OverlayRef> {
        self.rows.get(usize::from(id)).map(|row| row.reference(id))
    }

    /// Compiled `overlay.bin` wire ID used by S2C 0x11 (matches declared `*ID`, skipping `Expansion` divider rows).
    pub fn by_wire_id(&self, id: u16) -> Option<OverlayRef> {
        if let Some(row) = self.rows.iter().find(|r| r.declared_id == Some(id)) {
            return Some(row.reference(id));
        }
        if self.rows.iter().any(|r| r.declared_id.is_some()) {
            return None;
        }
        self.rows
            .iter()
            .filter(|r| !r.name.eq_ignore_ascii_case("Expansion"))
            .nth(usize::from(id))
            .map(|row| row.reference(id))
    }

    /// The overlay.txt row count (the 0x11 receiver's id check).
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The physical base row of a states.txt overlay name, used to select its contiguous variants.
    pub fn id_of(&self, name: &str) -> Option<u16> {
        self.by_name.get(&name.to_ascii_lowercase()).copied()
    }

    /// The `1ofN` row the unit draws (HOST POLICY `unit id % 1ofN`).
    pub fn pick(&self, name: &str, unit_id: u32) -> Option<OverlayRef> {
        let base = self.id_of(name)?;
        let n = self.rows[usize::from(base)].one_of_n;
        self.named_at(base + (unit_id % u32::from(n)) as u16)
    }

    /// Base row and all its `1ofN` variants.
    pub fn all_of(&self, name: &str) -> Vec<OverlayRef> {
        let Some(base) = self.id_of(name) else { return Vec::new() };
        (0..self.rows[usize::from(base)].one_of_n).filter_map(|k| self.named_at(base + k)).collect()
    }

    /// Resolves one cue; names absent from overlay.txt are dropped and returned.
    pub fn resolve(&self, cue: &StateOverlay, unresolved: &mut BTreeSet<String>) -> StateOverlayCue {
        let mut pick = |name: &String, id: u32| {
            if name.eq_ignore_ascii_case("redemption") {
                return Some(OverlayRef {
                    id: 0xFE01,
                    name: "redemption".to_owned(),
                    path: "data/hd/missiles/redemption_ghost.json".to_owned(),
                });
            }
            if name.eq_ignore_ascii_case("blood1") {
                return Some(OverlayRef {
                    id: 0xFE02,
                    name: "blood1".to_owned(),
                    path: "data/hd/missiles/blood_small_01.json".to_owned(),
                });
            }
            let r = self.pick(name, id);
            if r.is_none() {
                unresolved.insert(name.clone());
            }
            r
        };
        match cue {
            StateOverlay::Set { unit, state, cast, holds, linked } => StateOverlayCue::Set {
                unit: *unit,
                state: *state,
                cast: cast.as_ref().and_then(|n| pick(n, unit.1)),
                holds: holds.iter().filter_map(|n| pick(n, unit.1)).collect(),
                linked: *linked,
            },
            StateOverlay::Off { unit, state, removal, ends } => StateOverlayCue::Off {
                unit: *unit,
                state: *state,
                removal: removal.as_ref().and_then(|n| pick(n, unit.1)),
                ends: ends
                    .iter()
                    .flat_map(|n| {
                        if n.eq_ignore_ascii_case("blood1") {
                            vec![OverlayRef {
                                id: 0xFE02,
                                name: "blood1".to_owned(),
                                path: "data/hd/missiles/blood_small_01.json".to_owned(),
                            }]
                        } else {
                            self.all_of(n)
                        }
                    })
                    .collect(),
            },
            StateOverlay::Clear { unit } => StateOverlayCue::Clear { unit: *unit },
            StateOverlay::ClearAll => StateOverlayCue::ClearAll,
        }
    }
}

/// Monster ids whose monstats2 row (`MonStatsEx`) disables overlays with `noOvly`.
#[derive(Clone, Debug, Default)]
pub struct NoOverlayMonsters(pub BTreeSet<String>);

impl NoOverlayMonsters {
    pub fn parse(monstats: &[u8], monstats2: &[u8]) -> Result<Self, String> {
        let m2 = d2r_audio::tables::Tsv::parse(monstats2);
        if !m2.has("Id") || !m2.has("noOvly") {
            return Err(format!("{MONSTATS2_TXT}: no Id / noOvly column"));
        }
        let no: BTreeSet<String> = m2.rows.iter().filter(|r| m2.get(r, "noOvly").trim() == "1").map(|r| m2.get(r, "Id").trim().to_ascii_lowercase()).collect();
        let m = d2r_audio::tables::Tsv::parse(monstats);
        if !m.has("Id") || !m.has("MonStatsEx") {
            return Err(format!("{MONSTATS_TXT}: no Id / MonStatsEx column"));
        }
        Ok(Self(
            m.rows
                .iter()
                .filter(|r| no.contains(&m.get(r, "MonStatsEx").trim().to_ascii_lowercase()))
                .map(|r| m.get(r, "Id").trim().to_ascii_lowercase())
                .collect(),
        ))
    }

    pub fn installed() -> Option<&'static NoOverlayMonsters> {
        static ROWS: OnceLock<Option<NoOverlayMonsters>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        ROWS.get_or_init(|| {
            let read = |p: &str| files.read(p).map_err(|e| format!("{p}: {e}"));
            match read(MONSTATS_TXT).and_then(|a| read(MONSTATS2_TXT).and_then(|b| Self::parse(&a, &b))) {
                Ok(rows) => Some(rows),
                Err(e) => {
                    eprintln!("clientwire: monster noOvly unknown: {e}");
                    None
                }
            }
        })
        .as_ref()
    }

    pub fn has(&self, monstats_id: &str) -> bool {
        self.0.contains(&monstats_id.to_ascii_lowercase())
    }
}

#[cfg(test)]
#[path = "state_overlays/tests.rs"]
mod tests;

#[cfg(test)]
mod overlay_columns_tests {
    use super::*;

    #[test]
    fn overlay_columns_reads_overlay1_through_overlay4() {
        let tsv = concat!(
            "state\taura\tnooverlays\tcastoverlay\toverlay1\toverlay2\toverlay3\toverlay4\tremoverlay\n",
            "quad_state\t0\t0\tov_cast\tov_one\tov_two\tov_three\tov_four\tov_end\n",
            "tail_only\t1\t0\t\t\t\tov_three\tov_four\t\n",
        );
        let table = d2r_audio::tables::Tsv::parse(tsv.as_bytes());
        let quad = OverlayColumns::read(&table, 10, &table.rows[0]);
        assert_eq!(quad.cast.as_deref(), Some("ov_cast"));
        assert_eq!(quad.holds, ["ov_one", "ov_two", "ov_three", "ov_four"]);
        assert_eq!(quad.removal.as_deref(), Some("ov_end"));

        let tail = OverlayColumns::read(&table, 11, &table.rows[1]);
        assert!(tail.aura);
        assert_eq!(tail.holds, ["ov_three", "ov_four"]);

        let unit = (0u8, 42u32);
        let set_cue = on_set(unit, 10, &quad, false).expect("set cue");
        let off_cue = on_off(unit, 10, &quad).expect("off cue");
        assert_eq!(
            set_cue,
            StateOverlay::Set {
                unit,
                state: 10,
                cast: Some("ov_cast".into()),
                holds: vec!["ov_one".into(), "ov_two".into(), "ov_three".into(), "ov_four".into()],
                linked: false,
            }
        );
        assert_eq!(
            off_cue,
            StateOverlay::Off {
                unit,
                state: 10,
                removal: Some("ov_end".into()),
                ends: vec!["ov_one".into(), "ov_two".into(), "ov_three".into(), "ov_four".into()],
            }
        );

        let ov_txt = concat!(
            "overlay\t*ID\tCharacter\t1ofN\n",
            "ov_cast\t1\tcommon\t1\n",
            "ov_one\t2\tcommon\t1\n",
            "ov_two\t3\tcommon\t1\n",
            "ov_three\t4\tcommon\t1\n",
            "ov_four\t5\tcommon\t1\n",
            "ov_end\t6\tcommon\t1\n",
        );
        let rows = OverlayRows::parse(ov_txt.as_bytes()).unwrap();
        let mut missing = BTreeSet::new();
        let resolved_set = rows.resolve(&set_cue, &mut missing);
        let resolved_off = rows.resolve(&off_cue, &mut missing);
        assert!(missing.is_empty());
        let StateOverlayCue::Set { holds, .. } = resolved_set else { panic!("expected Set") };
        assert_eq!(holds.iter().map(|h| h.id).collect::<Vec<_>>(), [2, 3, 4, 5]);
        let StateOverlayCue::Off { ends, .. } = resolved_off else { panic!("expected Off") };
        assert_eq!(ends.iter().map(|e| e.id).collect::<Vec<_>>(), [2, 3, 4, 5]);
    }
}
