//! The `PHASES` and `DETAIL` lines of perf-log.txt (fields: docs/perf-log.md).
use std::fmt::Write as _;

use d2r_render::world_frame::{PHASE_NAMES, WorldFrameDetail};

/// `head` is "<utc> +<uptime>ms", `of` names the frame's parent line (`spike` or `worst`).
pub(super) fn lines(head: &str, of: &str, act: u32, area: u32, dt_ms: f32, d: &WorldFrameDetail) -> [String; 2] {
    let ms = |us: u32| f64::from(us) / 1000.0;
    let at = format!("of={of} act={act} area={area} dt={dt_ms:.2}");

    let mut phases = format!("{head} PHASES {at}");
    for (name, us) in PHASE_NAMES.iter().zip(d.phase_us) {
        let _ = write!(phases, " {name}={:.2}", ms(us));
    }

    let mut line = format!("{head} DETAIL {at}");
    for (name, us) in [
        ("stage_terrain", d.stage_terrain_us),
        ("stage_models", d.stage_models_us),
        ("stage_hero", d.stage_hero_us),
        ("stage_camp", d.stage_camp_us),
        ("stage_monsters", d.stage_monsters_us),
    ] {
        let _ = write!(line, " {name}={:.2}", ms(us));
    }
    let _ = write!(line, " units={}", d.monsters);
    for (name, us) in [
        ("mon_pose", d.monster_pose_us),
        ("mon_bank", d.monster_bank_us),
        ("mon_cold", d.monster_cold_us),
        ("mon_fur", d.monster_fur_us),
        ("enc_models", d.enc_models_us),
        ("enc_shadow", d.enc_shadow_us),
        ("enc_units", d.enc_units_us),
        ("ptc_select", d.particle_select_us),
        ("ptc_update", d.particle_update_us),
        ("ptc_encode", d.particle_encode_us),
    ] {
        let _ = write!(line, " {name}={:.2}", ms(us));
    }
    let _ = write!(line, " ptc_wait={:.2}ms", d.particle_wait_us as f64 / 1000.0);
    for (name, us) in [
        ("gpu_shadow", d.gpu_shadow_us),
        ("gpu_standard", d.gpu_standard_us),
        ("gpu_particles", d.gpu_particles_us),
        ("gpu_ao", d.gpu_ao_us),
    ] {
        match us {
            Some(us) => {
                let _ = write!(line, " {name}={:.2}", ms(us));
            }
            None => {
                let _ = write!(line, " {name}=-");
            }
        }
    }
    let _ = write!(line, " spots={}", d.spot_lights);
    match d.max_tile_lights {
        Some(n) => {
            let _ = write!(line, " tile_lights_max={n}");
        }
        None => line.push_str(" tile_lights_max=-"),
    }
    [phases, line]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_line_formats_particle_wait_ms() {
        let detail = WorldFrameDetail {
            particle_select_us: 320,
            particle_update_us: 480,
            particle_encode_us: 150,
            particle_wait_us: 1_250,
            ..Default::default()
        };
        let [_phases, line] = lines("2026-01-01T00:00:00Z +100ms", "worst", 1, 1, 16.67, &detail);
        assert!(line.contains(" ptc_select=0.32 ptc_update=0.48 ptc_encode=0.15 ptc_wait=1.25ms "), "{line}");

        let [_phases, zero_line] = lines("2026-01-01T00:00:00Z +100ms", "spike", 1, 1, 55.0, &WorldFrameDetail::default());
        assert!(zero_line.contains(" ptc_wait=0.00ms "), "{zero_line}");
    }
}
