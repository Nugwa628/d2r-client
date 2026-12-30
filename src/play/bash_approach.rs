//! Right-button Bash approaches a live monster by unit identity before attempting the cast.
//! Use a unit move for the approach. The server resolves collision and combat.

use std::collections::HashMap;
use std::sync::OnceLock;

use d2r_assets::item_catalog::{ItemTable, WEAPONS};
use d2r_game::skills::Tsv;
use d2_gs::d2gs::{Position, WorldEvent};
use d2_items::items::ItemFlags;
use d2_gs::monsters::MonsterPacket;
use d2_gs::skill_casts::{CastHand, CastTarget};
use d2_gs::ui_commands::UiCommand;

use crate::casts::{BASH, CastAim, PlannedCast, UNIT_MONSTER, is_vanilla};
use crate::live_items::{LiveItems, Place};
use crate::monster_view::ActorKey;
use crate::presentation::Action;
use crate::world_feed::WorldIdentity;

use super::{
    Network,
    approach::{EXPIRE_MS, PLAYER_SIZE},
    movement::LifeState,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WeaponReach {
    item: Option<(u32, u32)>,
    adder: u8,
}

fn range_adders(text: &[u8]) -> Option<HashMap<String, u8>> {
    let table = Tsv::parse(text);
    if !table.has("code") || !table.has("rangeadder") {
        return None;
    }
    Some(
        table
            .rows
            .iter()
            .filter_map(|row| {
                let code = table.get(row, "code");
                let value = table.get(row, "rangeadder");
                let adder = if value.is_empty() {
                    0
                } else {
                    value.parse().ok()?
                };
                (!code.is_empty()).then(|| (code.to_owned(), adder))
            })
            .collect(),
    )
}

fn active_range_adders() -> Option<&'static HashMap<String, u8>> {
    static ADDERS: OnceLock<Option<HashMap<String, u8>>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    ADDERS
        .get_or_init(|| range_adders(&files.read(WEAPONS).ok()?))
        .as_ref()
}

pub(super) fn prewarm() {
    let _ = active_range_adders();
}

fn weapon_reach(items: &LiveItems, adders: &HashMap<String, u8>) -> Option<WeaponReach> {
    if !items.inventory_load_confirmed() {
        return None;
    }
    // Check active body slot 4 before slot 5.
    // The equipment reducer moves the inactive pair to 11/12.
    for slot in [4, 5] {
        let mut in_slot = items
            .items()
            .filter(|item| items.is_local(item) && item.place == Place::Equipped(slot));
        let Some(item) = in_slot.next() else { continue };
        if in_slot.next().is_some() {
            return None;
        }
        let flags = item.flags?;
        if flags.0 & (ItemFlags::BROKEN | ItemFlags::NO_EQUIP | ItemFlags::DELETED) != 0 {
            continue;
        }
        let entry = items.entry(item)?;
        if entry.table == ItemTable::Weapons {
            let adder = *adders.get(entry.code.as_str())?;
            return Some(WeaponReach {
                item: Some((item.id, item.spawn)),
                adder,
            });
        }
    }
    Some(WeaponReach {
        item: None,
        adder: 0,
    })
}

#[derive(Clone, Copy)]
struct TargetDistance {
    x: u16,
    y: u16,
    distance: i32,
    reach: i32,
}

impl TargetDistance {
    fn new(
        from: Position,
        target: Position,
        target_size: i32,
        moving: bool,
        range_adder: u8,
    ) -> Self {
        let x = from.x.abs_diff(target.x);
        let y = from.y.abs_diff(target.y);
        Self {
            x,
            y,
            distance: crate::monster_motion::unit_range(
                i32::from(x),
                i32::from(y),
                PLAYER_SIZE,
                target_size,
            ),
            reach: i32::from(range_adder) + i32::from(moving) + 1,
        }
    }

    fn outside_reach(self) -> bool {
        self.distance > self.reach
    }

    fn can_start_approach(self) -> bool {
        // One room at most (`movement` module note "Room reach").
        self.outside_reach() && self.x.max(self.y) <= super::movement::command_reach()
    }
}

pub(super) struct Pending {
    key: ActorKey,
    world: WorldIdentity,
    reach: WeaponReach,
    started_ms: u64,
    rooms: Vec<(u8, u16, u16)>,
}

impl Pending {
    pub(super) fn cleared_by(action: &Action) -> bool {
        matches!(
            action,
            Action::Move { .. }
                | Action::MoveInPlacement { .. }
                | Action::MoveToUnit { .. }
                | Action::WalkWorld(_)
                | Action::Cast { .. }
                | Action::PointerCast(_)
                | Action::CastHeld(_)
                | Action::SelectSkill { .. }
                | Action::InteractNpc { .. }
                | Action::InteractPlayer { .. }
                | Action::OperateStash { .. }
                | Action::PickUpGroundItem { .. }
                | Action::Resurrect
                | Action::Closed
        )
    }

    pub(super) fn invalidated_by(&mut self, event: &WorldEvent) -> bool {
        match event {
            WorldEvent::UnloadComplete | WorldEvent::ActLoaded { .. } => true,
            WorldEvent::Monster(MonsterPacket::Removed { unit }) => {
                unit.unit_type == UNIT_MONSTER && unit.id == self.key.id
            }
            WorldEvent::Room(room) if !room.added => {
                let before = self.rooms.len();
                self.rooms
                    .retain(|room_id| *room_id != (room.level, room.tile_x, room.tile_y));
                before != 0 && self.rooms.is_empty()
            }
            _ => false,
        }
    }
}

impl Network {
    /// Base melee reach is the equipped weapon's
    /// `rangeadder` + 1 (bare hands 1); None while the inventory or the weapons table is not known.
    pub(super) fn melee_reach(&self) -> Option<i32> {
        weapon_reach(&self.world.items, active_range_adders()?).map(|r| i32::from(r.adder) + 1)
    }

    /// The weapons.txt code of the weapon [`Self::melee_reach`] reads (inner None: bare
    /// hands); None while the inventory or the weapons table is not known.
    pub(super) fn weapon_code(&self) -> Option<Option<String>> {
        let items = &self.world.items;
        let reach = weapon_reach(items, active_range_adders()?)?;
        Some(reach.item.and_then(|(id, spawn)| {
            let item = items.items().find(|item| item.id == id && item.spawn == spawn)?;
            Some(items.entry(item)?.code.as_str().to_owned())
        }))
    }

    fn bash_reach(&self, now: u64) -> Option<WeaponReach> {
        let world = &self.world;
        if !is_vanilla(world.hud.right_skill, BASH)
            || world.hud.right_skill_source.is_some()
            || self.ui.pending() == Some(UiCommand::SwapWeaponSets)
            || self.movement.life != LifeState::Alive
            || self.held().busy()
            || world.items.cursor().is_some()
            || self.inventory.busy()
            || crate::casts::hero_in_town_at(world, self.movement.request_focus(now))
        {
            return None;
        }
        weapon_reach(&world.items, active_range_adders()?)
    }

    /// Measure from the drawn hero to the walking monster's drawn position or its last server point.
    /// Allow one extra subtile for a moving target.
    fn bash_distance(&self, key: ActorKey, reach: WeaponReach, now: u64) -> Option<TargetDistance> {
        let from = self
            .movement
            .predicted(now)
            .map(|[x, y]| Position { x: x.floor() as u16, y: y.floor() as u16 })
            .or(self.world.position)?;
        // the pointer's place stays the selectability gate
        let pointed = self.pointer.cast_position(&self.world, key, false)?;
        let unit = self.world.monsters.get(key.id)?;
        let class = unit.class.id.as_deref()?;
        // The Classic Baal tentacle family has a special reach shortcut.
        if unit.class.npc || class.starts_with("baaltentacle") || class.starts_with("tentacle") {
            return None;
        }
        let size = unit.class.size_x.filter(|&size| size >= 0)?;
        let target = self
            .movement
            .units
            .find(key.id.0, now)
            .map_or(pointed, |([x, y], _)| Position { x, y });
        let moving = super::melee_approach::moving_mode(unit.mode, unit.class.base_class, class);
        Some(TargetDistance::new(from, target, size, moving, reach.adder))
    }

    pub(super) fn start_bash_approach(
        &mut self,
        planned: &PlannedCast,
        key: ActorKey,
        run: bool,
        now: u64,
    ) -> bool {
        if !is_vanilla(Some(planned.skill), BASH)
            || planned.command.hand != CastHand::Right
            || planned.command.stand
            || planned.command.target
                != (CastTarget::Unit {
                    unit_type: u32::from(UNIT_MONSTER),
                    unit_id: key.id.0,
                })
        {
            return false;
        }
        let Some(world) = self.pointer.identity() else {
            return false;
        };
        let Some(reach) = self.bash_reach(now) else {
            return false;
        };
        if !self
            .bash_distance(key, reach, now)
            .is_some_and(TargetDistance::can_start_approach)
        {
            return false;
        }
        self.movement_context();
        let run = run && self.world.hud.stamina != Some(0);
        let command = self.movement.request_move_to_unit(
            u32::from(UNIT_MONSTER),
            key.id.0,
            run,
            self.world.player_id,
            self.world.position,
            now,
        );
        match command {
            Ok(command) => match self.session.send_move(&command) {
                Ok(()) => {
                    if let Some(script) = self.movement_script.as_mut() {
                        script.sent(&command);
                    }
                    self.bash_approach = Some(Pending {
                        key,
                        world,
                        reach,
                        started_ms: now,
                        rooms: self.world.room_set(),
                    });
                    if super::movement::move_trace_on() {
                        eprintln!(
                            "move: wire {} ms C2S {:#04x} Bash approach {command:?}, spawn {}, confirmed origin {:?}, weapon {reach:?}",
                            self.now_ms(),
                            command.opcode(),
                            key.spawn,
                            self.world.position
                        );
                    }
                }
                Err(e) => eprintln!("Bash: could not send approach {command:?}: {e}"),
            },
            Err(why) => eprintln!("Bash: approach was refused: {why:?}"),
        }
        true
    }

    pub(super) fn tick_bash_approach(&mut self, now: u64) {
        let Some(pending) = self.bash_approach.take() else {
            return;
        };
        if now.saturating_sub(pending.started_ms) >= EXPIRE_MS
            || self.pointer.identity() != Some(pending.world)
            || self.bash_reach(now) != Some(pending.reach)
        {
            return;
        }
        let Some(distance) = self.bash_distance(pending.key, pending.reach, now) else {
            return;
        };
        if distance.outside_reach() {
            self.bash_approach = Some(pending);
        } else {
            let aim = CastAim::Unit {
                unit_type: UNIT_MONSTER,
                unit_id: pending.key.id.0,
            };
            self.cast(CastHand::Right, aim, false, now, true);
        }
    }
}
