//! equip round 3: the colour inputs of the worn items (presentation only).
//!
//! For each drawn player, pass the worn items selected by `worn_of` (holder unit, equipped in head,
//! tors, rarm or larm) to `equip::colour` with these inputs
//!
//! - the quality (the item message's quality number, `ItemQuality`);
//! - the uniqueitems / setitems record of a unique or set item (`LiveItem::quality_row`);
//! - the magic / rare prefix and suffix wire ids and the automagic id (`item_affixes::level_affixes` on the price
//!   cache's complete header, `merchant_price_view::PriceWire::header`); an item whose affixes are not decoded or not
//!   sent (unidentified) carries none and its gap is noted;
//! - the first socket child's code (`LiveItems::socketed`, socket order);
//! - round 6: the ETHEREAL item flag (`LiveItem::flags`);
//! - the holder's active colour states (enchant, venomclaws, ...). The local
//!   player's come from its confirmed state messages (`resistance_feed::player_state`, the protocol lane's state
//!   store, read only); the other players' are not stored by the client (gap: none are sent on).
//!
//! Item state is read only.

use std::collections::BTreeMap;

use d2_items::items::{ItemAction, ItemQuality};

use d2r_assets::item_catalog::WireRow;

use crate::live_items::{Holder, LiveItem, LiveItems, Place};
use crate::presentation::vendor_prices::HeaderFacts;

/// The body locations `play::movement::others::worn_of` draws (same list and names).
const WORN: [(u8, &str); 4] = [(1, "head"), (3, "tors"), (4, "rarm"), (5, "larm")];

/// One worn item's colour inputs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WornColour {
    pub code: String,
    /// The wire quality number (1 inferior .. 9 tempered); None: not decoded or outside 1..9.
    pub quality: Option<u8>,
    /// uniqueitems / setitems record of a unique or set item.
    pub quality_row: Option<u32>,
    /// magicprefix / magicsuffix wire ids (the 1-based rows; 0 = none is left out).
    pub prefixes: Vec<u32>,
    pub suffixes: Vec<u32>,
    pub auto_affix: Option<u32>,
    /// The first socket child's item code.
    pub first_socket: Option<String>,
    /// the holder unit's active states (states.txt rows).
    pub unit_states: Vec<u32>,
    /// the item flags carry ETHEREAL (0x0040_0000; the render draws an ethereal weapon or shield see-through).
    pub ethereal: bool,
    /// Inputs the item state does not carry yet (affixes not decoded, unidentified, ...).
    pub gaps: Vec<String>,
}

/// the active states of the local player (`player_state`: the confirmed state store's answer per state; the
/// states before its first 0xAA count as none).
pub fn active_states(player_state: impl Fn(u16) -> Option<bool>) -> Vec<u32> {
    (0..d2_gs::unit_states::STATE_LIMIT).filter(|s| player_state(*s) == Some(true)).map(u32::from).collect()
}

/// Round 5 follow-up: another player's states from clientwire's per-unit state store (`WireView::unit_states`,
/// read only; the 0xA7 / 0xA8 / 0xA9 / 0xAA facts of every known unit). Unit type 0 is a player.
pub fn unit_states(unit_states: &[((u8, u32), Vec<u16>)], player: u32) -> Vec<u32> {
    unit_states.iter().find(|((t, u), _)| *t == 0 && *u == player).map(|(_, s)| s.iter().copied().map(u32::from).collect()).unwrap_or_default()
}

/// Returns true when any active state carries a whole-unit body color shift
/// (`freeze`/`cold`/`holywindcold`/`blue`, `poison`, `red`, `shadowwarrior`/`fade`,
/// or Warlock sigil states `192..=194`) so unequipped players keep their body tint.
pub fn carries_body_state_tint(states: &[u32]) -> bool {
    states
        .iter()
        .any(|s| matches!(*s, 1 | 2 | 11 | 44 | 90 | 91 | 119 | 159 | 192 | 193 | 194))
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "world")]
    #[test]
    fn unequipped_player_retains_each_confirmed_cold_shift_until_removal() {
        use crate::wire::{Facts, Wire};
        use crate::world::ClientWorld;
        use d2r_render::equip::tint::player_state_shift_for_states;

        d2r_assets::gamefiles::require();
        let mut world = ClientWorld::new("Owner");
        world.player_id = Some(7);
        let facts = Facts { world: &world, now_ms: 0 };
        let mut wire = Wire::new();
        let items = super::LiveItems::new(None);
        for state in [1u16, 11, 44, 90] {
            for op in [0xA7, 0xA7, 0xA9] {
                let _ = wire.on_frame(&[op, 0, 7, 0, 0, 0, state as u8], &facts);
                let view = wire.publish();
                let states = |id| super::unit_states(&view.unit_states, id);
                let colours = super::worn_colours(&items, &|_| None, &states, [7, 8]);
                assert!(!colours.contains_key(&8));
                if op == 0xA9 {
                    assert!(states(7).is_empty());
                    assert!(!colours.contains_key(&7));
                } else {
                    assert_eq!(states(7), vec![u32::from(state)]);
                    let (_, item) = colours.get(&7).and_then(|list| list.first())
                        .unwrap_or_else(|| panic!("missing unequipped tint inputs for state {state}"));
                    assert_eq!(item.unit_states, states(7));
                    let shift = player_state_shift_for_states(&item.unit_states);
                    assert_eq!(shift, Some(108), "confirmed state {state}");
                }
            }
        }
    }

    #[test]
    fn other_player_states_come_from_the_unit_state_store() {
        let store = vec![((0u8, 7u32), vec![16u16, 31]), ((1, 7), vec![9]), ((0, 8), vec![])];
        assert_eq!(super::unit_states(&store, 7), vec![16, 31], "player 7");
        assert_eq!(super::unit_states(&store, 8), Vec::<u32>::new());
        assert_eq!(super::unit_states(&store, 9), Vec::<u32>::new(), "unknown unit");
        assert_eq!(super::active_states(|s| Some(s == 16)), vec![16]);
        // Naked OtherPlayer with Poison (2), Cold (11), or Fade (159) still carries full-body tint state.
        let items = super::LiveItems::new(None);
        let wc = super::worn_colours(&items, &|_| None, &|id| match id {
            7 => vec![159],
            8 => vec![2],
            9 => vec![11],
            _ => vec![],
        }, [7, 8, 9, 10]);
        assert_eq!(wc.get(&7).unwrap()[0].1.unit_states, vec![159]);
        assert_eq!(wc.get(&8).unwrap()[0].1.unit_states, vec![2]);
        assert_eq!(wc.get(&9).unwrap()[0].1.unit_states, vec![11]);
        assert!(!wc.contains_key(&10));
    }

    #[test]
    fn naked_player_retains_all_body_tint_states_including_warlock_sigils_and_red() {
        let items = super::LiveItems::new(None);
        for state in [1u32, 2, 11, 44, 90, 91, 119, 159, 192, 193, 194] {
            assert!(super::carries_body_state_tint(&[state]), "state {state} must carry body tint");
            let wc = super::worn_colours(&items, &|_| None, &|_| vec![state], [42]);
            let rows = wc.get(&42).unwrap_or_else(|| panic!("missing naked tint row for state {state}"));
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].0, "");
            assert_eq!(rows[0].1.unit_states, vec![state]);
        }
        for non_tint in [0u32, 16, 139, 140, 175, 176] {
            assert!(!super::carries_body_state_tint(&[non_tint]), "state {non_tint} must not trigger body tint");
            let wc = super::worn_colours(&items, &|_| None, &|_| vec![non_tint], [42]);
            assert!(!wc.contains_key(&42));
        }
    }

    #[test]
    fn weapon_swap_ethereal_socketed_and_broken_items_update_worn_colours() {
        use crate::live_items::tests::{F, ME, bits, code, equip, owned, stored};
        use d2_items::items::{
            BodyLoc, CompleteHeader, ItemAction, ItemFlags, ItemMode, ItemQuality, QualityData,
            QualityRow,
        };

        let mut items = super::LiveItems::new(None);
        items.set_player(ME);

        // Equip an ethereal unique sword in RightArm (4), normal socketed shield in LeftArm (5),
        // and a set wand in SwitchRightArm (11).
        let mut eth_sword = bits(F | ItemFlags::ETHEREAL, ItemMode::Equip, equip(BodyLoc::RightArm), code(b"7cr "));
        eth_sword.complete = Some(CompleteHeader {
            sockets_filled: 0,
            item_level: 85,
            quality: ItemQuality::Unique,
            inv_gfx: None,
            auto_affix: None,
        });
        eth_sword.quality_data = Some(QualityData::Unique(QualityRow::Row(261)));
        items.apply(&owned(ItemAction::Equip, 10, (0, ME), eth_sword));

        let mut shield = bits(F | ItemFlags::SOCKETED, ItemMode::Equip, equip(BodyLoc::LeftArm), code(b"uit "));
        shield.complete = Some(CompleteHeader {
            sockets_filled: 1,
            item_level: 85,
            quality: ItemQuality::Normal,
            inv_gfx: None,
            auto_affix: None,
        });
        items.apply(&owned(ItemAction::Equip, 11, (0, ME), shield));

        // Socket a Perfect Ruby (`gpr`) into shield (id 11).
        let gem = bits(F, ItemMode::Socketed, stored(0, 0, None), code(b"gpr "));
        items.apply(&owned(ItemAction::ItemInSocket, 12, (4, 11), gem));

        let mut swap_wand = bits(F, ItemMode::Equip, equip(BodyLoc::SwitchRightArm), code(b"9bw "));
        swap_wand.complete = Some(CompleteHeader {
            sockets_filled: 0,
            item_level: 70,
            quality: ItemQuality::Set,
            inv_gfx: None,
            auto_affix: None,
        });
        swap_wand.quality_data = Some(QualityData::Set(QualityRow::Row(105)));
        items.apply(&owned(ItemAction::Equip, 13, (0, ME), swap_wand));

        let wc = super::worn_colours(&items, &|_| None, &|_| vec![16], [ME]);
        let active = wc.get(&ME).expect("equipped items");
        assert_eq!(active.len(), 2, "inactive switch slot 11 must be excluded");
        assert_eq!(active[0].0, "rarm");
        assert_eq!(active[0].1.code, "7cr");
        assert!(active[0].1.ethereal);
        assert_eq!(active[0].1.quality, Some(7));
        assert_eq!(active[0].1.quality_row, Some(261));
        assert_eq!(active[0].1.unit_states, vec![16]);
        assert_eq!(active[1].0, "larm");
        assert_eq!(active[1].1.code, "uit");
        assert!(!active[1].1.ethereal);
        assert_eq!(active[1].1.first_socket.as_deref(), Some("gpr"));

        // Perform weapon swap (`W`): move `7cr` to SwitchRightArm (11), `uit` to SwitchLeftArm (12),
        // and `9bw` into active RightArm (4).
        let moved_sword = bits(F | ItemFlags::ETHEREAL, ItemMode::Equip, equip(BodyLoc::SwitchRightArm), code(b"7cr "));
        items.apply(&owned(ItemAction::WeaponSwitch, 10, (0, ME), moved_sword));
        let moved_shield = bits(F | ItemFlags::SOCKETED, ItemMode::Equip, equip(BodyLoc::SwitchLeftArm), code(b"uit "));
        items.apply(&owned(ItemAction::WeaponSwitch, 11, (0, ME), moved_shield));
        let mut active_wand = bits(F, ItemMode::Equip, equip(BodyLoc::RightArm), code(b"9bw "));
        active_wand.complete = Some(CompleteHeader {
            sockets_filled: 0,
            item_level: 70,
            quality: ItemQuality::Set,
            inv_gfx: None,
            auto_affix: None,
        });
        active_wand.quality_data = Some(QualityData::Set(QualityRow::Row(105)));
        items.apply(&owned(ItemAction::WeaponSwitch, 13, (0, ME), active_wand));

        let swapped = super::worn_colours(&items, &|_| None, &|_| vec![], [ME]);
        let after = swapped.get(&ME).expect("swapped active set");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].0, "rarm");
        assert_eq!(after[0].1.code, "9bw");
        assert!(!after[0].1.ethereal);
        assert_eq!(after[0].1.quality, Some(5));
        assert_eq!(after[0].1.quality_row, Some(105));

        // Broken (`ItemFlags::BROKEN`) equipped armor is suppressed from 3D colour inputs.
        let broken_helm = bits(F | ItemFlags::BROKEN, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "));
        items.apply(&owned(ItemAction::Equip, 14, (0, ME), broken_helm));
        let with_broken = super::worn_colours(&items, &|_| None, &|_| vec![], [ME]);
        assert!(
            !with_broken.get(&ME).unwrap().iter().any(|(loc, _)| loc == "head"),
            "broken helm must not contribute 3D colour inputs"
        );
    }
}

/// Unit id -> (body location, colour inputs), body location order.
pub type WornColours = BTreeMap<u32, Vec<(String, WornColour)>>;

/// The wire quality number of `q`.
pub fn quality_number(q: ItemQuality) -> Option<u8> {
    Some(match q {
        ItemQuality::Inferior => 1,
        ItemQuality::Normal => 2,
        ItemQuality::Superior => 3,
        ItemQuality::Magic => 4,
        ItemQuality::Set => 5,
        ItemQuality::Rare => 6,
        ItemQuality::Unique => 7,
        ItemQuality::Crafted => 8,
        ItemQuality::Tempered => 9,
        ItemQuality::Other(_) => return None,
    })
}

/// The colour inputs of one item (`head`: its complete header facts, when the price cache has them).
pub(crate) fn worn_colour(items: &LiveItems, item: &LiveItem, head: Option<HeaderFacts>) -> Option<WornColour> {
    let code = item.code.as_ref()?.as_str().to_string();
    let ethereal = item.flags.is_some_and(|f| f.has(d2_items::items::ItemFlags::ETHEREAL));
    let mut c = WornColour { code, quality: item.quality.and_then(quality_number), ethereal, ..Default::default() };
    if let WireRow::Row(r) = item.quality_row {
        c.quality_row = Some(u32::from(r));
    }
    match crate::item_affixes::level_affixes(item, head) {
        Ok(a) => {
            c.prefixes = a.prefixes.into_iter().map(u32::from).collect();
            c.suffixes = a.suffixes.into_iter().map(u32::from).collect();
            c.auto_affix = a.automagic.map(u32::from);
        }
        Err(gap) => c.gaps.push(format!("affixes: {gap:?}")),
    }
    c.first_socket = items.socketed(item.id).first().and_then(|s| Some(s.code.as_ref()?.as_str().to_string()));
    Some(c)
}

/// The worn colour inputs of the units `ids` (the local player and the other players; `states`: a unit's active
/// states, round 5).
pub fn worn_colours(
    items: &LiveItems,
    header: &dyn Fn(&LiveItem) -> Option<HeaderFacts>,
    states: &dyn Fn(u32) -> Vec<u32>,
    ids: impl IntoIterator<Item = u32>,
) -> WornColours {
    let mut out = WornColours::new();
    for id in ids {
        let unit_states = states(id);
        let holder = Holder::Unit { unit_type: 0, unit_id: id };
        let local_own = items.player_id() == Some(id);
        let mut worn: Vec<(u8, &'static str, WornColour)> = items
            .items()
            .filter(|i| {
                (i.holder == holder || (local_own && i.holder == Holder::Own))
                    && !matches!(i.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)
                    && !i.flags.is_some_and(|f| f.0 & (d2_items::items::ItemFlags::DELETED | d2_items::items::ItemFlags::NO_EQUIP) != 0)
                    && !(crate::live_items::broken_equip_on() && items.is_item_broken(i))
            })
            .filter_map(|i| match i.place {
                Place::Equipped(b) => {
                    let (_, loc) = WORN.iter().find(|(w, _)| *w == b)?;
                    Some((b, *loc, WornColour { unit_states: unit_states.clone(), ..worn_colour(items, i, header(i))? }))
                }
                _ => None,
            })
            .collect();
        worn.sort_by(|a, b| a.0.cmp(&b.0));
        if !worn.is_empty() {
            out.insert(id, worn.into_iter().map(|(_, l, c)| (l.to_string(), c)).collect());
        } else if carries_body_state_tint(&unit_states) {
            // Carry player state tints even when naked so full-body tint still applies.
            out.insert(id, vec![(String::new(), WornColour { unit_states, ..Default::default() })]);
        }
    }
    out
}
