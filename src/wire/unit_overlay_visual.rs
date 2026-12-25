//! Evidence-bounded visual consumer for the resolved 0x11 queue.

use std::collections::BTreeMap;

use d2_gs::monsters::ServerUnitId;

use crate::world::{ClientWorld, SkillOwner};

use super::state_overlays::NoOverlayMonsters;
use super::unit_overlays::UnitOverlayCue;

/// A recipient's identity at packet application time. A host must look up this exact identity again before drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayRecipient {
    Local { id: u32, assignment: SkillOwner },
    OtherPlayer { id: u32, generation: u32 },
    Monster { id: u32, spawn: u32 },
    /// A server object (unit type 2). Only overhead text uses it ([`overhead_recipient`]);
    /// no overlay attaches to an object, so [`overlay_recipient`] never returns it.
    Object { id: u32 },
}

impl OverlayRecipient {
    fn wire(self) -> (u8, u32) {
        match self {
            Self::Local { id, .. } | Self::OtherPlayer { id, .. } => (0, id),
            Self::Monster { id, .. } => (1, id),
            Self::Object { id } => (2, id),
        }
    }
}

/// Use after packet application for a cue, or immediately before application to capture a removal's old identity.
pub fn overlay_recipient(
    unit: (u8, u32), world: &ClientWorld, other_generation: impl FnOnce(u32) -> Option<u32>,
) -> Option<OverlayRecipient> {
    let (kind, id) = unit;
    match kind {
        0 if world.player_id == Some(id) => Some(OverlayRecipient::Local { id, assignment: world.hud.skill_owner? }),
        0 => Some(OverlayRecipient::OtherPlayer { id, generation: other_generation(id).filter(|&value| value != 0)? }),
        1 => Some(OverlayRecipient::Monster { id, spawn: world.monsters.get(ServerUnitId(id))?.spawn }),
        _ => None,
    }
}

/// Show object overhead text for shrine messages (0x26 type 5).
/// `D2R_OBJECT_OVERHEAD=0` disables it.
pub fn object_overhead_on() -> bool {
    std::env::var("D2R_OBJECT_OVERHEAD").map_or(true, |v| v.trim() != "0")
}

/// The owner of an overhead text: [`overlay_recipient`], or an object (unit type 2) under [`object_overhead_on`].
pub fn overhead_recipient(
    unit: (u8, u32), world: &ClientWorld, other_generation: impl FnOnce(u32) -> Option<u32>,
) -> Option<OverlayRecipient> {
    match unit {
        (2, id) => object_overhead_on().then_some(OverlayRecipient::Object { id }),
        _ => overlay_recipient(unit, world, other_generation),
    }
}

use d2r_render::world_frame::unit_overlay::table_rows::{held_asset, once_asset};
pub use d2r_render::world_frame::unit_overlay::{OVERLAY_ASSETS, OverlayAsset, HOLDS};
mod render_overlays;
mod warlock_ground;
// state-overlays 1211: classic cast-then-loop order and linked loop keep of the state cues.
pub mod state_holds;
pub use state_holds::StateHolds;
// aura-turn 1212: the classic aura turn of the linked holds and the per-unit aura states fed to the engine.
pub mod aura_turn;
pub use aura_turn::on as aura_turn_on;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayRefusal {
    UnverifiedRow,
    RowMismatch,
    MissingRecipient,
    MissingMonsterFlags,
    SuppressedMonster,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayAttachment {
    owner: OverlayRecipient,
    asset: OverlayAsset,
    /// aura-turn 1212: the states.txt `aura` state of a linked hold (its classic type 8 overlay takes the owner's aura
    /// turn, `d2r_render::map_particles::aura_turn`); None for every other overlay.
    aura: Option<u16>,
}

type Key = (u8, u32, u16);

// Each wire slot can be reused. A queued cut belongs to the exact assignment
// that produced it, even when a replacement already occupies the same slot.
fn remove_owned_overlays<T>(
    slots: &mut BTreeMap<Key, T>, key: Key, owner: OverlayRecipient, recipient: impl FnOnce(&T) -> OverlayRecipient,
) -> Option<T> {
    let std::collections::btree_map::Entry::Occupied(slot) = slots.entry(key) else { return None };
    (recipient(slot.get()) == owner).then(|| slot.remove())
}

impl OverlayAttachment {
    fn key(self) -> Key {
        let (kind, id) = self.owner.wire();
        (kind, id, self.asset.id)
    }
}

fn overlay_asset(cue: &UnitOverlayCue) -> Result<OverlayAsset, OverlayRefusal> {
    let Some(asset) = once_asset(cue.overlay.id, &cue.overlay.name).copied() else {
        let listed = OVERLAY_ASSETS.iter().any(|row| row.id == cue.overlay.id);
        return Err(if listed { OverlayRefusal::RowMismatch } else { OverlayRefusal::UnverifiedRow });
    };
    let folder = asset.definition.rsplit_once('/').expect("verified overlay path").0;
    let legacy_path = format!("{folder}/{}.json", asset.name);
    if !cue.overlay.name.eq_ignore_ascii_case(asset.name)
        || !(cue.overlay.path.eq_ignore_ascii_case(&legacy_path) || cue.overlay.path.eq_ignore_ascii_case(asset.definition))
    {
        return Err(OverlayRefusal::RowMismatch);
    }
    Ok(asset)
}

/// The visual branch borrows the cue. The caller retains the original optional sound for its audio owner.
pub fn bind_overlay(
    cue: &UnitOverlayCue, world: &ClientWorld, other_generation: impl FnOnce(u32) -> Option<u32>,
) -> Result<OverlayAttachment, OverlayRefusal> {
    let asset = overlay_asset(cue)?;
    let owner = overlay_recipient(cue.unit, world, other_generation).ok_or(OverlayRefusal::MissingRecipient)?;
    if let OverlayRecipient::Monster { id, .. } = owner {
        let class = world.monsters.get(ServerUnitId(id)).and_then(|unit| unit.class.id.as_deref())
            .ok_or(OverlayRefusal::MissingMonsterFlags)?;
        let flags = NoOverlayMonsters::installed().ok_or(OverlayRefusal::MissingMonsterFlags)?;
        if flags.has(class) {
            return Err(OverlayRefusal::SuppressedMonster);
        }
    }
    Ok(OverlayAttachment { owner, asset, aura: None })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayCommand {
    Once(OverlayAttachment),
    /// item 8: start the overlay and keep it running (restarted at its end) until `Cut`, `Retire`
    /// or `Reset` (classic type 3, an unlinked state overlay: a repeated hold restarts it).
    Hold(OverlayAttachment),
    /// End one held or running overlay of the owner (the state's 0xA9).
    Cut(OverlayRecipient, u16),
    Retire(OverlayRecipient),
    Reset,
}

/// 2026-12-08: the NPC quest alert ("!") as a held overlay. `alerts` are the server's 0x8A alerts in force
/// (`npc_services::NpcServices::alerts`; 0x28 / unit removal / act reset end them); `held` maps each NPC whose alert
/// this function holds to its spawn. A new alert holds overlay.txt `npcalert` (*ID 72,
/// `d2r_render::world_frame::unit_overlay::NPC_ALERT`) on the NPC, an ended alert (or a respawned GUID) cuts it.
/// Monsters only (the classic receiver adds the overlay to the 0x8A unit; objects are the object host's). Off:
/// `D2R_NPC_ALERT=0` (cuts what is held, holds nothing).
pub fn npc_alert_commands(
    held: &mut BTreeMap<u32, u32>, alerts: &[super::npc_services::NpcAlert], world: &ClientWorld,
) -> Vec<OverlayCommand> {
    use d2r_render::world_frame::unit_overlay::{NPC_ALERT, npc_alert_on};
    let on = npc_alert_on();
    let want: BTreeMap<u32, u32> = alerts
        .iter()
        .filter(|a| on && a.unit_type == super::npc_services::UNIT_MONSTER)
        .filter_map(|a| Some((a.unit_id, world.monsters.get(ServerUnitId(a.unit_id))?.spawn)))
        .collect();
    let mut out = Vec::new();
    held.retain(|&id, &mut spawn| {
        let keep = want.get(&id) == Some(&spawn);
        if !keep {
            out.push(OverlayCommand::Cut(OverlayRecipient::Monster { id, spawn }, NPC_ALERT.id));
        }
        keep
    });
    for (&id, &spawn) in &want {
        if held.insert(id, spawn).is_none() {
            out.push(OverlayCommand::Hold(OverlayAttachment { owner: OverlayRecipient::Monster { id, spawn }, asset: NPC_ALERT, aura: None }));
        }
    }
    out
}

/// Resolve held state overlays, including the ground effect on a summoned demon.
/// `Set` holds the matching overlays, `Off` cuts them, `Clear` retires the unit and
/// `ClearAll` resets. Off: `D2R_SHRINE_STATE_OVERLAYS=0` (no commands).
pub fn state_commands(
    cue: &super::state_overlays::StateOverlayCue, world: &ClientWorld, other_generation: impl Fn(u32) -> Option<u32>,
) -> Vec<OverlayCommand> {
    use super::state_overlays::StateOverlayCue as Cue;
    if !d2r_render::world_frame::unit_overlay::holds_on() {
        return Vec::new();
    }
    if matches!(cue, Cue::Set { state: warlock_ground::STATE, .. } | Cue::Off { state: warlock_ground::STATE, .. }) {
        use d2r_render::map_particles::castapi::monfx::warlock_demon::confirmed_ground;
        return warlock_ground::command(cue, world, confirmed_ground).into_iter().collect();
    }
    let matches_asset = |a: &OverlayAsset, r: &super::state_overlays::OverlayRef| {
        if a.definition.eq_ignore_ascii_case(&r.path) {
            return true;
        }
        let folder = a.definition.rsplit_once('/').expect("verified overlay path").0;
        let legacy_path = format!("{folder}/{}.json", a.name);
        r.path.eq_ignore_ascii_case(&legacy_path)
    };
    let held = |r: &super::state_overlays::OverlayRef| {
        held_asset(r.id, &r.name).copied().filter(|a| matches_asset(a, r)).or_else(|| {
            let bind_ground = match cue {
                Cue::Set { unit: (1, _), state: 207, .. } => {
                    d2r_render::map_particles::castapi::monfx::warlock_demon::confirmed_bind_ground(207)
                }
                Cue::Off { unit: (1, _), state: 207, .. } => {
                    d2r_render::map_particles::castapi::monfx::warlock_demon::ground_asset().copied()
                }
                _ => None,
            };
            bind_ground.filter(|a| a.id == r.id && a.name.eq_ignore_ascii_case(&r.name) && matches_asset(a, r))
        })
    };
    let once = |r: &super::state_overlays::OverlayRef| {
        once_asset(r.id, &r.name).copied().filter(|a| matches_asset(a, r))
    };
    match cue {
        Cue::Set { unit, state, cast, holds, linked } => {
            let cast_asset = cast.as_ref().and_then(once);
            let assets: Vec<OverlayAsset> = holds.iter().filter_map(held).collect();
            if cast_asset.is_none() && assets.is_empty() {
                return Vec::new();
            }
            let Some(owner) = overlay_recipient(*unit, world, &other_generation) else { return Vec::new() };
            let is_local_hireling = |monster_id: u32| -> bool {
                let Some(player) = world.player_id else { return false };
                let Some(actor) = world.monsters.get(ServerUnitId(monster_id)) else { return false };
                let assigned_owner = actor.unique_info().and_then(|info| info.hireling_owner).map(|id| id.0);
                match world.pets.local_hireling(player) {
                    Some(owned) => {
                        owned.entry.pet == monster_id
                            && owned.entry.monster_class == actor.class.class.0
                            && assigned_owner.is_none_or(|o| o == player)
                    }
                    None => assigned_owner == Some(player) && world.pets.allows_hireling_owner_fallback(player, monster_id),
                }
            };
            let owned_elsewhere = |id: u16| -> bool {
                // Non-Meditation Paladin / Runeword / Unique auras: `confirmed_auras` already draws all 19 on
                // `Local` and every living `Monster` (hirelings, golems, summons, Aura-Enchanted bosses) with classic
                // 2-second `AuraTurns` cycling and caster-depth stencil. Only `OtherPlayer` uses `HOLDS`.
                let paladin_aura_skill = match id {
                    3 => Some(100),   // Resist Fire
                    5 => Some(105),   // Resist Cold
                    7 => Some(110),   // Resist Lightning
                    9 => Some(125),   // Salvation
                    12 => Some(98),   // Might
                    14 => Some(99),   // Prayer
                    15 => Some(102),  // Holy Fire
                    19 => Some(103),  // Thorns
                    23 => Some(104),  // Defiance
                    100 => Some(108), // Blessed Aim
                    101 => Some(115), // Vigor
                    104 => Some(113), // Concentration
                    105 => Some(114), // Holy Freeze
                    107 => Some(109), // Cleansing
                    108 => Some(118), // Holy Shock
                    112 => Some(119), // Sanctuary
                    116 => Some(122), // Fanaticism
                    119 => Some(124), // Redemption
                    120 => Some(123), // Conviction
                    _ => None,
                };
                if let Some(skill) = paladin_aura_skill {
                    // Only suppress caster states owned by `confirmed_auras`. Target debuff 29
                    // shares `convictionfront` (120) with caster state 28 and needs its own draw.
                    let owned_by_confirmed_aura = *state != 29
                        && super::state_cues::confirmed_auras::installed()
                            .map_or(true, |t| t.skill(*state).is_some());
                    if owned_by_confirmed_aura && super::state_cues::confirmed_auras::on() {
                        return matches!(owner, OverlayRecipient::Local { .. } | OverlayRecipient::Monster { .. });
                    }
                    return owned_by_confirmed_aura
                        && matches!(owner, OverlayRecipient::Local { .. })
                        && world.hud.right_skill == Some(skill);
                }
                // Meditation (state 48, `114 meditationfront`): `meditation` owns `Local` and the local
                // player's current hireling; `HOLDS` draws it on `OtherPlayer` and on non-hireling summons.
                if id == 114 {
                    return match owner {
                        OverlayRecipient::Local { .. } => true,
                        OverlayRecipient::Monster { id: monster_id, .. } => is_local_hireling(monster_id),
                        OverlayRecipient::OtherPlayer { .. } | OverlayRecipient::Object { .. } => false,
                    };
                }
                // Monster Taunt (27 -> 77), Terror/Howl/Grim Ward (56 -> 132 + cast 69), and Battle Cry (89 -> 149)
                // are already owned by `warcry_recipients` (`MONSTER_STATES`) on `Monster`; avoid double-draw!
                if matches!(owner, OverlayRecipient::Monster { .. })
                    && d2r_render::world_frame::warcry_recipients::monster_states_on()
                    && (matches!(id, 77 | 132 | 149) || (id == 69 && *state == 56))
                {
                    return true;
                }
                if !matches!(owner, OverlayRecipient::Local { .. }) {
                    return false;
                }
                // Local Sorceress already renders Frozen/Shiver/Chilling Armor (38/39/40), Energy Shield (86) and
                // Thunder Storm (97/98) via `cast`; non-Sorceress heroes (Fortitude/Memory/charges) use `HOLDS`.
                if world.hud.class == Some(1) && matches!(id, 38 | 39 | 40 | 86 | 97 | 98) {
                    return true;
                }
                // Local Assassin already renders Burst of Speed (257) & Fade (272) via `assassin::state`;
                // non-Assassin Treachery users use `HOLDS`.
                if world.hud.class == Some(6) && matches!(id, 257 | 272) {
                    return true;
                }
                // The local Druid plays `wolf_into` (198) and `bear_into` (200) via `druid::Morph`
                // on cast; remote Druids and non-Druid Beast/Wolfhowl users use `OVERLAY_ASSETS` here.
                world.hud.class == Some(5) && matches!(id, 198 | 200) && std::env::var("D2R_MORPH").map_or(true, |v| v.trim() != "0")
            };
            let mut out = Vec::new();
            if let Some(asset) = cast_asset.filter(|asset| !owned_elsewhere(asset.id)) {
                out.push(OverlayCommand::Once(OverlayAttachment { owner, asset, aura: None }));
            }
            // aura-turn 1212: the loops of a linked (states.txt `aura`) state take the owner's aura turn.
            let aura = (*linked && aura_turn_on()).then_some(*state);
            out.extend(
                assets
                    .into_iter()
                    .filter(|asset| !owned_elsewhere(asset.id))
                    .map(|asset| OverlayCommand::Hold(OverlayAttachment { owner, asset, aura })),
            );
            out
        }
        Cue::Off { unit, removal, ends, .. } => {
            let rem_asset = removal.as_ref().and_then(once);
            let ids: Vec<u16> = ends.iter().filter_map(held).map(|a| a.id).collect();
            if rem_asset.is_none() && ids.is_empty() {
                return Vec::new();
            }
            let Some(owner) = overlay_recipient(*unit, world, &other_generation) else { return Vec::new() };
            let mut out = Vec::new();
            if let Some(asset) = rem_asset {
                out.push(OverlayCommand::Once(OverlayAttachment { owner, asset, aura: None }));
            }
            out.extend(ids.into_iter().map(|id| OverlayCommand::Cut(owner, id)));
            out
        }
        Cue::Clear { unit } => overlay_recipient(*unit, world, &other_generation).map(OverlayCommand::Retire).into_iter().collect(),
        Cue::ClearAll => vec![OverlayCommand::Reset],
    }
}

/// Scene-side contract. Use an admitted original definition and exact staged pose for this frame.
pub trait OverlayHost {
    type Anchor;
    type Instance: Copy;

    /// Also refuse owners blocked by the current renderer or owned by another visual route for this row.
    fn overlay_ready(&self, owner: OverlayRecipient, asset: OverlayAsset) -> bool;
    fn overlay_anchor(&self, owner: OverlayRecipient) -> Option<Self::Anchor>;
    fn overlay_playing(&self, instance: Self::Instance) -> bool;
    /// Construct a visual-only type-2 instance, using its original installed clock.
    fn start_overlay(&mut self, owner: OverlayRecipient, asset: OverlayAsset, anchor: &Self::Anchor) -> Option<Self::Instance>;
    /// aura-turn 1212: start a hold of a linked state (`aura`), which takes the owner's classic aura turn. Default: an
    /// ordinary start.
    fn start_aura_overlay(&mut self, owner: OverlayRecipient, asset: OverlayAsset, anchor: &Self::Anchor, aura: Option<u16>) -> Option<Self::Instance> {
        let _ = aura;
        self.start_overlay(owner, asset, anchor)
    }
    fn follow_overlay(&mut self, instance: Self::Instance, anchor: &Self::Anchor);
    /// Remove the existing instance on replacement or owner retirement.
    fn cut_overlay(&mut self, instance: Self::Instance);
}

/// item 8: the hold commands still in force (a held state overlay until its `Cut`, `Retire` or
/// `Reset`). A world opened later (waypoint travel, a new area) starts with empty draw slots and no inbox seat while it
/// loads, where a stamped command is dropped; the window re-queues these on each new seat
/// (`WorldPointer::refresh_holds`). `D2R_SHRINE_HOLD_RESEAT=0` off.
#[derive(Debug, Default)]
pub struct HeldSet(Vec<OverlayAttachment>);

impl HeldSet {
    pub fn apply(&mut self, command: &OverlayCommand) {
        match *command {
            OverlayCommand::Hold(a) => {
                self.0.retain(|h| h.key() != a.key());
                self.0.push(a);
            }
            OverlayCommand::Cut(owner, id) => self.0.retain(|h| !(h.owner == owner && h.asset.id == id)),
            OverlayCommand::Retire(owner) => self.0.retain(|h| h.owner != owner),
            OverlayCommand::Reset => self.0.clear(),
            OverlayCommand::Once(_) => {}
        }
    }

    pub fn commands(&self) -> Vec<OverlayCommand> {
        self.0.iter().map(|a| OverlayCommand::Hold(*a)).collect()
    }

    pub fn on() -> bool {
        std::env::var("D2R_SHRINE_HOLD_RESEAT").map_or(true, |v| v.trim() != "0")
    }
}

/// Build an attachment for an admitted `OVERLAY_ASSETS` row by overlay.txt `*ID` (e.g. `171` `dopllezon_appear`).
pub fn asset_attachment(owner: OverlayRecipient, overlay_id: u16) -> Option<OverlayAttachment> {
    let asset = *OVERLAY_ASSETS.iter().find(|row| row.id == overlay_id)?;
    Some(OverlayAttachment { owner, asset, aura: None })
}

/// Summon-spawn one-shot overlays (`valkyriestart` 165, `dopllezon_appear` 171, `shadowwarriorappear` 270)
/// arrive on the same packet burst as the summon's `0xAC` before the renderer has staged its pose; retry briefly until staged.
fn spawn_retry_once(asset_id: u16) -> bool {
    matches!(asset_id, 165 | 171 | 270)
}

/// One scene owns these slots. The key is wire type, ID and overlay; the stored owner is generation exact.
pub struct OverlaySlots<I> {
    running: BTreeMap<Key, (OverlayRecipient, I)>,
    /// item 8: held overlays (`OverlayCommand::Hold`), restarted whenever they are not running.
    held: BTreeMap<Key, OverlayAttachment>,
    /// Summon-spawn one-shot overlays awaiting the newly assigned unit's first staged pose (frames left).
    waiting_once: BTreeMap<Key, (OverlayAttachment, u8)>,
}

impl<I> Default for OverlaySlots<I> {
    fn default() -> Self { Self { running: BTreeMap::new(), held: BTreeMap::new(), waiting_once: BTreeMap::new() } }
}

impl<I: Copy> OverlaySlots<I> {
    /// Once after actor staging and before drawing. An unavailable start is discarded with the frame.
    pub fn overlay_frame(&mut self, commands: impl IntoIterator<Item = OverlayCommand>, host: &mut impl OverlayHost<Instance = I>) {
        let mut pending = BTreeMap::new();
        for (order, command) in commands.into_iter().enumerate() {
            match command {
                OverlayCommand::Once(cue) => {
                    self.waiting_once.remove(&cue.key());
                    pending.insert(cue.key(), (order, cue));
                }
                OverlayCommand::Hold(cue) => {
                    self.waiting_once.remove(&cue.key());
                    self.held.insert(cue.key(), cue);
                    pending.insert(cue.key(), (order, cue));
                }
                OverlayCommand::Cut(owner, id) => {
                    let key = (owner.wire().0, owner.wire().1, id);
                    remove_owned_overlays(&mut self.waiting_once, key, owner, |(cue, _)| cue.owner);
                    remove_owned_overlays(&mut self.held, key, owner, |cue| cue.owner);
                    remove_owned_overlays(&mut pending, key, owner, |(_, cue)| cue.owner);
                    if let Some((_, instance)) = remove_owned_overlays(&mut self.running, key, owner, |(seen, _)| *seen)
                        && host.overlay_playing(instance)
                    {
                        host.cut_overlay(instance);
                    }
                }
                OverlayCommand::Retire(owner) => {
                    self.waiting_once.retain(|_, (cue, _)| cue.owner != owner);
                    self.held.retain(|_, cue| cue.owner != owner);
                    pending.retain(|_, (_, cue)| cue.owner != owner);
                    self.running.retain(|_, &mut (seen, instance)| {
                        if seen != owner { return true }
                        if host.overlay_playing(instance) { host.cut_overlay(instance); }
                        false
                    });
                }
                OverlayCommand::Reset => {
                    self.waiting_once.clear();
                    self.held.clear();
                    pending.clear();
                    for (_, instance) in std::mem::take(&mut self.running).into_values() {
                        if host.overlay_playing(instance) { host.cut_overlay(instance); }
                    }
                }
            }
        }

        self.running.retain(|_, &mut (owner, instance)| {
            if !host.overlay_playing(instance) { return false }
            let Some(anchor) = host.overlay_anchor(owner) else {
                host.cut_overlay(instance);
                return false;
            };
            host.follow_overlay(instance, &anchor);
            true
        });

        // Retry summon-spawn one-shot overlays (`valkyriestart`, `dopllezon_appear`) until staged.
        let mut retry_left: BTreeMap<Key, u8> = BTreeMap::new();
        for (key, (cue, left)) in std::mem::take(&mut self.waiting_once) {
            if !self.running.contains_key(&key) && !pending.contains_key(&key) {
                pending.insert(key, (usize::MAX - 1, cue));
                retry_left.insert(key, left);
            }
        }
        // A held overlay that is not running (ended, or its owner was not staged) starts again.
        for (key, cue) in &self.held {
            if !self.running.contains_key(key) && !pending.contains_key(key) {
                pending.insert(*key, (usize::MAX, *cue));
            }
        }
        let mut starts: Vec<_> = pending.into_values().collect();
        starts.sort_unstable_by_key(|&(order, _)| order);
        for (_, cue) in starts {
            let key = cue.key();
            let held = self.held.contains_key(&key);
            let anchor = host.overlay_anchor(cue.owner);
            let Some(anchor) = anchor.filter(|_| host.overlay_ready(cue.owner, cue.asset)) else {
                if held {
                    hold_trace(&cue, if host.overlay_anchor(cue.owner).is_none() { "no staged pose" } else { "row not ready" });
                } else if spawn_retry_once(cue.asset.id) {
                    let left = retry_left.get(&key).copied().unwrap_or(120);
                    if left > 1 {
                        self.waiting_once.insert(key, (cue, left - 1));
                    }
                }
                continue;
            };
            if let Some((_, previous)) = self.running.remove(&key) {
                host.cut_overlay(previous);
            }
            if let Some(instance) = host.start_aura_overlay(cue.owner, cue.asset, &anchor, cue.aura) {
                if held { hold_trace(&cue, "started"); }
                self.running.insert(key, (cue.owner, instance));
            } else if held {
                hold_trace(&cue, "start refused");
            }
        }
    }
}

/// item 8: why a held shrine overlay does or does not start; a line when the reason of a row
/// changes (at most 48 lines per process).
fn hold_trace(cue: &OverlayAttachment, what: &'static str) {
    use std::sync::Mutex;
    static LAST: Mutex<(u32, Vec<(u16, &'static str)>)> = Mutex::new((0, Vec::new()));
    let Ok(mut last) = LAST.lock() else { return };
    let (lines, rows) = &mut *last;
    match rows.iter_mut().find(|(id, _)| *id == cue.asset.id) {
        Some((_, seen)) if *seen == what => return,
        Some((_, seen)) => *seen = what,
        None => rows.push((cue.asset.id, what)),
    }
    *lines += 1;
    if *lines <= 48 {
        eprintln!("clientwire: held overlay {} (row {}) on {:?}: {what}", cue.asset.name, cue.asset.id, cue.owner);
    }
}

#[cfg(test)]
mod tests;
