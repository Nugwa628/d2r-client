//! state-overlays 1211: the classic order of a state's overlays, between [`super::state_commands`] and the draw
//! slots. Generic per state: it reads only the resolved cue and the installed overlay.txt clock.
//!
//! A cast (type 4, or 9 for an aura) delays `overlay1` and `overlay2` until its last frame,
//! even when the host omits the cast or another renderer owns it. Without a cast the loops start
//! immediately. A refresh keeps a linked loop (type 8) running and restarts an unlinked loop
//! (type 3). Cutting the state, retiring the unit or resetting the act discards pending loops.
//!
//! Use the engine's `overlay_clock` with celheaders frame count and `AnimRate << 4` per 25 Hz
//! tick. The `Frames << 8` endpoint is tentative. State-specific effects such as Bone Armor
//! (`setfunc` 6) retain their timing because their order is unconfirmed.
//!
//! Off switch: `D2R_STATE_HOLD_ORDER=0` (loops at once and restarted at every refresh, as before).

use std::collections::BTreeMap;

use super::{OverlayAttachment, OverlayCommand, Key, OverlayRecipient, remove_owned_overlays};
use crate::wire::state_overlays::{OverlayRef, StateOverlayCue};

pub const ENV: &str = "D2R_STATE_HOLD_ORDER";

pub fn on() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

/// The loops of the state cues in classic order (module notes). One per session; the window's slots draw the output.
#[derive(Debug, Default)]
pub struct StateHolds {
    /// Loops waiting for their cast: key -> (due play ms, attachment, linked).
    waiting: BTreeMap<Key, (u64, OverlayAttachment, bool)>,
    /// Only a refresh on the same assignment keeps a linked loop running.
    linked: BTreeMap<Key, OverlayRecipient>,
}

impl StateHolds {
    /// The commands of one resolved cue. `cast_ms` is the classic length of the cue's cast overlay (`None`: no cast
    /// or no clock: the loops start at once). Returns what goes to the slots now; [`Self::due`] gives the rest.
    pub fn admit(
        &mut self, now_ms: u64, cue: &StateOverlayCue, commands: Vec<OverlayCommand>, cast_ms: Option<u64>,
    ) -> Vec<OverlayCommand> {
        // The play loop sends Retire directly to the pointer before 0x0A
        // removes the owner. Its subsequent Clear can no longer resolve a
        // recipient. Forget the wire slot here, before the next packet.
        if commands.is_empty() && let StateOverlayCue::Clear { unit } = cue {
            self.waiting.retain(|_, (_, a, _)| a.owner.wire() != *unit);
            self.linked.retain(|_, owner| owner.wire() != *unit);
        }
        let (set, linked) = match cue {
            StateOverlayCue::Set { linked, .. } => (true, *linked),
            _ => (false, false),
        };
        let delay = cast_ms.filter(|&ms| set && ms > 0);
        let mut out = Vec::with_capacity(commands.len());
        for command in commands {
            match command {
                OverlayCommand::Hold(a) => {
                    let key = a.key();
                    if linked && self.linked.get(&key) == Some(&a.owner) {
                        continue; // a type 8 overlay already on the unit stays
                    }
                    match delay {
                        Some(ms) => {
                            self.waiting.insert(key, (now_ms.saturating_add(ms), a, linked));
                        }
                        None => {
                            self.waiting.remove(&key);
                            self.started(a, linked);
                            out.push(command);
                        }
                    }
                }
                OverlayCommand::Cut(owner, id) => {
                    let (kind, unit) = owner.wire();
                    let key = (kind, unit, id);
                    remove_owned_overlays(&mut self.waiting, key, owner, |(_, a, _)| a.owner);
                    remove_owned_overlays(&mut self.linked, key, owner, |seen| *seen);
                    out.push(command);
                }
                OverlayCommand::Retire(owner) => {
                    self.waiting.retain(|_, (_, a, _)| a.owner != owner);
                    self.linked.retain(|_, seen| *seen != owner);
                    out.push(command);
                }
                OverlayCommand::Reset => {
                    self.waiting.clear();
                    self.linked.clear();
                    out.push(command);
                }
                OverlayCommand::Once(_) => out.push(command),
            }
        }
        out
    }

    /// The waiting loops whose cast has ended, oldest due first.
    pub fn due(&mut self, now_ms: u64) -> Vec<OverlayCommand> {
        let keys: Vec<Key> = self.waiting.iter().filter(|(_, (at, _, _))| *at <= now_ms).map(|(k, _)| *k).collect();
        let mut ready: Vec<(u64, OverlayAttachment, bool)> = keys.iter().filter_map(|k| self.waiting.remove(k)).collect();
        ready.sort_by_key(|(at, _, _)| *at);
        ready
            .into_iter()
            .map(|(_, a, linked)| {
                self.started(a, linked);
                OverlayCommand::Hold(a)
            })
            .collect()
    }

    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    fn started(&mut self, a: OverlayAttachment, linked: bool) {
        if linked {
            self.linked.insert(a.key(), a.owner);
        } else {
            self.linked.remove(&a.key());
        }
    }
}

/// The classic length (ms) of a cue's cast overlay from the installed overlay.txt and celheaders (engine
/// `overlay_clock`), cached per row name. `None` without installed files or a clock.
pub fn cast_duration_ms(cast: &OverlayRef) -> Option<u64> {
    use std::sync::Mutex;
    static CACHE: Mutex<BTreeMap<String, Option<u64>>> = Mutex::new(BTreeMap::new());
    let name = cast.name.to_ascii_lowercase();
    if let Some(hit) = CACHE.lock().ok().and_then(|c| c.get(&name).copied()) {
        return hit;
    }
    let files = d2r_assets::gamefiles::active()?;
    let read = |rel: &str| files.read(rel).map_err(|e| e.0);
    let ms = d2r_render::map_particles::castapi::overlay_clock::overlay_clock(&read, &cast.name)
        .ok()
        .map(|clock| (f64::from(clock.owner_seconds()) * 1000.0).round() as u64);
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(name, ms);
    }
    ms
}

fn installed_columns(state: u16) -> Option<&'static crate::wire::state_overlays::OverlayColumns> {
    Some(&crate::wire::state_cues::StateRows::installed()?.row(state)?.overlay)
}

/// The cast length of a `Set` cue under [`on`] (`None` for every other cue).
pub fn cue_cast_ms(cue: &StateOverlayCue) -> Option<u64> {
    match cue {
        StateOverlayCue::Set { cast: Some(cast), state, .. }
            if on() && !crate::wire::state_overlays::own_state_function(*state, installed_columns(*state)) =>
        {
            cast_duration_ms(cast)
        }
        _ => None,
    }
}
