//! The running game as the tools and the editor describe it, from what the client shows.

use d2r_ui::inventory::Location;
use d2r_ui::item_stat_lines::StatValue;
use serde_json::{Map, Value, json};

use super::affixes;
use super::calc::{DIFFICULTIES, Speed, breakpoints, position};
use super::data::Data;
use super::describe::stat_texts;
use super::edits::{PAGE_CUBE, PAGE_INVENTORY, PAGE_STASH, Place, Seen, Target};
use crate::cast_sounds::AnimData;
use crate::presentation::{HoverField, HoverQuality, HoverStat, ItemView, Snapshot};

/// An item the hero carries or wears, as the server sent it.
#[derive(Clone, Debug)]
pub struct Item {
    pub place: Place,
    pub name: String,
    pub base: String,
    pub code: String,
    pub quality: &'static str,
    pub level: Option<u8>,
    pub ethereal: bool,
    pub identified: bool,
    pub sockets: Option<(u8, u8)>,
    pub defense: Option<i64>,
    pub durability: Option<(i64, i64)>,
    pub quantity: Option<i64>,
    /// Own stats and those of a runeword.
    pub stats: Vec<StatValue>,
    /// The server told the quality and all stats. Without that single values cannot be changed.
    pub complete: bool,
    pub set_bonuses: Vec<Vec<StatValue>>,
    pub usable: bool,
    /// The server's id of the item.
    pub id: u32,
    /// Its installed picture.
    pub art: Option<String>,
    /// The affixes by slot as a save orders them, when the server told them.
    pub affixes: Option<[Option<u32>; 6]>,
    /// What tells it from other items of its type.
    pub seen: Seen,
}

fn known<T: Clone>(field: &HoverField<T>) -> Option<T> {
    match field {
        HoverField::Value(v) => Some(v.clone()),
        _ => None,
    }
}

/// The same words as [`super::describe`] has for a saved item.
fn quality_word(quality: HoverQuality) -> Option<&'static str> {
    Some(match quality {
        HoverQuality::Inferior => "low quality",
        HoverQuality::Normal => "normal",
        HoverQuality::Superior => "superior",
        HoverQuality::Magic => "magic",
        HoverQuality::Set => "set",
        HoverQuality::Rare => "rare",
        HoverQuality::Unique => "unique",
        HoverQuality::Crafted => "crafted",
        _ => return None,
    })
}

fn values(stats: &[HoverStat]) -> Vec<StatValue> {
    stats.iter().map(|s| StatValue { id: s.id, param: s.param, value: s.value }).collect()
}

impl Item {
    pub fn of(view: &ItemView, page: u32) -> Option<Self> {
        let place = match view.location {
            Location::Bag { column, row } => Place::At { page, x: column.into(), y: row.into() },
            Location::Equipment(slot) => Place::Worn(slot.into()),
        };
        let h = &view.hover;
        // Unknown stats are not the same as none: a compact item has none, an unidentified one keeps them to itself.
        let lists = known(&h.stats);
        let complete = lists.as_ref().is_some_and(|l| l.complete);
        let quality = h.quality.and_then(quality_word);
        let affixes = h.affixes.map(|a| {
            let id = |i: u16| (i > 0).then_some(u32::from(i));
            std::array::from_fn(|i| id(if affixes::is_prefix(i) { a.prefixes[i / 2] } else { a.suffixes[i / 2] }))
        });
        let seen = Seen {
            quality,
            level: h.item_level,
            ethereal: h.ethereal,
            sockets: known(&h.sockets).map(|s| s.total),
            affixes,
            stats: lists.as_ref().filter(|_| complete).map(|l| Seen::comparable(values(&l.base).into_iter().chain(values(&l.runeword)))),
        };
        Some(Self {
            place,
            name: super::data::plain(&view.label),
            base: super::data::plain(h.base_name.as_deref().unwrap_or(&view.label)),
            code: h.base_code.clone()?,
            quality: quality.unwrap_or("normal"),
            level: h.item_level,
            ethereal: h.ethereal == Some(true),
            identified: h.identified != Some(false),
            sockets: known(&h.sockets).map(|s| (s.filled, s.total)),
            defense: h.armor_base_defense,
            durability: known(&h.durability).map(|d| (d.current, d.max)),
            quantity: known(&h.quantity).map(|q| q.current),
            stats: lists.as_ref().map(|l| values(&l.base).into_iter().chain(values(&l.runeword)).collect()).unwrap_or_default(),
            complete: complete && quality.is_some(),
            set_bonuses: lists.map(|l| l.sets.iter().map(|s| values(&s.1)).collect()).unwrap_or_default(),
            usable: view.usable,
            id: view.id,
            art: view.art.clone(),
            affixes,
            seen,
        })
    }

    /// Whether this is the same item, unchanged and at the same place.
    pub fn stayed(&self, now: &Self) -> bool {
        self.place == now.place && self.target().is(now)
    }

    pub fn target(&self) -> Target {
        Target { place: self.place, code: self.code.clone(), id: Some(self.id), seen: self.seen.clone(), lost: false }
    }
}

/// Everything known: what the hero and the mercenary wear and carry always, stash and cube while they are open.
pub fn items(s: &Snapshot) -> Vec<Item> {
    select(s, |_| true)
}

pub fn item(s: &Snapshot, id: u32) -> Option<Item> {
    select(s, |v| v.id == id).pop()
}

fn select(s: &Snapshot, wanted: impl Fn(&ItemView) -> bool) -> Vec<Item> {
    let mut out = Vec::new();
    let mut add = |views: &[ItemView], page| out.extend(views.iter().filter(|v| wanted(v)).filter_map(|v| Item::of(v, page)));
    if let Some(v) = &s.inventory {
        add(&v.items, PAGE_INVENTORY);
    }
    if let Some(v) = &s.stash {
        add(&v.items, PAGE_STASH);
    }
    if let Some(v) = &s.cube {
        add(&v.items, PAGE_CUBE);
    }
    add(&s.other_weapons, PAGE_INVENTORY);
    let at = |view: &ItemView, place| Item::of(view, PAGE_INVENTORY).map(|i| Item { place, ..i });
    if let Some(belt) = &s.belt {
        let slot = |view: &ItemView| belt.items.iter().find(|i| i.id == view.id).map(|i| Place::Belt(i.slot.into()));
        out.extend(belt.tips.iter().filter(|v| wanted(v)).filter_map(|v| at(v, slot(v)?)));
    }
    if let Some(hireling) = &s.hireling {
        out.extend(hireling.equipment.iter().filter(|v| wanted(v)).filter_map(|v| match v.location {
            Location::Equipment(slot) => at(v, Place::Mercenary(slot.into())),
            _ => None,
        }));
    }
    out.sort_by_key(|i| match i.place {
        Place::Worn(slot) => (0, slot, 0),
        Place::At { page, x, y } => (page, y, x),
        Place::Belt(slot) => (7, slot, 0),
        Place::Mercenary(slot) => (8, slot, 0),
        _ => (9, 0, 0),
    });
    out
}

/// The words of an item below its name.
pub fn lines(data: &Data, item: &Item) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(d) = item.defense {
        out.push(format!("Base defense: {d}"));
    }
    if let Some((now, max)) = item.durability {
        out.push(format!("Durability: {now} of {max}"));
    }
    if let Some(q) = item.quantity {
        out.push(format!("Quantity: {q}"));
    }
    out.extend(stat_texts(data, &item.stats));
    out.extend(item.set_bonuses.iter().flat_map(|b| stat_texts(data, b)).map(|l| format!("(set bonus) {l}")));
    if item.ethereal {
        out.push("Ethereal".into());
    }
    if let Some((filled, total)) = item.sockets {
        out.push(format!("Sockets: {filled} of {total} filled"));
    }
    if !item.identified {
        out.push("Unidentified".into());
    }
    out
}

pub fn item_json(data: &Data, item: &Item) -> Value {
    let mut out = json!({ "at": item.place.describe(), "name": item.name, "base": item.base, "quality": item.quality, "ilvl": item.level, "stats": lines(data, item) });
    if let Some(ids) = item.affixes {
        let side = |k: usize| (0..3).map(|j| affixes::affix(data, j * 2 + k, ids[j * 2 + k]?).map(|a| json!({ "id": a.id, "name": a.name }))).collect::<Vec<_>>();
        out["prefixes"] = side(0).into();
        out["suffixes"] = side(1).into();
    }
    out
}

fn total(s: &Snapshot, data: &Data, stat: &str) -> Option<i32> {
    let id = data.stat_id(stat)? as u16;
    s.stat_totals.iter().find(|t| t.0 == id).map(|t| t.1)
}

/// The weapon class token and base speed of a weapon.
pub fn weapon_class(data: &Data, code: &str) -> (String, i64) {
    let Some(table) = data.tables.get("weapons") else { return ("hth".into(), 0) };
    let row = table.records().into_iter().find(|r| table.get(r, "code").trim() == code);
    row.map_or(("hth".into(), 0), |r| (table.get(r, "wclass").trim().to_string(), table.int(r, "speed")))
}

/// Speed bonuses with the frames they give.
pub fn speeds(data: &Data, s: &Snapshot) -> Vec<(Speed, u32, Option<u32>, Option<(u32, u32)>)> {
    let Some(class) = s.hud.class.and_then(|c| data.classes.get(usize::from(c))) else { return Vec::new() };
    let Some(anim) = AnimData::installed() else { return Vec::new() };
    let weapon = items(s).into_iter().find(|i| i.place == Place::Worn(4) && data.item_is(&i.code, "weap"));
    let (token, speed) = weapon.map_or(("hth".into(), 0), |w| weapon_class(data, &w.code));
    [
        (Speed::Cast, "item_fastercastrate"),
        (Speed::HitRecovery, "item_fastergethitrate"),
        (Speed::Block, "item_fasterblockrate"),
        (Speed::Attack, "item_fasterattackrate"),
    ]
    .into_iter()
    .filter_map(|(kind, stat)| {
        let bonus = total(s, data, stat).unwrap_or(0).max(0) as u32;
        let steps = breakpoints(anim, class, kind, &token, speed)?;
        let (now, next) = position(&steps, bonus);
        Some((kind, bonus, now.map(|n| n.1), next))
    })
    .collect()
}

/// Resistances by element after the difficulty's penalty, without the cap.
pub fn resistances(s: &Snapshot) -> [Option<i32>; 4] {
    s.resistance_totals.map(|r| r.resist)
}

pub fn status(data: &Data, s: &Snapshot) -> Value {
    let hud = &s.hud;
    let attribute = |id: u16| hud.attributes.get(&id).copied();
    let class = hud.class.and_then(|c| data.classes.get(usize::from(c)));
    let skill = |id: Option<u16>| id.and_then(|id| data.skills.get(&u32::from(id))).map(|s| s.name.clone());
    let area = s.hero_level.or(s.world_level).and_then(|l| data.levels.iter().find(|x| x.id == u32::from(l)));
    let resist: Map<_, _> = ["fire", "cold", "lightning", "poison"].into_iter().zip(resistances(s)).filter_map(|(n, r)| Some((n.to_string(), json!(r?)))).collect();
    let skills: Map<_, _> = s.skills.iter().flat_map(|k| &k.ranks).filter(|r| r.1 > 0)
        .filter_map(|(id, rank)| Some((data.skills.get(&u32::from(*id))?.name.clone(), json!(rank)))).collect();
    json!({
        "name": hud.character_name, "class": class.map(|c| &c.name), "level": attribute(12),
        "strength": attribute(0), "energy": attribute(1), "dexterity": attribute(2), "vitality": attribute(3),
        "stat_points": attribute(4), "skill_points": attribute(5),
        "life": [hud.life, s.vital_maxima[0].or(hud.max_life)], "mana": [hud.mana, s.vital_maxima[1].or(hud.max_mana)],
        "resistances_before_cap": resist, "defense": s.defense_total,
        "left_skill": { "name": skill(hud.left_skill), "damage": s.attack_damages[0], "attack_rating": s.attack_ratings[0] },
        "right_skill": { "name": skill(hud.right_skill), "damage": s.attack_damages[1], "attack_rating": s.attack_ratings[1] },
        "magic_find": total(s, data, "item_magicbonus"),
        "speeds": speeds(data, s).into_iter().map(|(k, bonus, frames, next)| json!({ "bonus_name": k.label(), "bonus": bonus, "frames": frames, "next_step": next.map(|(bonus, frames)| json!({ "bonus": bonus, "frames": frames })) })).collect::<Vec<_>>(),
        "skill_ranks": skills, "gold": s.gold, "area": area.map(|l| &l.name), "in_town": s.hero_town,
        "difficulty": s.difficulty.and_then(|d| DIFFICULTIES.get(d)),
    })
}

pub fn monsters(s: &Snapshot) -> Value {
    let units = s.world_pointer.iter().flat_map(|p| &p.units);
    let alive = units.filter(|u| !u.corpse && !u.allied_pet && !u.pet && !u.interact);
    let list: Vec<_> = alive.filter_map(|u| u.title.as_ref()).map(|t| json!({ "name": t.name, "life_percent": (t.life * 100.0).round(), "kind": t.descriptor })).collect();
    json!({ "count": list.len(), "monsters": list.into_iter().take(40).collect::<Vec<_>>() })
}
