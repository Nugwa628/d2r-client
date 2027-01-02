//! Charged skills granted by the local player's active equipment on the 1.14d protocol.
//! Merged stat 204 grants a skill under the item's GUID. Its low byte holds the remaining
//! charges, updated via 0x3E. Select the exact skill id and owner GUID with 0x3C. Handle
//! ownerless 0x94 and 0x21 separately.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use d2_gs::d2gs::{Command, SkillHand, WorldEvent};
use d2_gs::item_commands::UseReply;
use d2_gs::monsters::MonsterPacket;
use d2_gs::ui_commands::{UiCommand, UiCommandGuard};
use d2_items::item_stats::StatListKind;
use d2_items::items::{ItemAction, ItemFlags};

use crate::live_items::{Holder, InstanceTail, LiveItem, LiveItems, OwnStats, Place};
use crate::presentation::WeaponSet;
use crate::world::{ClientWorld, PlayerHud};

const STAT_CHARGED_SKILL: u16 = 204;
const ACTIVE_SLOTS: RangeInclusive<u8> = 1..=10;
const ALL_EQUIPPED_SLOTS: RangeInclusive<u8> = 1..=12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChargedSkill {
    pub id: u16,
    pub owner: u32,
    pub rank: u8,
    pub remaining: u8,
}

pub(super) fn available(items: &LiveItems, player: u32) -> Vec<ChargedSkill> {
    let mut skills: Vec<_> = items.items().flat_map(|item| item_skills(item, player, ACTIVE_SLOTS)).collect();
    skills.sort_unstable_by_key(|skill| (skill.id, skill.owner));
    skills
}

/// Revalidate a snapshot tile or server hotkey against the same live data used to publish the tile.
pub(super) fn select(items: &LiveItems, player: u32, hand: SkillHand, id: u16, owner: u32) -> Option<Command> {
    charge(items, player, id, owner, ACTIVE_SLOTS).map(|_| Command::SelectSkill { id, hand, source: owner })
}

/// True when `owner` is an active equipped item granting `id` with
/// remaining charges > 0.
pub(super) fn has_active_charge(items: &LiveItems, player: u32, id: u16, owner: u32) -> bool {
    charge(items, player, id, owner, ACTIVE_SLOTS).is_some()
}

/// Rank of `owner`'s active charge for `id` when equipped with remaining charges > 0.
#[cfg(feature = "world")]
pub(super) fn active_charge_rank(items: &LiveItems, player: u32, id: u16, owner: u32) -> Option<u8> {
    charge(items, player, id, owner, ACTIVE_SLOTS).map(|skill| skill.rank)
}

fn charge(items: &LiveItems, player: u32, id: u16, owner: u32, slots: RangeInclusive<u8>) -> Option<ChargedSkill> {
    item_skills(items.get(owner)?, player, slots).find(|skill| skill.id == id)
}

/// The HUD and sheet share the join of the exact 0x23 owner to current equipment.
pub(super) fn joined_hud(world: &ClientWorld) -> PlayerHud {
    let mut hud = world.hud.clone();
    hud.retain_item_hands(|id, owner| {
        world.player_id.is_some_and(|player| charge(&world.items, player, id, owner, ACTIVE_SLOTS).is_some())
    });
    hud
}

/// Run after the live reducer. A removed or depleted owner needs a new 0x23 before it can be shown again.
pub(super) fn on_item_event(world: &mut ClientWorld, event: &WorldEvent) {
    let Some(player) = world.player_id else { return };
    let (changed, active_slots) = match event {
        // A weapon moving into a switch slot can still supply the cached selection when that set returns.
        WorldEvent::Item(packet) if packet.action == ItemAction::WeaponSwitch => (packet.item_id, ALL_EQUIPPED_SLOTS),
        WorldEvent::Item(packet) => (packet.item_id, ACTIVE_SLOTS),
        WorldEvent::ItemUse(UseReply::Stat(stat)) => (stat.item.0, ACTIVE_SLOTS),
        WorldEvent::Monster(MonsterPacket::Removed { unit }) if unit.unit_type == 4 => (unit.id.0, ACTIVE_SLOTS),
        _ => return,
    };
    let items = &world.items;
    world.hud.retain_item_hands(|id, owner| {
        owner != changed || charge(items, player, id, owner, active_slots.clone()).is_some()
    });
    world.retain_inactive_item_hands(|items, id, owner| {
        owner != changed || charge(items, player, id, owner, ALL_EQUIPPED_SLOTS).is_some()
    });
}

pub(super) fn selection_is_current(world: &ClientWorld, ui: &UiCommandGuard, set: WeaponSet) -> bool {
    world.player_id.is_some()
        && ui.pending() != Some(UiCommand::SwapWeaponSets)
        && ui.weapon_set().map(super::panel_set) == Some(set)
}

fn item_skills(item: &LiveItem, player: u32, slots: RangeInclusive<u8>) -> impl Iterator<Item = ChargedSkill> {
    let mut by_id = BTreeMap::new();
    if !equipped(item, player, slots) {
        return by_id.into_values().flatten();
    }
    let OwnStats::Lists(stats) = item.own_stats() else { return by_id.into_values().flatten() };
    for list in &stats.lists {
        for stat in list.stats.iter().filter(|stat| stat.id == STAT_CHARGED_SKILL) {
            let Ok(layer) = u16::try_from(stat.param) else { continue };
            let id = layer >> 6;
            let rank = (layer & 0x3f) as u8;
            let charge = u16::try_from(stat.value).ok().and_then(|value| {
                let [remaining, maximum] = value.to_le_bytes();
                (stat.val_shift == 0 && rank != 0 && remaining != 0 && remaining <= maximum
                    && matches!(list.kind, StatListKind::Base | StatListKind::Runeword))
                    .then_some(ChargedSkill { id, owner: item.id, rank, remaining })
            });
            // The server has one entry per (skill, owner). Conditional or repeated rows can make
            // that entry's current rank ambiguous, even when another row has positive charges.
            by_id.entry(id).and_modify(|entry| *entry = None).or_insert(charge);
        }
    }
    by_id.into_values().flatten()
}

fn equipped(item: &LiveItem, player: u32, slots: RangeInclusive<u8>) -> bool {
    let local = match item.holder {
        Holder::Own => true,
        Holder::Unit { unit_type: 0, unit_id } => unit_id == player,
        _ => false,
    };
    if !local
        || item.id == u32::MAX
        || !matches!(item.place, Place::Equipped(slot) if slots.contains(&slot))
        || matches!(item.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)
    {
        return false;
    }
    let Some(flags) = item.flags else { return false };
    if !flags.identified() || flags.0 & (ItemFlags::BROKEN | ItemFlags::NO_EQUIP | ItemFlags::DELETED) != 0 {
        return false;
    }
    // 0x3E can report that durability has reached zero before the item flags are refreshed.
    !matches!(&item.tail, InstanceTail::Decoded { tail, .. }
        if tail.durability.value().is_some_and(|durability| durability.current == Some(0)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMSTATCOST, ITEMTYPES, ItemCatalog, MISC, WEAPONS};
    use d2_gs::d2gs::{Position, decode_world};
    use d2_gs::ui_commands::{ActiveWeaponSet, ServerUiPacket};
    use d2_gs::item_commands::{ItemGuid, ItemStat};
    use d2_items::items::BodyLoc;

    use super::*;

    const PLAYER: u32 = 1;
    const TELEPORT: u16 = 54;
    const RANK: u8 = 3;
    const LAYER: u16 = (TELEPORT << 6) | RANK as u16;
    const FIRST: u32 = 0x1234;
    const SECOND: u32 = 0x1235;
    const ACTIVE_FLAGS: u32 = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED;
    const ITEM_COLUMNS: &str =
        "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tgemsockets\tnodurability\tdurability\n";

    struct Tables;

    impl CatalogFiles for Tables {
        fn read(&self, path: &str) -> Result<Vec<u8>, String> {
            let table = match path {
                WEAPONS => format!("{ITEM_COLUMNS}Dagger\tknif\tdgr\tdgr\t1\t2\tinvdgr\t0\t0\t0\t0\t16\n"),
                ARMOR | MISC => ITEM_COLUMNS.to_owned(),
                ITEMTYPES =>
                    "Code\tEquiv1\tMaxSockets1\tMaxSocketsLevelThreshold1\tMaxSockets2\tMaxSocketsLevelThreshold2\tMaxSockets3\n\
                     knif\tweap\t0\t25\t0\t40\t0\nweap\t\t0\t25\t0\t40\t0\n".to_owned(),
                ITEMSTATCOST =>
                    "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
                     armorclass\t31\t11\t10\t\t\t\t\t\t\n\
                     durability\t72\t9\t0\t\t\t\t\t\t\n\
                     maxdurability\t73\t8\t0\t\t\t\t\t\t\n\
                     item_numsockets\t194\t4\t0\t\t\t\t\t\t\n\
                     item_charged_skill\t204\t16\t0\t16\t\t\t\t\t\n".to_owned(),
                _ => return Err(format!("{path}: absent")),
            };
            Ok(table.into_bytes())
        }

        fn contains(&self, path: &str) -> bool {
            matches!(path, WEAPONS | ARMOR | MISC | ITEMTYPES | ITEMSTATCOST)
        }
    }

    fn live() -> LiveItems {
        // Use the widths in Tables for both the authored dagger tail and its charge rows.
        let catalog = Arc::new(ItemCatalog::load(&Tables, "enUS"));
        let mut items = LiveItems::with_server_columns(Some(catalog), &crate::server_stats::ServerColumns::Installed);
        items.set_player(PLAYER);
        items
    }

    /// Authored 0x9D fixture. Uses the normal frame and item-list decoding path before reaching LiveItems.
    fn equipment_event(owner: u32, id: u32, slot: BodyLoc, action: ItemAction, flags: u32, rows: &[(u16, u16)]) -> WorldEvent {
        let mut bits = Vec::new();
        let mut position = 0;
        let mut put = |value: u32, width| {
            for bit in 0..width {
                if position % 8 == 0 {
                    bits.push(0u8);
                }
                bits[position / 8] |= (((value >> bit) & 1) as u8) << (position % 8);
                position += 1;
            }
        };
        let mode = if slot == BodyLoc::None { 4 } else { 1 };
        for (value, width) in [
            (flags, 32), (101, 10), (mode, 3), (u32::from(slot.raw()), 4), (0, 4), (0, 4), (0, 3),
            (u32::from_le_bytes(*b"dgr "), 32), (0, 3), (30, 7), (4, 4), (0, 1), (0, 1),
            (0, 22), (16, 8), (16, 9),
        ] {
            put(value, width);
        }
        for &(layer, charges) in rows {
            put(u32::from(STAT_CHARGED_SKILL), 9);
            put(u32::from(layer), 16);
            put(u32::from(charges), 16);
        }
        put(511, 9);

        let mut frame = vec![0x9d, action.raw(), (13 + bits.len()) as u8, 0];
        frame.extend(id.to_le_bytes());
        frame.push(0);
        frame.extend(owner.to_le_bytes());
        frame.extend(bits);
        let (event, len) = decode_world(&frame).unwrap().unwrap();
        assert_eq!(len, frame.len());
        event
    }

    fn equipped(items: &mut LiveItems, owner: u32, id: u32, slot: BodyLoc, action: ItemAction, flags: u32, rows: &[(u16, u16)]) {
        let WorldEvent::Item(packet) = equipment_event(owner, id, slot, action, flags, rows) else { panic!("expected an item") };
        items.apply(&packet);
    }

    fn feed(world: &mut ClientWorld, ui: &mut UiCommandGuard, event: WorldEvent) {
        world.apply(&event);
        on_item_event(world, &event);
        match event {
            WorldEvent::Ui(packet) => { ui.on_server_packet(packet); }
            WorldEvent::LoadComplete => ui.on_load_complete(),
            _ => {}
        }
    }

    fn hand(hand: u8, id: u16, owner: u32) -> WorldEvent {
        let mut packet = vec![0x23, 0];
        packet.extend(PLAYER.to_le_bytes());
        packet.push(hand);
        packet.extend(id.to_le_bytes());
        packet.extend(owner.to_le_bytes());
        let (event, used) = decode_world(&packet).unwrap().unwrap();
        assert_eq!(used, packet.len());
        event
    }

    fn join() -> (ClientWorld, UiCommandGuard) {
        let mut world = ClientWorld::new("Sage");
        world.items = live();
        world.apply(&WorldEvent::PlayerAssigned {
            id: PLAYER, class: 0, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 },
        });
        let mut ui = UiCommandGuard::new();
        ui.set_player(PLAYER);
        ui.set_expansion(true);
        (world, ui)
    }

    #[test]
    fn charged_hand_join_follows_confirmed_swap_and_unequip_without_learned_fallback() {
        use d2_gs::skill_packets::{SkillEntry, SkillPacket};

        // An authored same-id charge source meets the Guided Arrow sheet's owner gate.
        const GUIDED_ARROW: u16 = 22;
        const LAYER: u16 = (GUIDED_ARROW << 6) | 3;
        let (mut world, mut ui) = join();
        world.apply(&WorldEvent::Skill(SkillPacket::List {
            unit_id: PLAYER, entries: vec![SkillEntry { skill: GUIDED_ARROW, hard: 7 }],
        }));
        let equip = |id, slot, action| equipment_event(
            PLAYER, id, slot, action, ACTIVE_FLAGS, &[(LAYER, 0x0c08)],
        );
        feed(&mut world, &mut ui, equip(FIRST, BodyLoc::RightArm, ItemAction::Equip));
        feed(&mut world, &mut ui, equip(SECOND, BodyLoc::SwitchRightArm, ItemAction::Equip));
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        feed(&mut world, &mut ui, hand(0, GUIDED_ARROW, FIRST));
        feed(&mut world, &mut ui, hand(1, GUIDED_ARROW, u32::MAX));
        let hud = joined_hud(&world);
        assert_eq!((hud.right_skill, hud.right_skill_source), (Some(GUIDED_ARROW), Some(FIRST)));
        assert_eq!(hud.own_hand_ids(), [Some(GUIDED_ARROW), None]);
        assert!(selection_is_current(&world, &ui, WeaponSet::One));
        assert_eq!(ui.swap_to(ActiveWeaponSet::Second, 0), Ok(Some(UiCommand::SwapWeaponSets)));
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::First));
        assert!(!selection_is_current(&world, &ui, WeaponSet::One));

        // The complete body moves precede 0x97 and the two new skill confirmations.
        feed(&mut world, &mut ui, equip(FIRST, BodyLoc::SwitchRightArm, ItemAction::WeaponSwitch));
        feed(&mut world, &mut ui, equip(SECOND, BodyLoc::RightArm, ItemAction::WeaponSwitch));
        assert_eq!(joined_hud(&world).own_hand_ids(), [Some(GUIDED_ARROW), None]);
        assert_eq!(joined_hud(&world).right_skill, None);
        assert!(!selection_is_current(&world, &ui, WeaponSet::One));
        let (switch, used) = decode_world(&[0x97]).unwrap().unwrap();
        assert_eq!(used, 1);
        feed(&mut world, &mut ui, switch);
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::Second));
        assert!(!selection_is_current(&world, &ui, WeaponSet::One));
        assert!(selection_is_current(&world, &ui, WeaponSet::Two));
        assert_eq!(joined_hud(&world).right_skill, None);
        assert!(select(&world.items, PLAYER, SkillHand::Right, GUIDED_ARROW, FIRST).is_none());

        feed(&mut world, &mut ui, hand(0, GUIDED_ARROW, SECOND));
        assert_eq!(joined_hud(&world).right_skill_source, Some(SECOND));
        assert_eq!(joined_hud(&world).own_hand_ids(), [None, None]);
        feed(&mut world, &mut ui, hand(1, GUIDED_ARROW, u32::MAX));
        assert_eq!(joined_hud(&world).own_hand_ids(), [Some(GUIDED_ARROW), None]);

        feed(&mut world, &mut ui, equip(SECOND, BodyLoc::None, ItemAction::Unequip));
        let hud = joined_hud(&world);
        assert_eq!((hud.right_skill, hud.right_skill_source), (None, None));
        assert_eq!(hud.own_hand_ids(), [Some(GUIDED_ARROW), None]);
        assert!(select(&world.items, PLAYER, SkillHand::Right, GUIDED_ARROW, SECOND).is_none());
        feed(&mut world, &mut ui, equip(SECOND, BodyLoc::RightArm, ItemAction::Equip));
        assert_eq!(joined_hud(&world).right_skill, None, "equip alone cannot restore an old hand");
        feed(&mut world, &mut ui, hand(0, GUIDED_ARROW, u32::MAX));
        assert_eq!(joined_hud(&world).own_hand_ids(), [Some(GUIDED_ARROW), Some(GUIDED_ARROW)]);
    }

    #[test]
    fn restored_set_at_join_keeps_the_hand_already_reported() {
        let (mut world, mut ui) = join();
        feed(&mut world, &mut ui, hand(0, 0, u32::MAX));
        feed(&mut world, &mut ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::Second));
        assert_eq!(joined_hud(&world).own_hand_ids(), [None, Some(0)]);

        feed(&mut world, &mut ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::First));
        assert_eq!(joined_hud(&world).own_hand_ids(), [None; 2]);
        feed(&mut world, &mut ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::Second));
        assert_eq!(joined_hud(&world).own_hand_ids(), [None, Some(0)]);
    }

    #[test]
    fn swap_round_trip_restores_each_confirmed_hand_without_a_repeat_selection() {
        use crate::character_damage::BLESSED_HAMMER;
        use d2_gs::skill_packets::SkillPacket;

        let (mut world, mut ui) = join();
        let equip = |slot| equipment_event(PLAYER, FIRST, slot, ItemAction::WeaponSwitch, ACTIVE_FLAGS, &[]);
        let shown = |world: &ClientWorld| crate::play::connected_skills_snapshot(world, None).0.own_hand_ids();
        let (switch, used) = decode_world(&[0x97]).unwrap().unwrap();
        assert_eq!(used, 1);
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        feed(&mut world, &mut ui, hand(1, BLESSED_HAMMER, u32::MAX));
        feed(&mut world, &mut ui, hand(0, TELEPORT, u32::MAX));
        assert_eq!(ui.swap_to(ActiveWeaponSet::Second, 0), Ok(Some(UiCommand::SwapWeaponSets)));
        feed(&mut world, &mut ui, equip(BodyLoc::SwitchRightArm));
        assert_eq!(shown(&world), [Some(BLESSED_HAMMER), Some(TELEPORT)]);
        assert!(!selection_is_current(&world, &ui, WeaponSet::One));
        feed(&mut world, &mut ui, switch.clone());
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::Second));
        assert_eq!(shown(&world), [None; 2], "no selection from the other set");
        feed(&mut world, &mut ui, hand(0, 0, u32::MAX));
        assert_eq!(shown(&world), [None, Some(0)]);
        feed(&mut world, &mut ui, hand(1, 36, u32::MAX));
        assert_eq!(shown(&world), [Some(36), Some(0)]);

        feed(&mut world, &mut ui, equip(BodyLoc::RightArm));
        feed(&mut world, &mut ui, switch.clone());
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::First));
        assert_eq!(shown(&world), [Some(BLESSED_HAMMER), Some(TELEPORT)]);
        assert_eq!(world.character_sheet_hands(shown(&world)), shown(&world));
        feed(&mut world, &mut ui, hand(0, 42, u32::MAX));
        assert_eq!(shown(&world), [Some(BLESSED_HAMMER), Some(42)]);

        feed(&mut world, &mut ui, switch.clone());
        // A trailing item update cannot erase confirmed hands or suppress a new assignment.
        feed(&mut world, &mut ui, equip(BodyLoc::SwitchRightArm));
        assert_eq!(shown(&world), [Some(36), Some(0)]);
        feed(&mut world, &mut ui, hand(1, 39, u32::MAX));
        assert_eq!(shown(&world), [Some(39), Some(0)]);
        feed(&mut world, &mut ui, WorldEvent::Skill(SkillPacket::Update {
            unit_type: 0, unit_id: PLAYER, skill: BLESSED_HAMMER, hard: 0, bonus: 0, remove: true,
        }));
        feed(&mut world, &mut ui, switch);
        assert_eq!(shown(&world), [None, Some(42)], "the removed own skill cannot be restored");
    }

    #[test]
    fn retained_live_swap_item_frames_preserve_the_already_confirmed_hands() {
        // Replay charge updates around skill selection.
        // The two local Attack confirmations arrive before the first 0x9D action 0x17 in each swap.
        let (mut world, mut ui) = join();
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        let left = [0x23, 0, 1, 0, 0, 0, 1, 0, 0, 0xff, 0xff, 0xff, 0xff];
        let right = [0x23, 0, 1, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff];
        let first = [
            0x9d, 0x17, 0x1e, 0x05, 0x01, 0, 0, 0, 0, 1, 0, 0, 0, 0x91, 0, 0x80,
            0, 0x65, 0x64, 0x17, 0x70, 0xe7, 0x46, 0x06, 0x82, 0xb1, 0xf0, 0xf0, 0xe0, 0x3f,
        ];
        let second = [
            0x9d, 0x17, 0x34, 0x05, 0x04, 0, 0, 0, 0, 1, 0, 0, 0, 0x91, 0x08, 0x80,
            0x04, 0x65, 0x64, 0x17, 0x30, 0x26, 0x37, 0x07, 0xd2, 0xb1, 0x70, 0x02, 0x45,
            0x41, 0xa1, 0xfe, 0x47, 0x80, 0x07, 0x4f, 0x89, 0xda, 0x85, 0x17, 0x46, 0x12,
            0x11, 0xa6, 0x92, 0x11, 0x66, 0x93, 0xf1, 0x27, 0xff, 0x01,
        ];
        for (set, item) in [(ActiveWeaponSet::Second, first.as_slice()), (ActiveWeaponSet::First, second.as_slice())] {
            for frame in [[0x97].as_slice(), &left, &right, item] {
                let (event, used) = decode_world(frame).unwrap().unwrap();
                assert_eq!(used, frame.len());
                feed(&mut world, &mut ui, event);
            }
            assert_eq!(ui.weapon_set(), Some(set));
            let (hud, _) = crate::play::connected_skills_snapshot(&world, None);
            assert_eq!(hud.own_hand_ids(), [Some(0), Some(0)]);
        }
    }

    #[test]
    fn swap_restores_the_exact_charged_owner_until_it_is_invalidated_while_inactive() {
        let (mut world, mut ui) = join();
        let equip = |item, slot, action| equipment_event(PLAYER, item, slot, action, ACTIVE_FLAGS, &[(LAYER, 0x0c08)]);
        let switch = |world: &mut ClientWorld, ui: &mut UiCommandGuard, incoming, outgoing| {
            feed(world, ui, equip(outgoing, BodyLoc::SwitchRightArm, ItemAction::WeaponSwitch));
            feed(world, ui, equip(incoming, BodyLoc::RightArm, ItemAction::WeaponSwitch));
            feed(world, ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
        };
        let stat = |remaining: u32| WorldEvent::ItemUse(UseReply::Stat(ItemStat {
            item: ItemGuid(FIRST), stat: STAT_CHARGED_SKILL, value: 0x0c00 | remaining, layer: LAYER,
        }));
        feed(&mut world, &mut ui, equip(FIRST, BodyLoc::RightArm, ItemAction::Equip));
        feed(&mut world, &mut ui, equip(SECOND, BodyLoc::SwitchRightArm, ItemAction::Equip));
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        feed(&mut world, &mut ui, hand(0, TELEPORT, FIRST));
        switch(&mut world, &mut ui, SECOND, FIRST);
        assert_eq!(joined_hud(&world).right_skill, None);
        feed(&mut world, &mut ui, hand(0, TELEPORT, SECOND));
        switch(&mut world, &mut ui, FIRST, SECOND);
        assert_eq!(joined_hud(&world).right_skill_source, Some(FIRST));
        switch(&mut world, &mut ui, SECOND, FIRST);
        assert_eq!(joined_hud(&world).right_skill_source, Some(SECOND));
        feed(&mut world, &mut ui, stat(0));
        feed(&mut world, &mut ui, stat(8));
        switch(&mut world, &mut ui, FIRST, SECOND);
        assert!(select(&world.items, PLAYER, SkillHand::Right, TELEPORT, FIRST).is_some());
        assert_eq!(joined_hud(&world).right_skill, None, "refill alone cannot restore the retired assignment");
        feed(&mut world, &mut ui, hand(0, TELEPORT, FIRST));
        assert_eq!(joined_hud(&world).right_skill_source, Some(FIRST));
    }

    #[test]
    fn swap_cache_is_retired_with_the_local_assignment() {
        let (mut world, mut ui) = join();
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        feed(&mut world, &mut ui, hand(0, TELEPORT, u32::MAX));
        feed(&mut world, &mut ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
        feed(&mut world, &mut ui, hand(1, 0, u32::MAX));
        let previous = world.hud.skill_owner;
        feed(&mut world, &mut ui, WorldEvent::PlayerAssigned {
            id: PLAYER, class: 1, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 },
        });
        assert_ne!(world.hud.skill_owner, previous);
        ui.retire_weapon_set();
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        feed(&mut world, &mut ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
        assert_eq!(joined_hud(&world).own_hand_ids(), [None; 2]);
    }

    #[test]
    fn connected_skill_picker_drops_prior_hero_charges_when_new_ranks_arrive() {
        use d2_gs::skill_packets::{SkillEntry, SkillPacket};

        let (mut world, _) = join();
        let list = |unit_id| WorldEvent::Skill(SkillPacket::List {
            unit_id, entries: vec![SkillEntry { skill: TELEPORT, hard: 1 }],
        });
        let equip = |owner, id| equipment_event(
            owner, id, BodyLoc::RightArm, ItemAction::Equip, ACTIVE_FLAGS, &[(LAYER, 0x0c08)],
        );
        world.apply(&list(PLAYER));
        world.apply(&equip(PLAYER, FIRST));
        world.apply(&equip(9, SECOND));
        world.apply(&hand(0, TELEPORT, FIRST));
        let (hud, view) = crate::play::connected_skills_snapshot(&world, None);
        assert_eq!(hud.right_skill_source, Some(FIRST));
        assert!(view.unwrap().selectable.iter().any(|s| s.source == Some(FIRST)));

        // A new id with the local name is the local corpse, so the
        // hero is replaced here by a class change on its own id.
        world.apply(&WorldEvent::PlayerAssigned {
            id: PLAYER, class: 1, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 },
        });
        assert!(world.items.get(FIRST).is_none());
        assert!(world.items.get(SECOND).is_some());
        world.apply(&list(PLAYER));
        let (hud, view) = crate::play::connected_skills_snapshot(&world, None);
        assert_eq!(hud.right_skill, None);
        assert!(view.unwrap().selectable.iter().all(|s| s.source.is_none()));
    }

    #[test]
    fn charged_skills_keep_exact_owners_and_follow_confirmed_item_updates() {
        let mut items = live();
        for (owner, id, slot, flags) in [
            (PLAYER, SECOND, BodyLoc::LeftArm, ACTIVE_FLAGS),
            (PLAYER, FIRST, BodyLoc::RightArm, ACTIVE_FLAGS),
            (PLAYER + 1, 3, BodyLoc::RightArm, ACTIVE_FLAGS),
            (PLAYER, 4, BodyLoc::SwitchRightArm, ACTIVE_FLAGS),
            (PLAYER, 5, BodyLoc::RightRing, ACTIVE_FLAGS | ItemFlags::BROKEN),
            (PLAYER, 6, BodyLoc::LeftRing, ACTIVE_FLAGS | ItemFlags::NO_EQUIP),
        ] {
            equipped(&mut items, owner, id, slot, ItemAction::Equip, flags, &[(LAYER, 0x0c0a)]);
        }
        let charged = |owner, remaining| ChargedSkill { id: TELEPORT, owner, rank: RANK, remaining };
        assert_eq!(available(&items, PLAYER), [charged(FIRST, 10), charged(SECOND, 10)]);
        assert!(select(&items, PLAYER, SkillHand::Right, TELEPORT, 4).is_none());
        assert!(select(&items, PLAYER, SkillHand::Right, TELEPORT, u32::MAX).is_none());
        let mut sent = Vec::new();
        select(&items, PLAYER, SkillHand::Left, TELEPORT, SECOND).unwrap().write(&mut sent).unwrap();
        assert_eq!(sent, [0x3c, 54, 0, 0, 0x80, 0x35, 0x12, 0, 0]);

        let update = |remaining: u32| ItemStat { item: ItemGuid(FIRST), stat: STAT_CHARGED_SKILL, value: 0x0c00 | remaining, layer: LAYER };
        items.apply_stat(&update(1));
        assert_eq!(available(&items, PLAYER), [charged(FIRST, 1), charged(SECOND, 10)]);
        items.apply_stat(&update(0));
        assert_eq!(available(&items, PLAYER), [charged(SECOND, 10)]);
        assert!(select(&items, PLAYER, SkillHand::Right, TELEPORT, FIRST).is_none());
        items.apply_stat(&update(12));
        assert_eq!(available(&items, PLAYER), [charged(FIRST, 12), charged(SECOND, 10)]);

        equipped(&mut items, PLAYER, FIRST, BodyLoc::SwitchRightArm, ItemAction::WeaponSwitch, ACTIVE_FLAGS, &[(LAYER, 0x0c0c)]);
        assert!(select(&items, PLAYER, SkillHand::Right, TELEPORT, FIRST).is_none());
        equipped(&mut items, PLAYER, 4, BodyLoc::RightArm, ItemAction::WeaponSwitch, ACTIVE_FLAGS, &[(LAYER, 0x0c0a)]);
        equipped(&mut items, PLAYER, SECOND, BodyLoc::LeftArm, ItemAction::Unequip, ACTIVE_FLAGS, &[(LAYER, 0x0c0a)]);
        assert_eq!(available(&items, PLAYER), [charged(4, 10)]);
        items.remove(4);
        assert!(available(&items, PLAYER).is_empty());
    }

    #[test]
    fn charged_skill_snapshot_keeps_rank_and_hotkey_owner_separate_from_learned_skills() {
        use d2_gs::skill_packets::{SkillEntry, SkillPacket};

        use crate::play::skills_view;
        use crate::presentation::{SelectableSkill, SkillHotkey, SkillSide};

        let mut world = ClientWorld::new("Sage");
        world.items = live();
        world.apply(&WorldEvent::PlayerAssigned {
            id: PLAYER,
            class: 1,
            name: b"Sage".to_vec(),
            position: Position { x: 180, y: 200 },
        });
        world.apply(&WorldEvent::Skill(SkillPacket::List {
            unit_id: PLAYER,
            entries: vec![SkillEntry { skill: TELEPORT, hard: 7 }],
        }));
        equipped(&mut world.items, PLAYER, FIRST, BodyLoc::RightArm, ItemAction::Equip, ACTIVE_FLAGS, &[(LAYER, 0x0c02)]);
        let mut hotkey = vec![0x7b, 3, TELEPORT as u8, 0x80];
        hotkey.extend(FIRST.to_le_bytes());
        let (event, size) = decode_world(&hotkey).unwrap().unwrap();
        assert_eq!(size, hotkey.len());
        world.apply(&event);

        let view = skills_view(&world, None).unwrap();
        assert_eq!(view.ranks, [(TELEPORT, 7)]);
        let own = SelectableSkill { id: TELEPORT, quantity: None, source: None, charge_rank: None };
        let item = SelectableSkill { id: TELEPORT, quantity: Some(2), source: Some(FIRST), charge_rank: Some(RANK) };
        // The picker always offers Universal Attack (skill 0) as a learned row
        // (`base_and_item_skills`, D2R_NEW_CHAR_FIX). It sits between the learned rows and the charges and
        // has no owner, so the charge row stays separate.
        let attack = crate::play::new_char_fix_on()
            .then_some(SelectableSkill { id: 0, quantity: None, source: None, charge_rank: None });
        let learned: Vec<_> = std::iter::once(own).chain(attack).collect();
        let with_item: Vec<_> = learned.iter().copied().chain([item]).collect();
        assert_eq!(view.selectable, with_item);
        let bound = Some(SkillHotkey { skill: TELEPORT, side: SkillSide::Left, source: Some(FIRST) });
        assert_eq!(view.hotkeys[3], bound);

        world.apply(&WorldEvent::ItemUse(UseReply::Stat(ItemStat {
            item: ItemGuid(FIRST), stat: STAT_CHARGED_SKILL, value: 0x0c00, layer: LAYER,
        })));
        let view = skills_view(&world, None).unwrap();
        assert_eq!(view.selectable, learned);
        assert_eq!(view.hotkeys[3], bound);
    }

    #[test]
    fn charged_skills_omit_ambiguous_or_invalid_layers() {
        let mut items = live();
        // A valid charge on the same item distinguishes filtering from a failed decode.
        let rows = [
            (LAYER, 0x0c0a), (LAYER + 1, 0x0201), (55 << 6, 0x0501),
            ((56 << 6) | 1, 0x0102), ((57 << 6) | 2, 0x0504),
        ];
        equipped(&mut items, PLAYER, FIRST, BodyLoc::RightArm, ItemAction::Equip, ACTIVE_FLAGS, &rows);
        let OwnStats::Lists(stats) = items.get(FIRST).expect("equipped dagger").own_stats() else {
            panic!("expected complete charge lists from the authored dagger");
        };
        let [base] = stats.lists.as_slice() else { panic!("expected one stat list") };
        assert_eq!(base.kind, StatListKind::Base);
        assert_eq!(base.stats.len(), rows.len());
        for (stat, (layer, charges)) in base.stats.iter().zip(rows) {
            assert_eq!((stat.id, stat.param, stat.value, stat.val_shift), (STAT_CHARGED_SKILL, u32::from(layer), i64::from(charges), 0));
        }
        assert_eq!(available(&items, PLAYER), [ChargedSkill { id: 57, owner: FIRST, rank: 2, remaining: 4 }]);
    }

    #[test]
    fn installed_warlock_swaps_filter_same_id_slots_and_retire_only_the_removed_hand() {
        use crate::play::{load_skill_requirements, skills_view_for};
        use crate::presentation::{SkillHotkey, SkillSide};
        use crate::skill_requirements::SkillSession;
        use d2_gs::skill_hotkeys::HotkeyPacket;
        use d2_gs::skill_packets::{SkillEntry, SkillPacket};

        // These synthetic grants model the same skill id across three distinct owners.
        const BOLT: u16 = 395;
        d2r_assets::gamefiles::require();
        let rules = load_skill_requirements().unwrap();
        let native = SkillSession::new(true, d2_gs::d2r::ALL_CAPABILITIES);
        let (mut world, mut ui) = join();
        feed(
            &mut world,
            &mut ui,
            WorldEvent::PlayerAssigned {
                id: PLAYER,
                class: 7,
                name: b"Sage".to_vec(),
                position: Position { x: 180, y: 200 },
            },
        );
        feed(
            &mut world,
            &mut ui,
            WorldEvent::Skill(SkillPacket::List {
                unit_id: PLAYER,
                entries: vec![SkillEntry { skill: BOLT, hard: 2 }],
            }),
        );
        let grant =
            |item, slot, action| equipment_event(PLAYER, item, slot, action, ACTIVE_FLAGS, &[((BOLT << 6) | 5, 0x0c03)]);
        feed(&mut world, &mut ui, grant(FIRST, BodyLoc::RightArm, ItemAction::Equip));
        feed(
            &mut world,
            &mut ui,
            grant(SECOND, BodyLoc::SwitchRightArm, ItemAction::Equip),
        );
        for (slot, hand_bits, item) in [(0, 8, u32::MAX), (14, 0, FIRST), (15, 0, SECOND)] {
            feed(
                &mut world,
                &mut ui,
                WorldEvent::SkillHotkey(HotkeyPacket {
                    slot,
                    skill: BOLT,
                    hand_bits,
                    item,
                }),
            );
        }
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        feed(&mut world, &mut ui, hand(1, BOLT, u32::MAX));
        feed(&mut world, &mut ui, hand(0, BOLT, FIRST));
        let saved = world.hotkeys.clone();
        let verify = |world: &ClientWorld, active: usize, inactive: usize| {
            let view = skills_view_for(world, Some(&rules), native).unwrap();
            assert_eq!(
                view.hotkeys[active],
                Some(SkillHotkey {
                    side: SkillSide::Right,
                    skill: BOLT,
                    source: Some(if active == 14 { FIRST } else { SECOND }),
                })
            );
            assert_eq!(view.hotkeys[inactive], None);
            assert_eq!(world.hotkeys, saved);
        };
        verify(&world, 14, 15);
        assert_eq!(
            ui.swap_to(ActiveWeaponSet::Second, 0),
            Ok(Some(UiCommand::SwapWeaponSets))
        );
        assert!(!selection_is_current(&world, &ui, WeaponSet::One));
        feed(
            &mut world,
            &mut ui,
            grant(FIRST, BodyLoc::SwitchRightArm, ItemAction::WeaponSwitch),
        );
        feed(
            &mut world,
            &mut ui,
            grant(SECOND, BodyLoc::RightArm, ItemAction::WeaponSwitch),
        );
        assert_eq!(joined_hud(&world).right_skill, None);
        assert!(!selection_is_current(&world, &ui, WeaponSet::Two));
        feed(&mut world, &mut ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
        assert!(selection_is_current(&world, &ui, WeaponSet::Two));
        verify(&world, 15, 14);
        assert_eq!(joined_hud(&world).right_skill, None);
        feed(&mut world, &mut ui, hand(1, BOLT, u32::MAX));
        feed(&mut world, &mut ui, hand(0, BOLT, SECOND));

        // Remove the learned skill on both sets. Neither item loses its own assignment.
        feed(
            &mut world,
            &mut ui,
            WorldEvent::Skill(SkillPacket::Update {
                unit_type: 0,
                unit_id: PLAYER,
                skill: BOLT,
                hard: 0,
                bonus: 0,
                remove: true,
            }),
        );
        let hud = joined_hud(&world);
        assert_eq!(
            (hud.left_skill, hud.right_skill, hud.right_skill_source),
            (None, Some(BOLT), Some(SECOND))
        );
        assert!(
            !skills_view_for(&world, Some(&rules), native)
                .unwrap()
                .selectable
                .iter()
                .any(|s| s.id == BOLT && s.source.is_none())
        );
        feed(
            &mut world,
            &mut ui,
            grant(SECOND, BodyLoc::SwitchRightArm, ItemAction::WeaponSwitch),
        );
        feed(
            &mut world,
            &mut ui,
            grant(FIRST, BodyLoc::RightArm, ItemAction::WeaponSwitch),
        );
        feed(&mut world, &mut ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
        verify(&world, 14, 15);
        let hud = joined_hud(&world);
        assert_eq!(
            (hud.left_skill, hud.right_skill, hud.right_skill_source),
            (None, Some(BOLT), Some(FIRST))
        );
        feed(
            &mut world,
            &mut ui,
            WorldEvent::Skill(SkillPacket::Update {
                unit_type: 0,
                unit_id: PLAYER,
                skill: BOLT,
                hard: 1,
                bonus: 0,
                remove: false,
            }),
        );
        let current = skills_view_for(&world, Some(&rules), native).unwrap();
        assert_eq!(
            current.hotkeys[0],
            Some(SkillHotkey {
                side: SkillSide::Left,
                skill: BOLT,
                source: None
            })
        );
        assert_eq!(joined_hud(&world).left_skill, None);
        feed(&mut world, &mut ui, hand(1, BOLT, u32::MAX));
        assert_eq!(joined_hud(&world).own_hand_ids(), [Some(BOLT), None]);

        // Replacing and returning to the same visible hero between snapshots
        // must discard both cached sets and the old slots, even if a GUID recurs.
        let original = world.hud.skill_owner;
        for class in [1, 7] {
            feed(
                &mut world,
                &mut ui,
                WorldEvent::PlayerAssigned {
                    id: PLAYER,
                    class,
                    name: b"Sage".to_vec(),
                    position: Position { x: 180, y: 200 },
                },
            );
        }
        assert_ne!(world.hud.skill_owner, original);
        ui.retire_weapon_set();
        feed(
            &mut world,
            &mut ui,
            WorldEvent::Skill(SkillPacket::List {
                unit_id: PLAYER,
                entries: vec![SkillEntry { skill: BOLT, hard: 2 }],
            }),
        );
        feed(&mut world, &mut ui, grant(FIRST, BodyLoc::RightArm, ItemAction::Equip));
        feed(&mut world, &mut ui, WorldEvent::LoadComplete);
        let restored = skills_view_for(&world, Some(&rules), native).unwrap();
        assert!(
            restored
                .selectable
                .iter()
                .any(|s| s.id == BOLT && s.source == Some(FIRST))
        );
        assert!(restored.hotkeys.iter().all(Option::is_none));
        assert!(world.hotkeys.slots().iter().all(Option::is_none));
        for _ in 0..2 {
            feed(&mut world, &mut ui, WorldEvent::Ui(ServerUiPacket::WeaponSwitch));
            assert_eq!((world.hud.left_skill, world.hud.right_skill), (None, None));
        }
    }
}
