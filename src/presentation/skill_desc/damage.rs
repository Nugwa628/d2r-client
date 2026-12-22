use super::classic;
use super::{DescLine, Eval, MissileRow, Unresolved, bonus_by_level, diminishing, shl_clamped};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DescDamageSpec {
    pub descdam: u8,
    pub ddam_calc: [Option<i64>; 2],
    pub phys_min: i64,
    pub phys_max: i64,
    pub elem_type: String,
    pub elem_min: i64,
    pub elem_max: i64,
    pub elem_len: i64,
    pub srcdam: i64,
    pub pet_damage: Vec<(String, i64, i64)>,
}

fn opt_text<'a>(eval: &'a Eval<'_>, key: &str) -> Result<&'a str, Unresolved> {
    if key.is_empty() {
        Ok("")
    } else {
        eval.t.text(key).ok_or_else(|| Unresolved::Missing(key.to_owned()))
    }
}

fn elem_label<'a>(eval: &'a Eval<'_>, etype: &str) -> &'a str {
    let (key, fallback) = match etype {
        "fire" | "burn" => ("StrSkill5", "Fire Damage: "),
        "cold" | "frze" => ("StrSkill6", "Cold Damage: "),
        "ltng" => ("StrSkill7", "Lightning Damage: "),
        "pois" => ("StrSkill8", "Poison Damage: "),
        "mag" => ("StrSkill39", "Magic Damage: "),
        _ => ("StrSkill4", "Damage: "),
    };
    classic::cut_prefix(eval.t.text(key).unwrap_or(fallback))
}

fn missile_phys_256(m: &MissileRow, level: i64, max: bool) -> i64 {
    if level <= 0 {
        return 0;
    }
    let (base, lev) = if max { (m.phys_max, &m.phys_max_lev) } else { (m.phys_min, &m.phys_min_lev) };
    shl_clamped(base + bonus_by_level(level, lev), m.elem.hit_shift)
}

fn poison_over_time_range(eval: &Eval<'_>, skill: usize, level: i64, len: i64) -> Result<(i64, i64), Unresolved> {
    let min_256 = eval.elemental(skill, level, false, true)?;
    let max_256 = eval.elemental(skill, level, true, true)?;
    Ok(((min_256 * len) >> 8, (max_256 * len) >> 8))
}

fn avg_elem_dps_range<'a>(
    eval: &'a Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
    streams: i64,
) -> Result<(i64, i64, &'a str), Unresolved> {
    let skill_etype = eval.t.skill_row(skill).elem.etype.as_str();
    let (min_256, max_256, etype) = if line.func == 22
        && let Ok(m) = eval.descmissile(skill, 0)
    {
        let m_min = eval.missile_elemental(m, skill, level, false, true)?;
        let m_max = eval.missile_elemental(m, skill, level, true, true)?;
        if m_min != 0 || m_max != 0 {
            let m_etype = eval.t.missile_row(m).elem.etype.as_str();
            (m_min, m_max, if m_etype.is_empty() { skill_etype } else { m_etype })
        } else {
            (
                eval.elemental(skill, level, false, true)?,
                eval.elemental(skill, level, true, true)?,
                skill_etype,
            )
        }
    } else {
        (
            eval.elemental(skill, level, false, true)?,
            eval.elemental(skill, level, true, true)?,
            skill_etype,
        )
    };
    Ok(((min_256 * 25 * streams) >> 8, (max_256 * 25 * streams) >> 8, etype))
}

pub(super) fn eval_missile_code(
    eval: &Eval<'_>,
    missile: usize,
    owner: usize,
    level: i64,
    code: &str,
) -> Result<i64, Unresolved> {
    let m = eval.t.missile_row(missile);
    Ok(match code {
        "sl12" => if level > 0 { m.params[0] + (level - 1) * m.params[1] } else { 0 },
        "sl34" => if level > 0 { m.params[2] + (level - 1) * m.params[3] } else { 0 },
        "sd12" => if level > 0 { diminishing(level, m.params[0], m.params[1]) } else { 0 },
        "sd34" => if level > 0 { diminishing(level, m.params[2], m.params[3]) } else { 0 },
        "damn" | "pnma" => missile_phys_256(m, level, false) >> 8,
        "damx" | "pxma" => missile_phys_256(m, level, true) >> 8,
        "dmns" | "pnms" => missile_phys_256(m, level, false),
        "dmxs" | "pxms" => missile_phys_256(m, level, true),
        "edmn" => eval.missile_elemental(missile, owner, level, false, false)? >> 8,
        "edmx" => eval.missile_elemental(missile, owner, level, true, false)? >> 8,
        "edns" => eval.missile_elemental(missile, owner, level, false, false)?,
        "edxs" => eval.missile_elemental(missile, owner, level, true, false)?,
        "enma" => eval.missile_elemental(missile, owner, level, false, true)? >> 8,
        "exma" => eval.missile_elemental(missile, owner, level, true, true)? >> 8,
        "enms" => eval.missile_elemental(missile, owner, level, false, true)?,
        "exms" => eval.missile_elemental(missile, owner, level, true, true)?,
        _ => return Err(Unresolved::Code(format!("miss.{code}"))),
    })
}

pub(super) fn line_physical_damage(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
) -> Result<Option<String>, Unresolved> {
    let mut lo = eval.physical(skill, level, false)? >> 8;
    let mut hi = eval.physical(skill, level, true)? >> 8;
    if line.calca.is_some() || line.calcb.is_some() {
        let ca = eval.formula(&line.calca, skill, level)?;
        let cb = eval.formula(&line.calcb, skill, level)?;
        lo = lo + lo * ca / 100 + cb;
        hi = hi + hi * ca / 100 + cb;
    }
    if lo == 0 && hi == 0 {
        return Ok(None);
    }
    let a = classic::cut_prefix(opt_text(eval, &line.texta)?);
    let b = classic::cut_prefix(opt_text(eval, &line.textb)?);
    let label = classic::cut_prefix(eval.t.text("StrSkill4").unwrap_or("Damage: "));
    Ok(Some(format!("{a}{b}{label}{}", classic::format_range(lo, hi, false, false))))
}

pub(super) fn line_elemental_damage(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
) -> Result<Option<String>, Unresolved> {
    let etype = eval.t.skill_row(skill).elem.etype.as_str();
    if etype.is_empty() {
        return Ok(None);
    }
    let lo = eval.elemental(skill, level, false, true)? >> 8;
    let hi = eval.elemental(skill, level, true, true)? >> 8;
    if lo == 0 && hi == 0 {
        return Ok(None);
    }
    let a = classic::cut_prefix(opt_text(eval, &line.texta)?);
    let b = classic::cut_prefix(opt_text(eval, &line.textb)?);
    let label = elem_label(eval, etype);
    Ok(Some(format!("{a}{b}{label}{}", classic::format_range(lo, hi, false, false))))
}

pub(super) fn line_elemental_length(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
) -> Result<Option<String>, Unresolved> {
    let (key, fallback) = match eval.t.skill_row(skill).elem.etype.as_str() {
        "cold" | "frze" => ("StrSkill13", "Cold Length: "),
        "pois" => ("StrSkill14", "Poison Length: "),
        _ => return Ok(None),
    };
    let len = eval.elem_len(skill, level)?;
    let Some(sec) = classic::format_seconds(eval.t, len) else {
        return Ok(None);
    };
    let a = classic::cut_prefix(opt_text(eval, &line.texta)?);
    let b = classic::cut_prefix(opt_text(eval, &line.textb)?);
    let label = classic::cut_prefix(eval.t.text(key).unwrap_or(fallback));
    Ok(Some(format!("{a}{b}{label}{sec}")))
}

pub(super) fn line_poison_over_time(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
) -> Result<Option<String>, Unresolved> {
    let etype = eval.t.skill_row(skill).elem.etype.as_str();
    if etype.is_empty() {
        return Ok(None);
    }
    let len = eval.elem_len(skill, level)?;
    let Some(sec) = classic::format_seconds(eval.t, len) else {
        return Ok(None);
    };
    let (lo, hi) = poison_over_time_range(eval, skill, level, len)?;
    if lo == 0 && hi == 0 {
        return Ok(None);
    }
    let a = classic::cut_prefix(opt_text(eval, &line.texta)?);
    let b = classic::cut_prefix(opt_text(eval, &line.textb)?);
    let label = elem_label(eval, etype);
    let over = eval
        .t
        .text("StrSkill63Patch")
        .or_else(|| eval.t.text("StrSkill63"))
        .map(classic::cut_prefix)
        .unwrap_or("over ");
    let sep = if over.starts_with(' ') { "" } else { " " };
    let range = classic::format_range(lo, hi, false, false);
    Ok(Some(format!("{a}{b}{label}{range}{sep}{over}{sec}")))
}

pub(super) fn line_avg_elem_dps(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
    streams: i64,
    prefix_average: bool,
) -> Result<Option<String>, Unresolved> {
    let (lo, hi, etype) = avg_elem_dps_range(eval, skill, level, line, streams)?;
    if lo == 0 && hi == 0 {
        return Ok(None);
    }
    let a = classic::cut_prefix(opt_text(eval, &line.texta)?);
    let b = classic::cut_prefix(opt_text(eval, &line.textb)?);
    let avg = if prefix_average {
        classic::cut_prefix(eval.t.text("StrSkill68").unwrap_or("Average "))
    } else {
        ""
    };
    let label = if etype.is_empty() {
        classic::cut_prefix(eval.t.text("StrSkill5").unwrap_or("Fire Damage: "))
    } else {
        elem_label(eval, etype)
    };
    let per_sec = classic::cut_suffix(eval.t.text("StrSkill34").unwrap_or(" per second"));
    Ok(Some(format!(
        "{a}{b}{avg}{label}{}{per_sec}",
        classic::format_range(lo, hi, false, false),
    )))
}

pub(super) fn line_missile_duration(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
    use_submissile: bool,
) -> Result<Option<String>, Unresolved> {
    let mut m = eval.descmissile(skill, 0)?;
    if use_submissile {
        m = eval
            .t
            .missile_row(m)
            .sub_missile1
            .ok_or_else(|| Unresolved::Missing("SubMissile1".into()))?;
    }
    let frames = eval.missile_range(m, skill, level)?;
    let Some(sec) = classic::format_seconds(eval.t, frames) else {
        return Ok(None);
    };
    let a = classic::cut_prefix(opt_text(eval, &line.texta)?);
    Ok(Some(format!("{a}{sec}")))
}

pub(super) fn line_skill_elem_damage(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
) -> Result<Option<String>, Unresolved> {
    let lo = eval.elemental(skill, level, false, true)? >> 8;
    let hi = eval.elemental(skill, level, true, true)? >> 8;
    if lo == 0 && hi == 0 {
        return Ok(None);
    }
    let a = classic::cut_prefix(opt_text(eval, &line.texta)?);
    let b = classic::cut_prefix(opt_text(eval, &line.textb)?);
    Ok(Some(format!("{b}{a}{}", classic::format_range(lo, hi, false, false))))
}

pub(super) fn line_missile_range_yards(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
) -> Result<Option<String>, Unresolved> {
    let m = eval.descmissile(skill, 0)?;
    let range = eval.missile_range(m, skill, level)?;
    let Some(yds) = classic::format_yards(eval.t, range, false) else {
        return Ok(None);
    };
    let a = if line.texta.is_empty() {
        classic::cut_prefix(eval.t.text("StrSkill18").unwrap_or("Radius: "))
    } else {
        classic::cut_prefix(opt_text(eval, &line.texta)?)
    };
    let b = classic::cut_prefix(opt_text(eval, &line.textb)?);
    Ok(Some(format!("{b}{a}{yds}")))
}

pub(super) fn line_fixed_skill_damage(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
) -> Result<Option<String>, Unresolved> {
    let a = classic::cut_prefix(opt_text(eval, &line.texta)?);
    let b = classic::cut_prefix(opt_text(eval, &line.textb)?);
    match line.func {
        17 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 && cb == 0 {
                return Ok(None);
            }
            let per_sec = classic::cut_suffix(eval.t.text("StrSkill34").unwrap_or(" per second"));
            Ok(Some(format!("{b}{a}{}{per_sec}", classic::format_range(ca, cb, false, false))))
        }
        48 => {
            let lo = eval.elemental(skill, level, false, true)? >> 8;
            let hi = eval.elemental(skill, level, true, true)? >> 8;
            if lo == 0 && hi == 0 {
                return Ok(None);
            }
            let etype = eval.t.skill_row(skill).elem.etype.as_str();
            let label = if etype.is_empty() {
                classic::cut_prefix(eval.t.text("StrSkill39").unwrap_or("Magic Damage: "))
            } else {
                elem_label(eval, etype)
            };
            Ok(Some(format!("{a}{b}{label}{}", classic::format_range(lo, hi, false, false))))
        }
        49 => {
            let (mut lo, mut hi) = (
                eval.physical(skill, level, false)? >> 8,
                eval.physical(skill, level, true)? >> 8,
            );
            if lo == 0 && hi == 0 && (line.calca.is_some() || line.calcb.is_some()) {
                lo = eval.formula(&line.calca, skill, level)?;
                hi = eval.formula(&line.calcb, skill, level)?;
            }
            if lo == 0 && hi == 0 {
                return Ok(None);
            }
            let sep = if a.is_empty() || a.ends_with(' ') { "" } else { " " };
            Ok(Some(format!("{a}{sep}{}", classic::format_range(lo, hi, true, true))))
        }
        50 => {
            let (lo, hi) = if let Ok(m) = eval.descmissile(skill, 0) {
                (
                    eval.missile_elemental(m, skill, level, false, true)? >> 8,
                    eval.missile_elemental(m, skill, level, true, true)? >> 8,
                )
            } else {
                (
                    eval.elemental(skill, level, false, true)? >> 8,
                    eval.elemental(skill, level, true, true)? >> 8,
                )
            };
            if lo == 0 && hi == 0 {
                return Ok(None);
            }
            Ok(Some(format!("{a}{}", classic::format_range(lo, hi, false, false))))
        }
        59 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 && cb == 0 {
                return Ok(None);
            }
            let per_sec = classic::cut_suffix(eval.t.text("StrSkill34").unwrap_or(" per second"));
            Ok(Some(format!("{a}{}{per_sec}", classic::format_range(ca, cb, false, false))))
        }
        62 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 && cb == 0 {
                return Ok(None);
            }
            Ok(Some(format!("{a}{b}{}", classic::format_range(ca, cb, false, false))))
        }
        other => Err(Unresolved::Code(format!("descline {other}"))),
    }
}

pub(super) fn desc_damage_eval(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
) -> Result<Option<DescDamageSpec>, Unresolved> {
    let Some(desc) = eval.t.desc_row(skill) else {
        return Ok(None);
    };
    if desc.descdam == 0 {
        return Ok(None);
    }
    if !(1..=28).contains(&desc.descdam) {
        return Err(Unresolved::Code(format!("descdam {}", desc.descdam)));
    }
    let row = eval.t.skill_row(skill);
    let ddam_calc = [
        eval.eval_opt(&desc.ddam_calc[0], skill, level)?,
        eval.eval_opt(&desc.ddam_calc[1], skill, level)?,
    ];
    let (mut phys_min, mut phys_max) = if row.kick {
        (0, 0)
    } else {
        (
            eval.physical(skill, level, false)? >> 8,
            eval.physical(skill, level, true)? >> 8,
        )
    };
    let mut elem_type = row.elem.etype.clone();
    let elem_len = if elem_type.is_empty() { 0 } else { eval.elem_len(skill, level)? };
    let (elem_min_256, elem_max_256) = if elem_type.is_empty() {
        (0, 0)
    } else {
        (
            eval.elemental(skill, level, false, true)?,
            eval.elemental(skill, level, true, true)?,
        )
    };
    let (mut elem_min, mut elem_max) = (elem_min_256 >> 8, elem_max_256 >> 8);
    match desc.descdam {
        1 | 7 | 17 | 18 | 19 | 20 => {
            let pct = ddam_calc[0].unwrap_or(0);
            let flat = ddam_calc[1].unwrap_or(0);
            if pct != 0 || flat != 0 {
                phys_min = phys_min + phys_min * pct / 100 + flat;
                phys_max = phys_max + phys_max * pct / 100 + flat;
            }
        }
        8 => {
            let mul = ddam_calc[0].filter(|&v| v != 0).unwrap_or(1);
            let div = ddam_calc[1].filter(|&v| v != 0).unwrap_or(1);
            elem_min = (elem_min_256 * 25 * mul / div) >> 8;
            elem_max = (elem_max_256 * 25 * mul / div) >> 8;
        }
        9 => {
            elem_min = (elem_min_256 * 25 * 3) >> 8;
            elem_max = (elem_max_256 * 25 * 3) >> 8;
        }
        25 => {
            if let Some(pct) = ddam_calc[1].filter(|&v| v != 0) {
                elem_min = (elem_min_256 * pct / 100) >> 8;
                elem_max = (elem_max_256 * pct / 100) >> 8;
            }
        }
        27 => {
            if let Ok(m) = eval.descmissile(skill, 0) {
                let mul = ddam_calc[0].filter(|&v| v != 0).unwrap_or(1);
                let div = ddam_calc[1].filter(|&v| v != 0).unwrap_or(1);
                let m_min = (eval.missile_elemental(m, skill, level, false, true)? * mul / div) >> 8;
                let m_max = (eval.missile_elemental(m, skill, level, true, true)? * mul / div) >> 8;
                elem_min += m_min;
                elem_max += m_max;
                if elem_type.is_empty() {
                    elem_type = eval.t.missile_row(m).elem.etype.clone();
                }
            }
        }
        28 => {
            if let Some(mul) = ddam_calc[0].filter(|&v| v != 0) {
                phys_min *= mul;
                phys_max *= mul;
                elem_min *= mul;
                elem_max *= mul;
            }
        }
        2..=6 | 10..=16 | 21..=24 | 26 => {}
        _ => unreachable!(),
    }
    let mut pet_damage = Vec::new();
    for p in &desc.p_dm {
        if !p.elem.is_empty() || p.min.is_some() || p.max.is_some() {
            let lo = eval.formula(&p.min, skill, level)?;
            let hi = eval.formula(&p.max, skill, level)?;
            pet_damage.push((p.elem.clone(), lo, hi));
        }
    }
    Ok(Some(DescDamageSpec {
        descdam: desc.descdam,
        ddam_calc,
        phys_min,
        phys_max,
        elem_type,
        elem_min,
        elem_max,
        elem_len,
        srcdam: row.srcdam,
        pet_damage,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::presentation::skill_desc::{SkillDescInputs, SkillDescTable, calc};
    use d2r_game::skills::Tsv;

    fn make_tsv(header: &[&str], rows: &[&[&str]]) -> Tsv {
        let mut text = header.join("\t");
        text.push('\n');
        for row in rows {
            text.push_str(&row.join("\t"));
            text.push('\n');
        }
        Tsv::parse(text.as_bytes())
    }

    fn base_strings() -> HashMap<String, String> {
        [
            ("StrSkill4", "Damage: %d-%d"),
            ("StrSkill5", "Fire Damage: %d-%d"),
            ("StrSkill6", "Cold Damage: %d-%d"),
            ("StrSkill7", "Lightning Damage: %d-%d"),
            ("StrSkill8", "Poison Damage: %d-%d"),
            ("StrSkill13", "Cold Length: %d seconds"),
            ("StrSkill14", "Poison Length: "),
            ("StrSkill15", " second"),
            ("StrSkill16", " seconds"),
            ("StrSkill18", "Radius: %d yards"),
            ("StrSkill20", "Duration: %d seconds"),
            ("StrSkill26", " yards"),
            ("StrSkill34", "Mana Cost: %d per second"),
            ("StrSkill36", " yard"),
            ("StrSkill39", "Magic Damage: %d-%d"),
            ("StrSkill63", "over %d seconds"),
            ("StrSkill63Patch", "over "),
            ("StrSkill68", "Average "),
            ("StrSkill82", "Fire Duration: %d seconds"),
            ("StrSkill83", "Fire Explosion Damage: %d-%d"),
            ("StrSkill91", "Holy Bolt Damage: %d-%d"),
            ("ItemStats1o", "Smite Damage:"),
            ("Charge1", "Charge 1 - "),
            ("Charge3", "Charge 3 - "),
            ("BoltLabel", "Lightning Bolt: "),
            ("PrefixA", "Bonus "),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
    }

    fn test_table() -> SkillDescTable {
        let skills = make_tsv(
            &[
                "*Id", "skill", "skilldesc", "HitShift", "MinDam", "MinLevDam1", "MaxDam", "MaxLevDam1",
                "EType", "EMin", "EMinLev1", "EMax", "EMaxLev1", "ELen", "ELevLen1", "SrcDam", "Kick",
                "Param1", "Param2",
            ],
            &[
                &["1", "slash", "slash_d", "8", "10", "2", "20", "4", "", "0", "0", "0", "0", "0", "0", "128", "0", "50", "10"],
                &["2", "ember", "ember_d", "8", "0", "0", "0", "0", "fire", "12", "3", "24", "5", "0", "0", "0", "0", "0", "0"],
                &["3", "frost", "frost_d", "8", "0", "0", "0", "0", "cold", "5", "1", "10", "2", "50", "25", "0", "0", "0", "0"],
                &["4", "venom_low_shift", "venom_d", "0", "0", "0", "0", "0", "pois", "2080", "0", "3520", "0", "50", "0", "0", "0", "0", "0"],
                &["5", "venom_high_shift", "venom_d", "7", "0", "0", "0", "0", "pois", "12", "0", "30", "0", "20", "0", "0", "0", "0", "0"],
                &["6", "flame_wall", "wall_d", "4", "0", "0", "0", "0", "fire", "15", "9", "20", "9", "0", "0", "0", "0", "0", "0"],
                &["7", "flame_beam", "beam_d", "3", "0", "0", "0", "0", "fire", "36", "0", "72", "0", "0", "0", "0", "0", "0", "0"],
                &["8", "meteor_burn", "meteor_d", "8", "0", "0", "0", "0", "fire", "80", "0", "100", "0", "0", "0", "0", "0", "0", "0"],
                &["9", "trail_skill", "trail_d", "4", "0", "0", "0", "0", "fire", "52", "0", "60", "0", "0", "0", "0", "0", "0", "0"],
                &["10", "magic_spin", "magic_d", "8", "0", "0", "0", "0", "mag", "12", "0", "16", "0", "0", "0", "0", "0", "0", "0"],
                &["11", "shield_bash", "shield_d", "8", "3", "2", "6", "3", "", "0", "0", "0", "0", "0", "0", "0", "0", "0", "0"],
                &["12", "sky_bolt", "sky_d", "8", "0", "0", "0", "0", "ltng", "150", "0", "200", "0", "0", "0", "0", "0", "0", "0"],
                &["13", "charge_claw", "claw_d", "8", "4", "0", "8", "0", "ltng", "1", "0", "80", "0", "0", "0", "128", "0", "0", "0"],
                &["14", "kick_move", "kick_d", "8", "0", "0", "0", "0", "", "0", "0", "0", "0", "0", "0", "0", "1", "0", "0"],
                &["15", "dot_combo", "dot_d", "8", "0", "0", "0", "0", "mag", "20", "0", "40", "0", "0", "0", "0", "0", "0", "0"],
                &["16", "aura_scale", "aura_d", "8", "0", "0", "0", "0", "fire", "10", "0", "20", "0", "0", "0", "0", "0", "0", "0"],
                &["17", "multi_hit", "multi_d", "8", "5", "0", "10", "0", "cold", "2", "0", "4", "0", "0", "0", "0", "0", "0", "0"],
                &["18", "zero_skill", "zero_d", "8", "0", "0", "0", "0", "", "0", "0", "0", "0", "0", "0", "0", "0", "0", "0"],
            ],
        );
        let desc = make_tsv(
            &[
                "skilldesc", "str name", "descdam", "ddam calc1", "ddam calc2", "descmissile1", "descmissile2",
                "p1dmelem", "p1dmmin", "p1dmmax", "p2dmelem", "p2dmmin", "p2dmmax", "p3dmelem", "p3dmmin", "p3dmmax",
            ],
            &[
                &["slash_d", "Slash", "7", "ln12", "5", "", "", "", "", "", "", "", "", "", "", ""],
                &["ember_d", "Ember", "5", "", "", "", "", "", "", "", "", "", "", "", "", ""],
                &["frost_d", "Frost", "5", "", "", "", "", "", "", "", "", "", "", "", "", ""],
                &["venom_d", "Venom", "5", "", "", "", "", "", "", "", "", "", "", "", "", ""],
                &["wall_d", "Wall", "9", "", "", "wall_m", "", "", "", "", "", "", "", "", "", ""],
                &["beam_d", "Beam", "8", "", "", "", "", "", "", "", "", "", "", "", "", ""],
                &["meteor_d", "Meteor", "5", "", "", "burn_m", "", "", "", "", "", "", "", "", "", ""],
                &["trail_d", "Trail", "5", "", "", "empty_m", "", "", "", "", "", "", "", "", "", ""],
                &["magic_d", "Magic", "12", "", "", "", "", "", "", "", "", "", "", "", "", ""],
                &["shield_d", "Shield", "10", "", "", "", "", "", "", "", "", "", "", "", "", ""],
                &["sky_d", "Sky", "5", "", "", "bolt_m", "", "", "", "", "", "", "", "", "", ""],
                &["claw_d", "Claw", "18", "", "", "bolt_m", "nova_m", "ltng", "enma", "exma", "ltng", "enma+m2en", "exma+m2ex", "", "", ""],
                &["kick_d", "Kick", "2", "", "", "", "", "", "", "", "", "", "", "", "", ""],
                &["dot_d", "Dot", "27", "25", "miss('dot_m'.par1)", "dot_m", "", "", "", "", "", "", "", "", "", ""],
                &["aura_d", "Aura", "25", "0", "150", "", "", "", "", "", "", "", "", "", "", ""],
                &["multi_d", "Multi", "28", "3", "", "", "", "", "", "", "", "", "", "", "", ""],
                &["zero_d", "Zero", "0", "", "", "", "", "", "", "", "", "", "", "", "", ""],
            ],
        );
        let missiles = make_tsv(
            &[
                "Missile", "Param1", "Param2", "Param3", "Param4", "Range", "LevRange", "SubMissile1", "HitShift",
                "MinDamage", "MinLevDam1", "MaxDamage", "MaxLevDam1",
                "EType", "EMin", "MinELev1", "EMax", "MaxELev1",
            ],
            &[
                &["wall_m", "10", "5", "20", "80", "7", "2", "wall_sub", "8", "4", "2", "8", "3", "", "0", "0", "0", "0"],
                &["wall_sub", "0", "0", "0", "0", "90", "0", "", "8", "0", "0", "0", "0", "fire", "0", "0", "0", "0"],
                &["burn_m", "0", "0", "0", "0", "75", "0", "", "3", "0", "0", "0", "0", "fire", "15", "0", "25", "0"],
                &["empty_m", "0", "0", "0", "0", "25", "0", "", "0", "0", "0", "0", "0", "", "0", "0", "0", "0"],
                &["bolt_m", "0", "0", "0", "0", "50", "0", "", "8", "0", "0", "0", "0", "mag", "40", "5", "50", "6"],
                &["nova_m", "0", "0", "0", "0", "13", "0", "", "8", "0", "0", "0", "0", "ltng", "10", "0", "30", "0"],
                &["dot_m", "12", "0", "0", "0", "50", "0", "", "8", "0", "0", "0", "0", "mag", "20", "0", "40", "0"],
                &["raw_phys_m", "0", "0", "0", "0", "10", "0", "", "0", "1792", "0", "2560", "0", "fire", "128", "0", "256", "0"],
            ],
        );
        SkillDescTable::parse(&skills, &desc, &missiles, base_strings())
    }

    fn inputs_with_mastery(fire: i32, ltng: i32, cold: i32, pois: i32) -> SkillDescInputs {
        SkillDescInputs { mastery: [Some(fire), Some(ltng), Some(cold), Some(pois)], ..Default::default() }
    }

    fn make_line(func: u8, texta: &str, textb: &str, calca: &str, calcb: &str) -> DescLine {
        DescLine {
            func,
            decimal_a: None,
            texta: texta.to_owned(),
            textb: textb.to_owned(),
            calca: calc::parse(calca),
            calcb: calc::parse(calcb),
        }
    }

    #[test]
    fn eval_missile_codes_cover_linear_diminishing_physical_and_elemental() {
        let table = test_table();
        let inputs = inputs_with_mastery(50, 0, 0, 0);
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        let wall_m = table.missile_index_by_name("wall_m").unwrap();
        let raw_m = table.missile_index_by_name("raw_phys_m").unwrap();
        let owner = table.skill_index_by_id(6).unwrap();

        assert_eq!(eval_missile_code(&eval, wall_m, owner, 3, "sl12").unwrap(), 20);
        assert_eq!(eval_missile_code(&eval, wall_m, owner, 3, "sl34").unwrap(), 180);
        assert_eq!(eval_missile_code(&eval, wall_m, owner, 3, "sd12").unwrap(), diminishing(3, 10, 5));
        assert_eq!(eval_missile_code(&eval, wall_m, owner, 3, "sd34").unwrap(), diminishing(3, 20, 80));
        assert_eq!(eval_missile_code(&eval, wall_m, owner, 3, "damn").unwrap(), 8);
        assert_eq!(eval_missile_code(&eval, wall_m, owner, 3, "pnma").unwrap(), 8);
        assert_eq!(eval_missile_code(&eval, wall_m, owner, 3, "damx").unwrap(), 14);
        assert_eq!(eval_missile_code(&eval, wall_m, owner, 3, "pxma").unwrap(), 14);

        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "damn").unwrap(), 7);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "damx").unwrap(), 10);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "edmn").unwrap(), 0);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "edmx").unwrap(), 1);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "edns").unwrap(), 128);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "edxs").unwrap(), 256);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "enma").unwrap(), 0);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "exma").unwrap(), 1);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "enms").unwrap(), 192);
        assert_eq!(eval_missile_code(&eval, raw_m, owner, 1, "exms").unwrap(), 384);
        assert_eq!(
            eval_missile_code(&eval, wall_m, owner, 1, "bogus"),
            Err(Unresolved::Code("miss.bogus".into())),
        );
    }

    #[test]
    fn physical_and_elemental_lines_format_and_skip_zero() {
        let table = test_table();
        let inputs = inputs_with_mastery(0, 0, 0, 0);
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        let slash = table.skill_index_by_id(1).unwrap();
        let ember = table.skill_index_by_id(2).unwrap();
        let zero = table.skill_index_by_id(18).unwrap();

        let phys = line_physical_damage(&eval, slash, 1, &make_line(9, "", "", "50", "5")).unwrap().unwrap();
        assert_eq!(phys, "Damage: 20-35");
        assert_eq!(line_physical_damage(&eval, zero, 1, &make_line(9, "", "", "", "")).unwrap(), None);

        let elem = line_elemental_damage(&eval, ember, 1, &make_line(10, "", "", "", "")).unwrap().unwrap();
        assert_eq!(elem, "Fire Damage: 12-24");
        assert_eq!(line_elemental_damage(&eval, zero, 1, &make_line(10, "", "", "", "")).unwrap(), None);
    }

    #[test]
    fn poison_over_time_uses_single_256_shift() {
        let table = test_table();
        let inputs = inputs_with_mastery(0, 0, 0, 0);
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        let low_shift = table.skill_index_by_id(4).unwrap();
        let high_shift = table.skill_index_by_id(5).unwrap();

        assert_eq!(poison_over_time_range(&eval, low_shift, 1, 50).unwrap(), (406, 687));
        assert_eq!(poison_over_time_range(&eval, high_shift, 1, 20).unwrap(), (120, 300));
        let low_line = line_poison_over_time(&eval, low_shift, 1, &make_line(14, "", "", "", "")).unwrap().unwrap();
        assert_eq!(low_line, "Poison Damage: 406-687 over 2 seconds");
        let high_line = line_poison_over_time(&eval, high_shift, 1, &make_line(14, "", "", "", "")).unwrap().unwrap();
        assert_eq!(high_line, "Poison Damage: 120-300 over 0.8 seconds");
    }

    #[test]
    fn avg_elem_dps_scales_streams_and_missile_fallback() {
        let table = test_table();
        let inputs = inputs_with_mastery(0, 0, 0, 0);
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        let wall = table.skill_index_by_id(6).unwrap();
        let beam = table.skill_index_by_id(7).unwrap();
        let meteor = table.skill_index_by_id(8).unwrap();
        let trail = table.skill_index_by_id(9).unwrap();

        assert_eq!(avg_elem_dps_range(&eval, wall, 1, &make_line(27, "", "", "", ""), 3).unwrap(), (70, 93, "fire"));
        assert_eq!(avg_elem_dps_range(&eval, beam, 1, &make_line(26, "", "", "", ""), 1).unwrap(), (28, 56, "fire"));
        assert_eq!(avg_elem_dps_range(&eval, meteor, 1, &make_line(22, "", "", "", ""), 3).unwrap(), (35, 58, "fire"));
        assert_eq!(avg_elem_dps_range(&eval, trail, 1, &make_line(22, "", "", "", ""), 3).unwrap(), (243, 281, "fire"));

        let wall_line = line_avg_elem_dps(&eval, wall, 1, &make_line(27, "", "", "", ""), 3, true).unwrap().unwrap();
        assert_eq!(wall_line, "Average Fire Damage: 70-93 per second");
        let beam_line = line_avg_elem_dps(&eval, beam, 1, &make_line(26, "", "", "", ""), 1, true).unwrap().unwrap();
        assert_eq!(beam_line, "Average Fire Damage: 28-56 per second");
        let plain_line = line_avg_elem_dps(&eval, trail, 1, &make_line(22, "", "", "", ""), 1, false).unwrap().unwrap();
        assert_eq!(plain_line, "Fire Damage: 81-93 per second");
    }

    #[test]
    fn missile_and_fixed_damage_lines_resolve_all_codes() {
        let table = test_table();
        let inputs = inputs_with_mastery(0, 0, 0, 0);
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        let wall = table.skill_index_by_id(6).unwrap();
        let meteor = table.skill_index_by_id(8).unwrap();
        let magic = table.skill_index_by_id(10).unwrap();
        let shield = table.skill_index_by_id(11).unwrap();
        let sky = table.skill_index_by_id(12).unwrap();
        let claw = table.skill_index_by_id(13).unwrap();

        let dur_direct = line_missile_duration(&eval, wall, 2, &make_line(23, "StrSkill82", "", "", ""), false).unwrap().unwrap();
        assert_eq!(dur_direct, "Fire Duration: 0.3 seconds");
        let dur_sub = line_missile_duration(&eval, wall, 1, &make_line(30, "StrSkill82", "", "", ""), true).unwrap().unwrap();
        assert_eq!(dur_sub, "Fire Duration: 3.6 seconds");
        assert_eq!(
            line_missile_duration(&eval, meteor, 1, &make_line(30, "StrSkill82", "", "", ""), true),
            Err(Unresolved::Missing("SubMissile1".into())),
        );
        let yds = line_missile_range_yards(&eval, wall, 2, &make_line(29, "", "", "", "")).unwrap().unwrap();
        assert_eq!(yds, "Radius: 6 yards");
        let s_elem_sky = line_skill_elem_damage(&eval, sky, 1, &make_line(24, "StrSkill91", "", "", "")).unwrap().unwrap();
        assert_eq!(s_elem_sky, "Holy Bolt Damage: 150-200");
        let s_elem_meteor = line_skill_elem_damage(&eval, meteor, 1, &make_line(24, "StrSkill83", "", "", "")).unwrap().unwrap();
        assert_eq!(s_elem_meteor, "Fire Explosion Damage: 80-100");
        assert_eq!(
            line_skill_elem_damage(&eval, meteor, 1, &make_line(24, "MissingKey", "", "", "")),
            Err(Unresolved::Missing("MissingKey".into())),
        );

        let f17 = line_fixed_skill_damage(&eval, claw, 1, &make_line(17, "BoltLabel", "Charge3", "10", "25")).unwrap().unwrap();
        assert_eq!(f17, "Charge 3 - Lightning Bolt: 10-25 per second");
        let f48 = line_fixed_skill_damage(&eval, magic, 1, &make_line(48, "", "", "", "")).unwrap().unwrap();
        assert_eq!(f48, "Magic Damage: 12-16");
        let f49 = line_fixed_skill_damage(&eval, shield, 1, &make_line(49, "ItemStats1o", "", "", "")).unwrap().unwrap();
        assert_eq!(f49, "Smite Damage: +3-6");
        let f50 = line_fixed_skill_damage(&eval, sky, 1, &make_line(50, "StrSkill91", "", "", "")).unwrap().unwrap();
        assert_eq!(f50, "Holy Bolt Damage: 40-50");
        let f59 = line_fixed_skill_damage(&eval, wall, 1, &make_line(59, "StrSkill5", "", "12", "30")).unwrap().unwrap();
        assert_eq!(f59, "Fire Damage: 12-30 per second");
        let f62 = line_fixed_skill_damage(&eval, claw, 1, &make_line(62, "Charge1", "BoltLabel", "m2en", "m2ex")).unwrap().unwrap();
        assert_eq!(f62, "Charge 1 - Lightning Bolt: 10-30");
    }

    #[test]
    fn desc_damage_eval_handles_modes_and_pet_damage() {
        let table = test_table();
        let inputs = inputs_with_mastery(0, 0, 0, 0);
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };

        assert_eq!(desc_damage_eval(&eval, table.skill_index_by_id(18).unwrap(), 1).unwrap(), None);

        let slash = desc_damage_eval(&eval, table.skill_index_by_id(1).unwrap(), 1).unwrap().unwrap();
        assert_eq!(slash.descdam, 7);
        assert_eq!(slash.ddam_calc, [Some(50), Some(5)]);
        assert_eq!((slash.phys_min, slash.phys_max), (20, 35));
        assert_eq!(slash.srcdam, 128);

        let beam = desc_damage_eval(&eval, table.skill_index_by_id(7).unwrap(), 1).unwrap().unwrap();
        assert_eq!((beam.descdam, beam.elem_min, beam.elem_max), (8, 28, 56));

        let wall = desc_damage_eval(&eval, table.skill_index_by_id(6).unwrap(), 1).unwrap().unwrap();
        assert_eq!((wall.descdam, wall.elem_min, wall.elem_max), (9, 70, 93));

        let claw = desc_damage_eval(&eval, table.skill_index_by_id(13).unwrap(), 1).unwrap().unwrap();
        assert_eq!(claw.descdam, 18);
        assert_eq!(
            claw.pet_damage,
            vec![("ltng".into(), 1, 80), ("ltng".into(), 11, 110)],
        );

        let kick = desc_damage_eval(&eval, table.skill_index_by_id(14).unwrap(), 1).unwrap().unwrap();
        assert_eq!((kick.descdam, kick.phys_min, kick.phys_max), (2, 0, 0));

        let dot = desc_damage_eval(&eval, table.skill_index_by_id(15).unwrap(), 1).unwrap().unwrap();
        assert_eq!(dot.descdam, 27);
        assert_eq!(dot.ddam_calc, [Some(25), Some(12)]);
        assert_eq!((dot.elem_min, dot.elem_max), (61, 123));

        let aura = desc_damage_eval(&eval, table.skill_index_by_id(16).unwrap(), 1).unwrap().unwrap();
        assert_eq!((aura.descdam, aura.elem_min, aura.elem_max), (25, 15, 30));

        let multi = desc_damage_eval(&eval, table.skill_index_by_id(17).unwrap(), 1).unwrap().unwrap();
        assert_eq!((multi.descdam, multi.phys_min, multi.phys_max, multi.elem_min, multi.elem_max), (28, 15, 30, 6, 12));
    }

    #[test]
    fn elemental_length_handles_cold_poison_and_other() {
        let table = test_table();
        let inputs = inputs_with_mastery(0, 0, 0, 0);
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        let frost = table.skill_index_by_id(3).unwrap();
        let ember = table.skill_index_by_id(2).unwrap();
        let venom = table.skill_index_by_id(4).unwrap();

        assert_eq!(line_elemental_length(&eval, ember, 1, &make_line(11, "", "", "", "")).unwrap(), None);
        let cold_line = line_elemental_length(&eval, frost, 1, &make_line(11, "", "", "", "")).unwrap().unwrap();
        assert_eq!(cold_line, "Cold Length: 2 seconds");
        let pois_line = line_elemental_length(&eval, venom, 1, &make_line(11, "", "", "", "")).unwrap().unwrap();
        assert_eq!(pois_line, "Poison Length: 2 seconds");
    }
}
