//! Set roster data for ordinary item hover. Placement is taken from confirmed local item packets.
//! A hovered stash piece lists itself as carried. Resolve set membership from sets.txt and setitems.txt.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use d2r_assets::item_catalog::{ItemCode, SETITEMS, WireRow};
use d2_items::items::{ItemAction, ItemFlags, ItemQuality};

use crate::live_items::{LiveItem, Place};

const SETS: &str = "data/global/excel/sets.txt";

/// Set names and pieces are localization keys. Members are in setitems record order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetMembership {
    pub set_name_key: String,
    pub members: Vec<SetMember>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetMember {
    pub name_key: String,
    pub presence: SetPresence,
}

/// Confirmed presence of a piece type. Several copies contribute the strongest evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SetPresence {
    Missing,
    Unknown,
    Carried,
    /// Identified, active body slot, usable and unbroken.
    Worn,
}

#[derive(Debug)]
struct ItemSet {
    name_key: String,
    members: Vec<(u16, String)>,
}

#[derive(Debug)]
pub struct SetTables {
    sets: Vec<ItemSet>,
    by_piece: HashMap<u16, (usize, ItemCode)>,
}

impl SetTables {
    fn parse(sets: &str, pieces: &str) -> Result<Self, String> {
        let mut out = Self { sets: Vec::new(), by_piece: HashMap::new() };
        let mut by_key = HashMap::new();
        for [key, name] in columns(sets, ["index", "name"])? {
            if key.is_empty() || name.is_empty() {
                continue;
            }
            if by_key.insert(key, out.sets.len()).is_some() {
                return Err(format!("duplicate sets.txt key {key}"));
            }
            out.sets.push(ItemSet { name_key: name.to_owned(), members: Vec::new() });
        }
        let mut record = 0u32;
        for [id_cell, set, name, base] in columns(pieces, ["*ID", "set", "index", "item"])? {
            if name == "Expansion" {
                continue;
            }
            let id = if id_cell.is_empty() { u16::try_from(record).ok() } else { id_cell.parse::<u16>().ok() };
            record += 1;
            if id_cell.is_empty() && base.is_empty() {
                continue;
            }
            let Some(id) = id else { continue };
            let Some(&group) = by_key.get(set) else { return Err(format!("setitems row {id}: unknown set {set}")) };
            let base = ItemCode::new(base).ok_or_else(|| format!("setitems row {id}: invalid base code"))?;
            if name.is_empty() || out.by_piece.insert(id, (group, base)).is_some() {
                return Err(format!("setitems row {id}: missing key or duplicate record"));
            }
            out.sets[group].members.push((id, name.to_owned()));
        }
        for set in &mut out.sets {
            set.members.sort_unstable_by_key(|(record, _)| *record);
        }
        Ok(out)
    }

    fn piece_for(&self, item: &LiveItem) -> Option<(u16, usize)> {
        let WireRow::Row(record) = item.quality_row else { return None };
        let (group, base) = self.by_piece.get(&record)?;
        (item.code.as_ref() == Some(base)).then_some((record, *group))
    }

    /// Give only identified hovered set records a roster. Local inputs exclude known foreign owners.
    pub(crate) fn for_item<'a>(
        &self,
        hovered: &LiveItem,
        local_items: impl Iterator<Item = &'a LiveItem>,
        inventory_loaded: bool,
    ) -> Option<SetMembership> {
        if hovered.quality != Some(ItemQuality::Set) || !hovered.flags.is_some_and(|f| f.identified()) {
            return None;
        }
        let (_, group) = self.piece_for(hovered)?;
        let set = &self.sets[group];
        let local_items = local_items.collect::<Vec<_>>();
        // A body swap can send the replacement before the old item reaches the cursor. Count
        // every claimant, including ordinary items, before qualifying a worn set piece.
        let mut active_slots = [0u8; 11];
        for item in &local_items {
            if let Place::Equipped(slot @ 1..=10) = item.place
                && item.last_action != ItemAction::Unequip
            {
                let claims = &mut active_slots[usize::from(slot)];
                *claims = claims.saturating_add(1);
            }
        }
        let mut found = HashMap::<u16, SetPresence>::new();
        let mut incomplete = !inventory_loaded;
        for item in local_items {
            let Some(mut presence) = position(item, &active_slots) else { continue };
            // A hovered stash piece lists itself in the set colour. Other stash
            // pieces keep no confirmed rule.
            if item.id == hovered.id && matches!(item.place, Place::Stash { .. }) {
                presence = presence.max(SetPresence::Carried);
            }
            if item.flags.is_some_and(|f| f.compact() || !f.identified()) {
                continue;
            }
            match item.quality {
                Some(ItemQuality::Set) => {}
                None => {
                    incomplete = true;
                    continue;
                }
                _ => continue,
            }
            match self.piece_for(item) {
                Some((record, item_group)) if item_group == group => {
                    let state = found.entry(record).or_insert(SetPresence::Missing);
                    *state = (*state).max(presence);
                }
                Some(_) => {}
                None => incomplete = true,
            }
        }
        let absent = if incomplete { SetPresence::Unknown } else { SetPresence::Missing };
        Some(SetMembership {
            set_name_key: set.name_key.clone(),
            members: set.members.iter().map(|(record, key)| SetMember {
                name_key: key.clone(),
                presence: found.get(record).copied().unwrap_or(absent),
            }).collect(),
        })
    }
}

fn position(item: &LiveItem, active_slots: &[u8; 11]) -> Option<SetPresence> {
    use SetPresence::{Carried, Unknown, Worn};
    Some(match item.place {
        Place::Equipped(slot @ 1..=10)
            if item.last_action == ItemAction::Unequip || active_slots[usize::from(slot)] > 1 => Unknown,
        Place::Equipped(1..=10) => match item.flags {
            Some(f) if !f.has(ItemFlags::BROKEN) && !f.has(ItemFlags::NO_EQUIP) => Worn,
            Some(_) => Carried,
            None => Unknown,
        },
        Place::Bag { .. } | Place::Equipped(11..=12) if item.flags.is_some() => Carried,
        // The carried colour for these locations is unconfirmed.
        Place::Bag { .. } | Place::Equipped(_) | Place::Stash { .. } | Place::Cube { .. } | Place::Extra { .. }
        | Place::Belt(_) | Place::Cursor | Place::Unplaced => Unknown,
        Place::Ground { .. } | Place::Shop { .. } | Place::Trade { .. } | Place::Socket { .. } => return None,
        Place::TradeOffer { .. } => return None, // The trade partner's offer
    })
}

fn columns<'a, const N: usize>(text: &'a str, names: [&str; N]) -> Result<Vec<[&'a str; N]>, String> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header: Vec<_> = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
    let mut positions = [0; N];
    for (i, name) in names.into_iter().enumerate() {
        positions[i] = header.iter().position(|&col| col == name).ok_or_else(|| format!("missing set table column {name}"))?;
    }
    Ok(lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let cells: Vec<_> = line.split('\t').collect();
            positions.map(|i| cells.get(i).map_or("", |cell| cell.trim()))
        })
        .collect())
}

pub fn installed() -> Option<Arc<SetTables>> {
    static TABLES: OnceLock<Option<Arc<SetTables>>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLES.get_or_init(|| {
        let read = |path| {
            let bytes = files.read(path).map_err(|err| format!("{path}: {err}"))?;
            String::from_utf8(bytes).map_err(|err| format!("{path}: {err}"))
        };
        let load = || Ok::<_, String>(Arc::new(SetTables::parse(&read(SETS)?, &read(SETITEMS)?)?));
        load().map_err(|err| eprintln!("set membership tables unavailable: {err}")).ok()
    }).clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ItemCatalog};
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_items::items::{BodyLoc, CompleteHeader, InvPage, ItemMode, QualityData, QualityRow};

    use crate::live_items::tests::{F, ME, bits, code, equip, owned, stored};
    use crate::live_items::LiveItems;
    use crate::world::ClientWorld;

    const SET: &str = "Sigon's Complete Steel";
    const SET_TEXT: &str = "index\tname\nSigon's Complete Steel\tSigon's Complete Steel\n";
    const PIECES: &str = "index\t*ID\tset\titem\n\
        Sigon's Gage\t35\tSigon's Complete Steel\thgl\n\
        Sigon's Visor\t36\tSigon's Complete Steel\tghm\n\
        Sigon's Shelter\t37\tSigon's Complete Steel\tgth\n\
        Sigon's Sabot\t38\tSigon's Complete Steel\thbt\n\
        Sigon's Wrap\t39\tSigon's Complete Steel\thbl\n\
        Sigon's Guard\t40\tSigon's Complete Steel\ttow\n";

    struct Fixture;

    impl CatalogFiles for Fixture {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            Ok(match rel {
                ARMOR => "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\nHeavy Gloves\tglov\thgl\thgl\t2\t2\nTower Shield\tshie\ttow\ttow\t2\t3\n",
                SETITEMS => PIECES,
                _ => return Err(format!("fixture has no {rel}")),
            }.as_bytes().to_vec())
        }
        fn contains(&self, _: &str) -> bool { false }
    }

    #[test]
    fn set_membership_follows_confirmed_local_inventory_and_weapon_moves() {
        use SetPresence::{Carried, Missing, Unknown, Worn};
        const GUARD: u32 = 100;
        const GAGE: u32 = 101;
        let mut world = ClientWorld::new("SetFixture");
        world.items = LiveItems::new(Some(Arc::new(ItemCatalog::load(&Fixture, "enUS"))))
            .with_set_membership_tables(Some(Arc::new(SetTables::parse(SET_TEXT, PIECES).unwrap())));
        world.apply(&WorldEvent::PlayerAssigned {
            id: ME, name: b"SetFixture".to_vec(), class: 3, position: Position { x: 10, y: 20 },
        });
        let send = |world: &mut ClientWorld, id, owner, action, mode, loc, flags| {
            let (base, record) = if id == GUARD { (b"tow ", 40) } else { (b"hgl ", 35) };
            let mut item = bits(flags, mode, loc, code(base));
            item.complete = Some(CompleteHeader {
                sockets_filled: 0, item_level: 20, quality: ItemQuality::Set, inv_gfx: None, auto_affix: None,
            });
            item.quality_data = Some(QualityData::Set(QualityRow::Row(record)));
            world.apply(&WorldEvent::Item(owned(action, id, owner, item)));
        };
        let roster = |world: &mut ClientWorld, id| {
            world.items.view().items.iter().find(|item| item.id == id).unwrap().hover.set_membership.clone().unwrap()
        };
        let presence = |world: &mut ClientWorld, id| {
            roster(world, id).members.into_iter().map(|m| m.presence).collect::<Vec<_>>()
        };
        let bag = stored(0, 0, Some(InvPage::Inventory));
        send(&mut world, GUARD, (0, ME), ItemAction::PutInContainer, ItemMode::Stored, bag, F);
        let before = roster(&mut world, GUARD);
        assert_eq!(before.set_name_key, SET);
        assert_eq!(before.members.iter().map(|m| m.name_key.as_str()).collect::<Vec<_>>(),
                   ["Sigon's Gage", "Sigon's Visor", "Sigon's Shelter", "Sigon's Sabot", "Sigon's Wrap", "Sigon's Guard"]);
        assert_eq!(presence(&mut world, GUARD), [Unknown, Unknown, Unknown, Unknown, Unknown, Carried]);
        world.apply(&WorldEvent::LoadComplete);
        assert_eq!(presence(&mut world, GUARD), [Missing, Missing, Missing, Missing, Missing, Carried]);

        let gloves = equip(BodyLoc::Gloves);
        send(&mut world, GAGE, (0, ME + 1), ItemAction::Equip, ItemMode::Equip, gloves, F);
        assert_eq!(presence(&mut world, GUARD)[0], Missing);
        send(&mut world, GAGE, (1, ME), ItemAction::Equip, ItemMode::Equip, gloves, F);
        assert_eq!(presence(&mut world, GUARD)[0], Missing);
        send(&mut world, GAGE, (0, ME), ItemAction::Equip, ItemMode::Equip, gloves, F & !ItemFlags::IDENTIFIED);
        assert_eq!(presence(&mut world, GUARD)[0], Missing);
        send(&mut world, GAGE, (0, ME), ItemAction::Equip, ItemMode::Equip, gloves, F);
        assert_eq!(presence(&mut world, GUARD)[0], Worn);
        let off_hand = equip(BodyLoc::LeftArm);
        send(&mut world, GUARD, (0, ME), ItemAction::Equip, ItemMode::Equip, off_hand, F);
        assert_eq!(presence(&mut world, GUARD), [Worn, Missing, Missing, Missing, Missing, Worn]);

        world.apply(&WorldEvent::Ui(d2_gs::ui_commands::ServerUiPacket::WeaponSwitch));
        assert_eq!(presence(&mut world, GAGE)[5], Worn);
        send(&mut world, GUARD, (0, ME), ItemAction::WeaponSwitch, ItemMode::Equip, equip(BodyLoc::SwitchLeftArm), F);
        assert_eq!(presence(&mut world, GAGE)[5], Carried);
        send(&mut world, GUARD, (0, ME), ItemAction::WeaponSwitch, ItemMode::Equip, off_hand, F | ItemFlags::NO_EQUIP);
        assert_eq!(presence(&mut world, GAGE)[5], Carried);

        send(&mut world, GUARD, (0, ME), ItemAction::PutInContainer, ItemMode::Stored, stored(0, 0, Some(InvPage::Stash)), F);
        assert_eq!(presence(&mut world, GAGE)[5], Unknown);
        // The hovered stash piece itself has no inventory view row, so consult the tables.
        let tables = SetTables::parse(SET_TEXT, PIECES).unwrap();
        let guard = world.items.get(GUARD).unwrap();
        let stash_roster = tables.for_item(guard, world.items.items(), true).unwrap();
        assert_eq!(stash_roster.members.iter().map(|m| m.presence).collect::<Vec<_>>(), [Worn, Missing, Missing, Missing, Missing, Carried]);
        send(&mut world, GUARD, (0, ME), ItemAction::DropToGround, ItemMode::OnGround, d2_items::items::ItemLocation::Ground { x: 10, y: 20 }, F);
        assert_eq!(presence(&mut world, GAGE)[5], Missing);
    }

    #[test]
    fn set_tables_parse_blank_id_cells_by_sequential_record_index() {
        let pieces = "index\t*ID\tset\titem\n\
            Sigon's Gage\t\tSigon's Complete Steel\thgl\n\
            Expansion\t\t\t\n\
            Sigon's Guard\t\tSigon's Complete Steel\ttow\n\
            Section Heading\t\t\t\n\
            Sigon's Visor\t\tSigon's Complete Steel\tghm\n";
        let tables = SetTables::parse(SET_TEXT, pieces).unwrap();
        assert_eq!(tables.sets.len(), 1);
        assert_eq!(
            tables.sets[0].members,
            vec![
                (0, "Sigon's Gage".to_owned()),
                (1, "Sigon's Guard".to_owned()),
                (3, "Sigon's Visor".to_owned()),
            ]
        );
        assert_eq!(tables.by_piece.get(&0), Some(&(0, ItemCode::new("hgl").unwrap())));
        assert_eq!(tables.by_piece.get(&1), Some(&(0, ItemCode::new("tow").unwrap())));
        assert!(!tables.by_piece.contains_key(&2));
        assert_eq!(tables.by_piece.get(&3), Some(&(0, ItemCode::new("ghm").unwrap())));
    }

    #[test]
    fn set_tables_blank_lines_spacer_and_stub_rows_keep_ordinals_aligned() {
        let pieces = "index\t*ID\tset\titem\t*eol\n\
            Sigon's Gage\t\tSigon's Complete Steel\thgl\t0\n\
            \t\t\t\t\n\
            Sigon's Guard\t\tSigon's Complete Steel\ttow\t0\n\
            \t\t\t\t0\n\
            Stub Piece\t\tSigon's Complete Steel\t\t0\n\
            Sigon's Visor\t\tSigon's Complete Steel\tghm\t0\n";
        let tables = SetTables::parse(SET_TEXT, pieces).unwrap();
        assert_eq!(
            tables.sets[0].members,
            vec![
                (0, "Sigon's Gage".to_owned()),
                (1, "Sigon's Guard".to_owned()),
                (4, "Sigon's Visor".to_owned()),
            ]
        );
        assert_eq!(tables.by_piece.get(&0), Some(&(0, ItemCode::new("hgl").unwrap())));
        assert_eq!(tables.by_piece.get(&1), Some(&(0, ItemCode::new("tow").unwrap())));
        assert!(!tables.by_piece.contains_key(&2));
        assert!(!tables.by_piece.contains_key(&3));
        assert_eq!(tables.by_piece.get(&4), Some(&(0, ItemCode::new("ghm").unwrap())));
    }
}
