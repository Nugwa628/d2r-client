//! Track unit states in [`super::WireView::unit_states`] and queue sounds from states.txt.
//! Resolve each unit by type and GUID first. Ignore unknown units and invalid row indices.
//!
//! - 0xA7 and 0xA8 set a state. 0xAA sets every listed state without clearing others.
//! - Play `onsound` only when a state first becomes active. Refreshes are silent. On dead units,
//!   `notondead` (flag bit 39) records the state without playing its sound.
//! - 0xA9 removes a state and plays `offsound` only if it was active. Re-enabling can play the cue again.
//!
//! Track the local player, monsters in the registry and other players with 0x20 stats
//! (`unit_facts::RemoteStats`), assumed to be in view. Count and drop messages for other unit
//! types until their handling is known.
//!
//! Dead units:
//! - A monster is dead when its registry mode is DD (12).
//! - A player's mode is not tracked here. UNRESOLVED: players count as alive.
//!
//! Removal and act load:
//! - A 0x0A drops the unit's state set without sounds. The classic unit free does not remove states one by one.
//! - An act load (0x03) drops every set.
//!
//! KNOWN DIFFERENCE: the cues play centred (2D) through the client's sound host (`ItemSounds::play_resolved`). The
//! classic plays them at the unit, but this host has no listener model yet; the item cues have the same limit.
//! `D2R_CLIENT_STATE_SOUNDS=0` turns the cues off. The facts are still kept.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use d2_gs::monsters::ServerUnitId;
use crate::native_profile::decode_state_message;
use d2_gs::unit_states::StateMessage;

use super::{Effect, Facts};

mod confirmed_meditation;
pub(crate) mod confirmed_auras;

pub const STATES_TXT: &str = d2r_audio::tables::STATES_TXT;
const UNIT_PLAYER: u8 = 0;
const UNIT_MONSTER: u8 = 1;

/// One states.txt row as the cues read it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateRow {
    pub name: String,
    pub on: Option<String>,
    pub off: Option<String>,
    pub not_on_dead: bool,
    /// states.txt colour priority (higher wins), shift (including custom values above 128) and death persistence.
    pub colorpri: i32,
    pub colorshift: Option<u32>,
    pub mon_stay_death: bool,
    /// clientwire round 25: the overlay columns (`super::state_overlays`).
    pub overlay: super::state_overlays::OverlayColumns,
}

/// states.txt by state id (row index).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateRows(pub Vec<StateRow>);

impl StateRows {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let t = d2r_audio::tables::Tsv::parse(bytes);
        for col in ["state", "onsound", "offsound", "notondead"] {
            if !t.has(col) {
                return Err(format!("{STATES_TXT}: no {col} column"));
            }
        }
        let cell = |r: &[String], c: &str| Some(t.get(r, c).trim().to_owned()).filter(|s| !s.is_empty());
        let has_colorpri = t.has("colorpri");
        let has_colorshift = t.has("colorshift");
        let has_monstaydeath = t.has("monstaydeath");
        Ok(Self(
            t.rows
                .iter()
                .enumerate()
                .map(|(state, r)| StateRow {
                    name: t.get(r, "state").trim().to_owned(),
                    on: cell(r, "onsound"),
                    off: cell(r, "offsound"),
                    not_on_dead: t.get(r, "notondead").trim() == "1",
                    colorpri: if has_colorpri { t.get(r, "colorpri").trim().parse::<i32>().unwrap_or(0) } else { 0 },
                    colorshift: if has_colorshift {
                        // Custom shifts above 128 participate in priority selection, including `bind_demon` (130).
                        // `D2R_COLOR_SHIFT_CUSTOM=0` restricts the range to 1..=128.
                        t.get(r, "colorshift").trim().parse::<u32>().ok().filter(|&s| s >= 1 && (s <= 128 || d2r_render::map_cold::custom_shift_on()))
                    } else {
                        None
                    },
                    mon_stay_death: if has_monstaydeath { t.get(r, "monstaydeath").trim() == "1" } else { false },
                    overlay: super::state_overlays::OverlayColumns::read(&t, state, r),
                })
                .collect(),
        ))
    }

    /// The installed states.txt (read once through the active game files).
    pub fn installed() -> Option<&'static StateRows> {
        static ROWS: OnceLock<Option<StateRows>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        ROWS.get_or_init(|| {
            match files.read(STATES_TXT).map_err(|e| format!("{STATES_TXT}: {e}")).and_then(|b| Self::parse(&b)) {
                Ok(rows) => Some(rows),
                Err(e) => {
                    eprintln!("clientwire: state sounds silent: {e}");
                    None
                }
            }
        })
        .as_ref()
    }

    pub fn row(&self, state: u16) -> Option<&StateRow> {
        self.0.get(usize::from(state))
    }
}

/// What the client knows of a unit when a state message arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    /// No client-side unit: the classic receiver returns.
    No,
    Alive,
    Dead,
}

/// The state sets and the queued cues.
#[derive(Debug, Default)]
pub struct StateCues {
    pub units: BTreeMap<(u8, u32), BTreeSet<u16>>,
    /// sounds.txt rows to start, oldest first (`Wire::take_sounds`).
    pub sounds: Vec<String>,
    /// Messages for units the client does not know, and messages that could not be read.
    pub dropped: u32,
    pub unreadable: u32,
    /// Overlay cues by the classic rule (`super::state_overlays`), oldest first (`Wire::take_state_overlays`).
    pub overlays: Vec<super::state_overlays::StateOverlay>,
    /// Units that got an overlay cue (a removal or an act load ends theirs).
    overlaid: BTreeSet<(u8, u32)>,
    /// `D2R_CLIENT_STATE_OVERLAYS=0` sets this (no cues).
    pub overlays_off: bool,
    meditation: confirmed_meditation::ConfirmedMeditation,
    /// The other Paladin aura states, one projection per state (`confirmed_auras`).
    auras: BTreeMap<u16, confirmed_meditation::ConfirmedMeditation>,
    /// `confirmed_auras::own_cue` supplies the local player and the aura states of the left and right skills
    /// selected this frame. With `None`, every aura state cue plays (the classic rule).
    pub(crate) own_auras: Option<confirmed_auras::OwnCue>,
    /// Paladin aura states whose activation cue has already played for the local player's current unbroken
    /// hand selection. Switching away clears the left state so re-enabling replays cleanly even before the server's
    /// 2-second aura linger sends 0xA9, and receiving 0x23 after 0xA8 triggers the cue once without dropping it.
    own_aura_played: BTreeSet<u16>,
}

impl StateCues {
    /// One state frame (0xA7..=0xAA). `true` when a state set changed.
    /// `remote`: whether a player id is another player in view ([`Known`]).
    #[cfg(test)]
    pub fn on_frame(&mut self, frame: &[u8], facts: &Facts<'_>, remote: impl Fn(u32) -> bool, rows: Option<&StateRows>, sounds_on: bool) -> bool {
        self.on_frame_with_corpse(frame, facts, remote, rows, sounds_on).0
    }

    pub(super) fn on_frame_with_corpse(
        &mut self,
        frame: &[u8],
        facts: &Facts<'_>,
        remote: impl Fn(u32) -> bool,
        rows: Option<&StateRows>,
        sounds_on: bool,
    ) -> (bool, Option<Effect>, Option<Effect>, Option<StateMessage>) {
        let resistance = &facts.world.resistance;
        // The world framer already delimits the packet. Admit only a decoded state, never an id from a failed payload.
        let (message, length) = match decode_state_message(frame, |s| resistance.send_width(s)) {
            Ok((message, length)) if frame[0] != 0xA8 || length == frame.len() => (message, length),
            Ok((_, length)) => {
                self.unreadable += 1;
                eprintln!("clientwire: 0xA8 state frame has {} bytes, expected {length}; ignored", frame.len());
                return (false, None, None, None);
            }
            Err(e) => {
                self.unreadable += 1;
                eprintln!("clientwire: state message 0x{:02X} unreadable ({e:?}); its states are lost", frame.first().copied().unwrap_or(0));
                return (false, None, None, None);
            }
        };
        let (unit_type, unit_id) = message.unit();
        let known = known(facts, unit_type, unit_id, remote(unit_id));
        // monstats2 `noOvly` (state_overlays notes).
        let no_overlays = unit_type == UNIT_MONSTER
            && facts.world.monsters.get(d2_gs::monsters::ServerUnitId(unit_id)).and_then(|m| m.class.id.clone()).is_some_and(|id| {
                super::state_overlays::NoOverlayMonsters::installed().is_some_and(|t| t.has(&id))
            });
        self.own_auras = confirmed_auras::own_cue(facts.world);
        let changed = self.apply_with(&message, known, no_overlays, rows, sounds_on);
        let visual_changed = !no_overlays && super::state_overlays::enabled()
            && rows.and_then(|rows| rows.row(confirmed_meditation::STATE)).is_some_and(|row| {
                row.name.eq_ignore_ascii_case("meditation") && row.overlay.aura && !row.overlay.no_overlays
                    && !(known == Known::Dead && row.not_on_dead)
            })
            && self.observe_meditation(&message, facts.world);
        let aura_changed = !no_overlays && super::state_overlays::enabled() && confirmed_auras::on()
            && self.observe_auras(&message, facts.world, rows, known == Known::Dead);
        let visual_changed = visual_changed || aura_changed;
        let corpse = if length == frame.len() { Self::confirmed_corpse(&message, facts, rows) } else { None };
        let color = if length == frame.len() && unit_type == UNIT_MONSTER {
            self.confirmed_monster_color(unit_id, facts, rows)
        } else {
            None
        };
        (changed || visual_changed, corpse, color, (length == frame.len()).then_some(message))
    }

    /// Highest-priority `states.txt` `colorpri`/`colorshift` body colour shift, freeze-pause
    /// (`freeze` 1), shatter (`shatter` 107), and translucent `Fade` (`fade` 159) flags for a monster or hireling
    /// from its confirmed state set, respecting `monstaydeath` on dead units.
    pub(crate) fn confirmed_monster_color(&self, id: u32, facts: &Facts<'_>, rows: Option<&StateRows>) -> Option<Effect> {
        let unit = facts.world.monsters.get(ServerUnitId(id))?;
        let active = self.units.get(&(UNIT_MONSTER, id));
        let has = |s: u16| active.is_some_and(|set| set.contains(&s));
        let alive = unit.alive();
        let frozen = has(1);
        let shattered = has(107);
        let faded = alive && (has(159) || has(119));
        let table_has_colors = rows.is_some_and(|r| r.0.iter().any(|row| row.colorshift.is_some()));
        let shift = if let (Some(set), Some(rows)) = (active, rows.filter(|_| table_has_colors)) {
            let mut best: Option<(i32, u16, u32)> = None;
            for &s in set {
                let Some(r) = rows.row(s) else { continue };
                let Some(sh) = r.colorshift else { continue };
                if !alive && !r.mon_stay_death {
                    continue;
                }
                if best.is_none_or(|(pri, prev_s, _)| r.colorpri > pri || (r.colorpri == pri && s < prev_s)) {
                    best = Some((r.colorpri, s, sh));
                }
            }
            best.map(|(_, _, sh)| sh)
        } else if frozen || (alive && (has(11) || has(44) || has(90))) {
            Some(108)
        } else if alive && has(2) {
            Some(104)
        } else if alive && has(192) {
            Some(103)
        } else if alive && has(193) {
            Some(106)
        } else if alive && has(194) {
            Some(107)
        } else if has(96) {
            Some(73)
        } else if alive && has(91) {
            Some(100)
        } else {
            None
        };
        ((shift, frozen, shattered, faded) != (unit.color_shift, unit.frozen, unit.shattered, unit.faded))
            .then_some(Effect::MonsterColor { id: ServerUnitId(id), spawn: unit.spawn, shift, frozen, shattered, faded })
    }

    /// When a monster or hireling enters `DEATH` (0) or `DEAD` (12), retire all non-`monstaydeath` states,
    /// emit silent overlay removals (`removal: None`) so curses/auras/buffs never stick on corpses, retire confirmed
    /// aura projections for that unit, and re-evaluate its colour shift & `Fade` translucency.
    pub fn on_monster_death(
        &mut self,
        unit_id: u32,
        facts: &Facts<'_>,
        rows: Option<&StateRows>,
    ) -> (bool, Option<Effect>) {
        let key = (UNIT_MONSTER, unit_id);
        let table_has_stay = rows.is_some_and(|r| r.0.iter().any(|row| row.mon_stay_death));
        let stay_on_death = |state: u16| -> bool {
            if let Some(r) = rows.filter(|_| table_has_stay).and_then(|rs| rs.row(state)) {
                r.mon_stay_death
            } else {
                matches!(state, 1 | 96 | 99 | 104 | 107 | 118 | 172 | 173)
            }
        };
        let mut removed = Vec::new();
        if let Some(set) = self.units.get_mut(&key) {
            let to_drop: Vec<u16> = set.iter().copied().filter(|&s| !stay_on_death(s)).collect();
            for s in to_drop {
                set.remove(&s);
                removed.push(s);
            }
            if set.is_empty() {
                self.units.remove(&key);
            }
        }
        if !removed.is_empty() && !self.overlays_off {
            for &state in &removed {
                if let Some(r) = rows.and_then(|rs| rs.row(state))
                    && let Some(mut cue) = super::state_overlays::on_off(key, state, &r.overlay)
                {
                    if let super::state_overlays::StateOverlay::Off { removal, ends, .. } = &mut cue {
                        *removal = None;
                        if !ends.is_empty() {
                            self.overlays.push(cue);
                        }
                    }
                }
            }
        }
        let auras = self.auras.values_mut().fold(false, |any, p| p.remove(key) || any);
        let retired = self.meditation.remove(key) || auras;
        let color = self.confirmed_monster_color(unit_id, facts, rows);
        (!removed.is_empty() || retired, color)
    }

    fn confirmed_corpse(message: &StateMessage, facts: &Facts<'_>, rows: Option<&StateRows>) -> Option<Effect> {
        let (kind, id) = message.unit();
        if kind != UNIT_MONSTER {
            return None;
        }
        let id = ServerUnitId(id);
        let unit = facts.world.monsters.get(id).filter(|unit| !unit.alive())?;
        let mut presentation = unit.corpse_presentation;
        let mut set = |state, active| {
            if rows.is_none_or(|rows| rows.row(state).is_some()) {
                presentation.set(state, active);
            }
        };
        match message {
            StateMessage::On { state, .. } | StateMessage::Set { state, .. } => set(*state, true),
            StateMessage::Off { state, .. } => set(*state, false),
            // Like the original client, 0xAA sets the listed bits.
            StateMessage::All { states, .. } => {
                for (state, _) in states {
                    set(*state, true);
                }
            }
        }
        (presentation != unit.corpse_presentation)
            .then_some(Effect::MonsterCorpse { id, spawn: unit.spawn, presentation })
    }

    /// Reconcile the local player's selected Paladin aura hands (`0x23 SkillSelected`) against confirmed
    /// active states (`units`). Leaving an aura re-arms its activation cue even before the server's 2 s linger sends
    /// `0xA9`; selecting an aura whose `0xA8` arrived first fires its `states.txt` `onsound` once immediately.
    pub fn sync_selected_aura(
        &mut self,
        own: Option<confirmed_auras::OwnCue>,
        rows: Option<&StateRows>,
        sounds_on: bool,
    ) {
        self.own_auras = own;
        let Some(own) = self.own_auras.as_ref() else {
            return;
        };
        self.own_aura_played.retain(|s| own.selected.contains(&Some(*s)));
        for state in own.selected.into_iter().flatten() {
            if !own.auras.contains(&state) {
                continue;
            }
            if self.units.get(&own.own).is_some_and(|set| set.contains(&state))
                && self.own_aura_played.insert(state)
                && sounds_on
            {
                self.sounds.extend(rows.and_then(|r| r.row(state)).and_then(|r| r.on.clone()));
            }
        }
    }

    /// The classic receivers on a decoded message (module notes).
    pub fn apply(&mut self, message: &StateMessage, known: Known, rows: Option<&StateRows>, sounds_on: bool) -> bool {
        self.apply_with(message, known, false, rows, sounds_on)
    }

    /// [`Self::apply`] with the unit's monstats2 `noOvly` (no overlay cues for it).
    pub fn apply_with(&mut self, message: &StateMessage, known: Known, no_overlays: bool, rows: Option<&StateRows>, sounds_on: bool) -> bool {
        if known == Known::No {
            self.dropped += 1;
            return false;
        }
        if let Some(own) = self.own_auras.as_ref() {
            self.own_aura_played.retain(|s| own.selected.contains(&Some(*s)));
        }
        let row = |state: u16| rows.and_then(|r| r.row(state));
        // Without states.txt the facts are kept (no row check, no sound).
        let in_table = |state: u16| rows.is_none() || row(state).is_some();
        let key = message.unit();
        let mut changed = false;
        let mut on = |cues: &mut Self, state: u16, stats: Option<&[d2_gs::unit_states::StateStat]>| {
            if !in_table(state) {
                return;
            }
            let set = cues.units.entry(key).or_default();
            let had = !set.insert(state);
            changed |= !had;
            let dead_bit_only = known == Known::Dead && row(state).is_some_and(|r| r.not_on_dead);
            // A Paladin aura state cue plays once per unbroken selection of the local player's own
            // aura (replays cleanly after switching away and back, even before 0xA9 clears a lingering state).
            let is_own_selected_aura = cues.own_auras.as_ref().is_some_and(|own| own.is_own_selected(key, state));
            let play_cue = if is_own_selected_aura {
                !dead_bit_only && cues.own_aura_played.insert(state)
            } else {
                let received = cues.own_auras.as_ref().is_some_and(|own| own.silent(key, state));
                !(had || dead_bit_only || received)
            };
            if play_cue && sounds_on {
                cues.sounds.extend(row(state).and_then(|r| r.on.clone()));
                // `states.txt` row 107 (`shatter`) has blank `onsound`. Play `impact_shatter_1`
                // (`impact_shatter_hd_1..3`) via the `icebreaksmall`/`medium`/`large` missile `TravelSound` on shatter.
                if state == 107 {
                    cues.sounds.push("impact_shatter_1".to_owned());
                }
            }
            // Refresh overlays on every set except a bit-only update.
            if !dead_bit_only && !no_overlays && !cues.overlays_off {
                if let Some(r) = row(state) {
                    let others_aura = cues.units.get(&key).is_some_and(|set| {
                        set.iter().any(|&s| s != state && row(s).is_some_and(|o| o.overlay.aura))
                    });
                    let overlays = super::state_overlays::on_set_with_stats(key, state, &r.overlay, others_aura, stats);
                    if !overlays.is_empty() {
                        cues.overlaid.insert(key);
                        cues.overlays.extend(overlays);
                    }
                }
            }
        };
        match message {
            StateMessage::On { state, .. } => on(self, *state, None),
            StateMessage::Set { state, stats, .. } => on(self, *state, Some(stats.as_slice())),
            StateMessage::All { states, .. } => {
                for (state, stats) in states {
                    on(self, *state, stats.as_deref());
                }
            }
            StateMessage::Off { state, .. } => {
                if !in_table(*state) {
                    return false;
                }
                let had = self.units.get_mut(&key).is_some_and(|set| set.remove(state));
                let keep_own_aura_played = known != Known::Dead
                    && self.own_auras.as_ref().is_some_and(|own| own.is_own_selected(key, *state));
                if !keep_own_aura_played && self.own_auras.as_ref().is_none_or(|own| own.own == key) {
                    self.own_aura_played.remove(state);
                }
                if self.units.get(&key).is_some_and(BTreeSet::is_empty) {
                    self.units.remove(&key);
                }
                if had && sounds_on {
                    self.sounds.extend(row(*state).and_then(|r| r.off.clone()));
                }
                // Emit removal overlays and end holds even if the state was absent.
                if !no_overlays && !self.overlays_off {
                    if let Some(cue) = row(*state).and_then(|r| super::state_overlays::on_off(key, *state, &r.overlay)) {
                        self.overlaid.insert(key);
                        self.overlays.push(cue);
                    }
                }
                changed = had;
            }
        }
        changed
    }

    fn observe_meditation(&mut self, message: &StateMessage, world: &crate::world::ClientWorld) -> bool {
        let (kind, id) = message.unit();
        let generation = match kind {
            UNIT_PLAYER if world.player_id == Some(id) => Some(0),
            UNIT_MONSTER => world.monsters.get(d2_gs::monsters::ServerUnitId(id)).map(|m| m.spawn),
            _ => None,
        };
        generation.is_some_and(|generation| self.meditation.observe(message, generation))
    }

    pub(super) fn confirmed_meditation(&self, world: &crate::world::ClientWorld) -> Vec<((u8, u32, u32), u64)> {
        self.meditation.visible(world)
    }

    /// A state message for each Paladin aura state other than Meditation (the same row rules as state 48).
    fn observe_auras(&mut self, message: &StateMessage, world: &crate::world::ClientWorld, rows: Option<&StateRows>, dead: bool) -> bool {
        let Some(table) = confirmed_auras::installed() else { return false };
        let (kind, id) = message.unit();
        let generation = match kind {
            UNIT_PLAYER if world.player_id == Some(id) => Some(0),
            UNIT_MONSTER => world.monsters.get(d2_gs::monsters::ServerUnitId(id)).map(|m| m.spawn),
            _ => None,
        };
        let Some(generation) = generation else { return false };
        let mut changed = false;
        for &state in table.states() {
            let drawn = rows.and_then(|rows| rows.row(state)).is_some_and(|row| row.overlay.aura && !row.overlay.no_overlays && !(dead && row.not_on_dead));
            if drawn {
                changed |= self.auras.entry(state).or_default().observe_state(message, generation, state);
            }
        }
        changed
    }

    /// (owner, aura skill, aura state, activation) of the visible confirmed aura states.
    pub(super) fn confirmed_auras(&self, world: &crate::world::ClientWorld) -> Vec<((u8, u32, u32), u16, u16, u64)> {
        let Some(table) = confirmed_auras::installed() else { return Vec::new() };
        self.auras.iter()
            .filter_map(|(&state, projection)| table.skill(state).map(|skill| (skill, state, projection)))
            .flat_map(|(skill, state, projection)| projection.visible_all_monsters(world).into_iter().map(move |(owner, activation)| (owner, skill, state, activation)))
            .collect()
    }

    pub(super) fn retire_meditation_pet(&mut self, pet: u32) -> bool {
        let auras = self.auras.values_mut().fold(false, |any, p| p.remove((UNIT_MONSTER, pet)) || any);
        self.meditation.remove((UNIT_MONSTER, pet)) || auras
    }

    pub fn on_removed(&mut self, unit_type: u8, unit_id: u32) -> bool {
        if self.overlaid.remove(&(unit_type, unit_id)) {
            self.overlays.push(super::state_overlays::StateOverlay::Clear { unit: (unit_type, unit_id) });
        }
        let auras = self.auras.values_mut().fold(false, |any, p| p.remove((unit_type, unit_id)) || any);
        let retired = self.meditation.remove((unit_type, unit_id)) || auras;
        self.units.remove(&(unit_type, unit_id)).is_some() || retired
    }

    pub fn reset_act(&mut self) {
        if !self.overlaid.is_empty() {
            self.overlaid.clear();
            self.overlays.push(super::state_overlays::StateOverlay::ClearAll);
        }
        self.units.clear();
        self.meditation.clear();
        self.auras.clear();
        self.own_aura_played.clear();
    }
}

/// The client-side unit of a state message (module notes).
pub fn known(facts: &Facts<'_>, unit_type: u8, unit_id: u32, remote_player: bool) -> Known {
    let world = facts.world;
    match unit_type {
        UNIT_PLAYER if world.player_id == Some(unit_id) || remote_player => Known::Alive,
        UNIT_PLAYER => Known::No,
        UNIT_MONSTER => match world.monsters.get(d2_gs::monsters::ServerUnitId(unit_id)) {
            Some(m) if m.mode == d2_gs::monsters::mode::DEAD => Known::Dead,
            Some(_) => Known::Alive,
            None => Known::No,
        },
        _ => Known::No,
    }
}

/// `D2R_CLIENT_STATE_SOUNDS=0` turns the cues off (module notes).
pub fn sounds_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CLIENT_STATE_SOUNDS").map_or(true, |v| v != "0"))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod malformed_a8_tests;
