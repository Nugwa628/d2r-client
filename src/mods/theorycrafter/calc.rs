//! Theorycrafting numbers computed from installed tables: breakpoints, experience and monster life.

use serde_json::{Value, json};

use super::data::{Class, Data, Monster};
use crate::cast_sounds::{AnimData, AnimRecord};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Cast,
    HitRecovery,
    Block,
    Attack,
}

impl Speed {
    pub const ALL: [(Self, &'static str, &'static str); 4] = [
        (Self::Cast, "cast", "Faster Cast Rate"),
        (Self::HitRecovery, "recovery", "Faster Hit Recovery"),
        (Self::Block, "block", "Faster Block Rate"),
        (Self::Attack, "attack", "Increased Attack Speed"),
    ];

    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|s| s.0 == self).map_or("", |s| s.2)
    }
}

/// The effective part of a speed bonus: it approaches 120 and never reaches it.
fn effective(bonus: u32) -> i64 {
    let bonus = i64::from(bonus);
    120 * bonus / (120 + bonus)
}

/// Length of one animation in frames of 1/25 second.
fn frames(record: AnimRecord, rate: i64) -> u32 {
    let speed = (i64::from(record.anim_speed.max(1)) * rate.clamp(15, 175) / 100).max(1);
    let length = 256 * i64::from(record.frames_per_dir.max(1));
    ((length + speed - 1) / speed - 1).max(1) as u32
}

/// The lowest bonus for every distinct animation length.
pub fn steps(record: AnimRecord, base_rate: i64, top: u32) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for bonus in 0..=top {
        let now = frames(record, base_rate + effective(bonus));
        if out.last().is_none_or(|last| last.1 != now) {
            out.push((bonus, now));
        }
    }
    out
}

/// Breakpoints of a class. `weapon` is a weapon class token such as `1hs`, `weapon_speed` the base speed of the weapon.
pub fn breakpoints(anim: &AnimData, class: &Class, speed: Speed, weapon: &str, weapon_speed: i64) -> Option<Vec<(u32, u32)>> {
    let (mode, base_rate) = match speed {
        Speed::Cast => ("SC", 100),
        Speed::HitRecovery => ("GH", 50),
        Speed::Block => ("BL", 50),
        Speed::Attack => ("A1", 100 - weapon_speed),
    };
    Some(steps(anim.player_record(class.id, mode, weapon)?, base_rate, 300))
}

/// The step `bonus` reaches and the next one.
pub fn position(steps: &[(u32, u32)], bonus: u32) -> (Option<(u32, u32)>, Option<(u32, u32)>) {
    let next = steps.iter().position(|s| s.0 > bonus);
    (steps[..next.unwrap_or(steps.len())].last().copied(), next.map(|i| steps[i]))
}

pub fn experience(data: &Data, class: u8, level: u32) -> Option<Value> {
    let table = data.experience.get(usize::from(class))?;
    let at = |level: u32| level.checked_sub(1).and_then(|i| table.get(i as usize)).copied();
    let start = at(level)?;
    let next = at(level + 1);
    Some(json!({ "level": level, "total_at_level": start, "total_at_next": next, "needed_for_next": next.map(|n| n.saturating_sub(start)) }))
}

/// Life range of a monster. Table life is a percentage of the life its level has, unless the row says otherwise.
pub fn monster_life(data: &Data, monster: &Monster, difficulty: usize, level: Option<i64>, players: i64) -> Option<[i64; 2]> {
    let suffix = ["", "(N)", "(H)"].get(difficulty)?;
    let level = level.unwrap_or(monster.level[difficulty]);
    let stats = data.tables.get("monstats")?;
    let row = stats.records().into_iter().find(|r| stats.get(r, "Id").trim() == monster.key)?;
    let [min, max] = monster.life[difficulty];
    let base = if stats.int(row, "noRatio") != 0 {
        100
    } else {
        let table = data.tables.get("monlvl")?;
        let row = table.records().into_iter().find(|r| table.int(r, "Level") == level)?;
        table.int(row, &format!("HP{suffix}"))
    };
    // Every further player adds half of the life.
    let scaled = |percent: i64| base * percent / 100 * (players.clamp(1, 8) + 1) / 2;
    Some([scaled(min), scaled(max.max(min))])
}

pub const DIFFICULTIES: [&str; 3] = ["normal", "nightmare", "hell"];

pub fn difficulty(name: &str) -> Option<usize> {
    let name = name.trim().to_ascii_lowercase();
    DIFFICULTIES.iter().position(|d| *d == name || (!name.is_empty() && d.starts_with(&name)))
}

/// Seconds to kill with the given damage per second by element, after the monster's resistances.
pub fn time_to_kill(life: i64, resist: [i64; 6], dps: [f64; 6]) -> Option<f64> {
    let taken: f64 = dps.iter().zip(resist).map(|(d, r)| d * (100 - r.clamp(-100, 100)) as f64 / 100.0).sum();
    (taken > 0.0).then(|| life as f64 / taken)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(frames_per_dir: u32, anim_speed: u32) -> AnimRecord {
        AnimRecord { frames_per_dir, anim_speed, action_frame: None, sound_frame: None }
    }

    #[test]
    fn cast_steps_match_the_published_sorceress_table() {
        let expected = [(0, 13), (9, 12), (20, 11), (37, 10), (63, 9), (105, 8), (200, 7)];
        assert_eq!(steps(record(14, 256), 100, 300), expected);
        assert_eq!(position(&expected, 104), (Some((63, 9)), Some((105, 8))));
        assert_eq!(position(&expected, 250), (Some((200, 7)), None));
    }

    #[test]
    fn resistances_change_the_time_to_kill() {
        let dps = [0.0, 0.0, 100.0, 0.0, 0.0, 0.0];
        assert_eq!(time_to_kill(1000, [0; 6], dps), Some(10.0));
        assert_eq!(time_to_kill(1000, [0, 0, 50, 0, 0, 0], dps), Some(20.0));
        assert_eq!(time_to_kill(1000, [0, 0, 120, 0, 0, 0], dps), None);
    }
}
