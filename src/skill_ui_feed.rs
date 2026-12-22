//! The confirmed character inputs of the skill tooltips and the tree's granted counters, read from the
//! connected world for the presentation snapshot (`play::skills_view`, skillui HOOK).
//!
//! - Ranks: the skill list (0x94) and 0x21 updates (`LocalSkills`) give the hard ranks. Effective ranks: a current
//!   0x21 report, else the hard rank plus the bonus computed from the confirmed +skill stats
//!   (`crate::skill_ui_bonus`, presentation only; the server sends 0x21 only on a change).
//! - Mastery: fire / lightning / cold (`resistance_feed::elemental_skill_damage_percent`) and poison
//!   (`resistance_feed::poison_skill_damage_percent`) `passive_*_mastery` totals.
//! - Character stats: `resistance_feed::skill_desc_stats` for `stat('...'.accr/.base/.mod)` formulas.
//! - Level: base stat 12.

use crate::presentation::skill_desc::{DescRank, SkillDescInputs};
use crate::world::ClientWorld;

const LEVEL: u8 = 12;

pub fn skills_view_inputs(world: &ClientWorld) -> (Option<SkillDescInputs>, Vec<(u16, u16)>) {
    let levels = crate::skill_ui_bonus::levels(world);
    let [fire, ltng, cold] = world.resistance.elemental_skill_damage_percent(&world.hud.attributes, &world.items, world.hud.class);
    let pois = world.resistance.poison_skill_damage_percent(&world.hud.attributes, &world.items, world.hud.class);
    let mut inputs = SkillDescInputs::confirmed(
        &world.skills,
        [fire, ltng, cold, pois],
        world.hud.attributes.get(&u16::from(LEVEL)).copied(),
    )
    .map(|inputs| {
        inputs.with_stats(world.resistance.skill_desc_stats(
            &world.hud.attributes,
            &world.items,
            world.hud.class,
            &world.skills,
            [world.hud.life, world.hud.mana, world.hud.stamina],
        ))
    });
    if let Some(inputs) = inputs.as_mut() {
        for (&id, &level) in &levels.ranks {
            inputs.ranks.entry(id).or_insert(DescRank { hard: Some(0), effective: None }).effective = Some(level);
        }
    }
    (inputs, levels.ranks.into_iter().collect())
}
