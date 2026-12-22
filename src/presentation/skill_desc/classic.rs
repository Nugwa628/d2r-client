use super::damage;
use super::{
    Arg, DescLine, Eval, LineOutcome, SkillDescTable, Tint, TipKind, TipLine, Unresolved, fill,
    number, parse_conversion, ratio, shl_clamped,
};

pub(super) fn line_outcome(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
    kind: TipKind,
    tint: Tint,
) -> LineOutcome {
    match line.func {
        9 => return from_damage(damage::line_physical_damage(eval, skill, level, line), tint),
        10 => return from_damage(damage::line_elemental_damage(eval, skill, level, line), tint),
        11 => return from_damage(damage::line_elemental_length(eval, skill, level, line), tint),
        14 => return from_damage(damage::line_poison_over_time(eval, skill, level, line), tint),
        17 | 48 | 49 | 50 | 59 | 62 => {
            return from_damage(damage::line_fixed_skill_damage(eval, skill, level, line), tint);
        }
        22 => return from_damage(damage::line_avg_elem_dps(eval, skill, level, line, 3, true), tint),
        23 => return from_damage(damage::line_missile_duration(eval, skill, level, line, false), tint),
        24 => return from_damage(damage::line_skill_elem_damage(eval, skill, level, line), tint),
        26 => return from_damage(damage::line_avg_elem_dps(eval, skill, level, line, 1, true), tint),
        27 => return from_damage(damage::line_avg_elem_dps(eval, skill, level, line, 3, true), tint),
        29 => return from_damage(damage::line_missile_range_yards(eval, skill, level, line), tint),
        30 => return from_damage(damage::line_missile_duration(eval, skill, level, line, true), tint),
        13 | 34 | 39 | 45 => return LineOutcome::Unresolved,
        _ => {}
    }

    match eval_line(eval, skill, level, line, kind, tint) {
        Ok(outcome) => outcome,
        Err(_) => LineOutcome::Unresolved,
    }
}

#[cfg(test)]
pub(super) fn diagnose_line(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
    kind: TipKind,
    tint: Tint,
) -> Option<String> {
    let dmg_err = |res: Result<Option<String>, Unresolved>| res.err().map(|e| format!("{e:?}"));
    match line.func {
        9 => return dmg_err(damage::line_physical_damage(eval, skill, level, line)),
        10 => return dmg_err(damage::line_elemental_damage(eval, skill, level, line)),
        11 => return dmg_err(damage::line_elemental_length(eval, skill, level, line)),
        14 => return dmg_err(damage::line_poison_over_time(eval, skill, level, line)),
        17 | 48 | 49 | 50 | 59 | 62 => return dmg_err(damage::line_fixed_skill_damage(eval, skill, level, line)),
        22 => return dmg_err(damage::line_avg_elem_dps(eval, skill, level, line, 3, true)),
        23 => return dmg_err(damage::line_missile_duration(eval, skill, level, line, false)),
        24 => return dmg_err(damage::line_skill_elem_damage(eval, skill, level, line)),
        26 => return dmg_err(damage::line_avg_elem_dps(eval, skill, level, line, 1, true)),
        27 => return dmg_err(damage::line_avg_elem_dps(eval, skill, level, line, 3, true)),
        29 => return dmg_err(damage::line_missile_range_yards(eval, skill, level, line)),
        30 => return dmg_err(damage::line_missile_duration(eval, skill, level, line, true)),
        13 | 34 | 39 | 45 => return Some(format!("unsupported monster-table func {}", line.func)),
        _ => {}
    }
    match eval_line(eval, skill, level, line, kind, tint) {
        Ok(LineOutcome::Unresolved) => Some(format!("unsupported func {}", line.func)),
        Ok(_) => None,
        Err(e) => Some(format!("{e:?}")),
    }
}

fn from_damage(res: Result<Option<String>, Unresolved>, tint: Tint) -> LineOutcome {
    match res {
        Ok(Some(text)) => LineOutcome::Shown(TipLine { text, tint }),
        Ok(None) => LineOutcome::Hidden,
        Err(_) => LineOutcome::Unresolved,
    }
}

fn eval_line(
    eval: &Eval<'_>,
    skill: usize,
    level: i64,
    line: &DescLine,
    kind: TipKind,
    tint: Tint,
) -> Result<LineOutcome, Unresolved> {
    let opt_text = |key: &str| -> Result<&str, Unresolved> {
        if key.is_empty() {
            Ok("")
        } else {
            eval.t.text(key).ok_or_else(|| Unresolved::Missing(key.to_owned()))
        }
    };
    let shown = |text: String| Ok(LineOutcome::Shown(TipLine { text, tint }));

    match line.func {
        1 => {
            let row = eval.t.skill_row(skill);
            if row.mana == 0 && row.lvlmana == 0 && row.minmana == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let cost = eval.mana_cost_256(skill, level);
            if cost <= 0 {
                return Ok(LineOutcome::Hidden);
            }
            let label_key = if !line.texta.is_empty() {
                line.texta.as_str()
            } else if let Some(desc) = eval.t.desc_row(skill)
                && !desc.str_mana.is_empty()
            {
                desc.str_mana.as_str()
            } else {
                "StrSkill3"
            };
            let label = eval
                .t
                .text(label_key)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Unresolved::Missing(label_key.to_owned()))?;
            let fractional = row.manashift != 8
                && (0..64).contains(&row.manashift)
                && shl_clamped(row.lvlmana, row.manashift) <= 256
                && cost <= 0x1900;
            let num = if fractional {
                let whole = cost >> 8;
                let frac = ((cost & 0xff) * 10) >> 8;
                if frac != 0 { format!("{whole}.{frac}") } else { format!("{whole}") }
            } else {
                format!("{}", cost >> 8)
            };
            let text = if has_format_spec(label) {
                fill(label, &[Arg::Decimal(&num)])
            } else {
                format!("{label}{num}")
            };
            shown(text)
        }
        2 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_suffix(opt_text(&line.textb)?);
            shown(format!("{a}{}{b}", signed(ca)))
        }
        3 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_suffix(opt_text(&line.textb)?);
            shown(format!("{a}{ca}{b}"))
        }
        4 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            shown(format!("{a}{}", signed(ca)))
        }
        5 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            shown(format!("{a}{ca}"))
        }
        6 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_suffix(opt_text(&line.texta)?);
            shown(format!("{}{a}", signed(ca)))
        }
        7 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_suffix(opt_text(&line.texta)?);
            shown(format!("{ca}{a}"))
        }
        8 => {
            let v = eval.to_hit(skill, level)?;
            if v == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_prefix(opt_text(&line.textb)?);
            let label = cut_prefix(eval.t.text("StrSkill10").unwrap_or("To Attack Rating: "));
            let pct = cut_suffix(eval.t.text("StrSkill23").unwrap_or(" percent"));
            shown(format!("{a}{b}{label}{}{pct}", signed(v)))
        }
        12 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let Some(sec) = format_seconds(eval.t, ca) else {
                return Ok(LineOutcome::Hidden);
            };
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_prefix(opt_text(&line.textb)?);
            shown(format!("{b}{a}{sec}"))
        }
        16 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            let pa = seconds_parts(ca);
            let pb = seconds_parts(cb);
            if pa.is_none() && pb.is_none() {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let lo = pa.as_ref().map_or("0", |(_, _, s)| s.as_str());
            let hi = pb.as_ref().map_or("0", |(_, _, s)| s.as_str());
            if lo == hi {
                let sec = format_seconds(eval.t, ca)
                    .or_else(|| format_seconds(eval.t, cb))
                    .ok_or_else(|| Unresolved::Missing("seconds".into()))?;
                shown(format!("{a}{sec}"))
            } else {
                let unit = cut_suffix(eval.t.text("StrSkill16").unwrap_or(" seconds"));
                shown(format!("{a}{lo}-{hi}{unit}"))
            }
        }
        19 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let Some(yds) = format_yards(eval.t, ca, false) else {
                return Ok(LineOutcome::Hidden);
            };
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_prefix(opt_text(&line.textb)?);
            shown(format!("{b}{a}{yds}"))
        }
        25 => {
            if line.texta.is_empty() {
                return Ok(LineOutcome::Hidden);
            }
            let a = opt_text(&line.texta)?;
            if a.is_empty() {
                return Ok(LineOutcome::Hidden);
            }
            shown(a.to_owned())
        }
        28 => {
            let label = cut_prefix(eval.t.text("StrSkill18").unwrap_or("Radius: "));
            let unit = cut_suffix(eval.t.text("StrSkill36").unwrap_or(" yard"));
            shown(format!("{label}1{unit}"))
        }
        31 => {
            let a = opt_text(&line.texta)?;
            let b = opt_text(&line.textb)?;
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = if line.calcb.is_some() {
                eval.formula(&line.calcb, skill, level)?
            } else {
                25
            };
            let v = ratio(ca, cb);
            let selected = if v == 1.0 || b.is_empty() { a } else { b };
            if has_format_spec(selected) {
                if ca == 0 {
                    return Ok(LineOutcome::Hidden);
                }
                return shown(fill(selected, &[Arg::Num(v)]));
            }
            if has_format_spec(a) || has_format_spec(b) {
                if ca == 0 {
                    return Ok(LineOutcome::Hidden);
                }
                let num = if line.calcb.is_some() && cb != 25 {
                    number(v, false)
                } else {
                    match format_seconds(eval.t, ca) {
                        Some(sec) => sec,
                        None => return Ok(LineOutcome::Hidden),
                    }
                };
                return shown(format!("{selected}{num}"));
            }
            let Some(sec) = format_seconds(eval.t, ca) else {
                return Ok(LineOutcome::Hidden);
            };
            shown(format!("{b}{a}{sec}"))
        }
        32 | 70 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_prefix(opt_text(&line.textb)?);
            shown(format!("{a}{b}{}", signed(ca)))
        }
        33 => {
            if level <= 1 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_prefix(opt_text(&line.textb)?);
            if a.is_empty() && b.is_empty() {
                return Ok(LineOutcome::Hidden);
            }
            shown(format!("{a}{b}"))
        }
        35 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 && cb == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let range = format_range(ca, cb, false, false);
            let text = if a.is_empty() {
                range
            } else if a.ends_with(": ") {
                format!("{a}{range}")
            } else if a.ends_with(':') {
                format!("{a} {range}")
            } else {
                format!("{a}: {range}")
            };
            shown(text)
        }
        36 => {
            let ca = eval.expr(
                line.calca.as_ref().ok_or_else(|| Unresolved::Missing("calca".into()))?,
                skill,
                level,
            )?;
            let cb = match &line.calcb {
                Some(e) => eval.expr(e, skill, level)?,
                None => 1,
            };
            let v = ratio(ca, cb);
            let key = if v == 1.0 || line.textb.is_empty() { &line.texta } else { &line.textb };
            let tmpl = eval
                .t
                .text(key)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Unresolved::Missing(key.clone()))?;
            let text = if has_format_spec(tmpl) {
                fill(tmpl, &[Arg::Num(v)])
            } else {
                format!("{}{tmpl}", number(v, false))
            };
            shown(text)
        }
        37 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let Some(yds) = format_yards(eval.t, ca, true) else {
                return Ok(LineOutcome::Hidden);
            };
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_prefix(opt_text(&line.textb)?);
            shown(format!("{b}{a}{yds}"))
        }
        38 | 52 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 && cb == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_suffix(opt_text(&line.textb)?);
            shown(format!("{a}{}{b}", format_range(ca, cb, line.func == 52, false)))
        }
        41 => {
            if !line.texta.is_empty()
                && let Some(tmpl) = eval.t.text(&line.texta).filter(|s| has_format_spec(s))
            {
                let ca = eval.expr(
                    line.calca.as_ref().ok_or_else(|| Unresolved::Missing("calca".into()))?,
                    skill,
                    level,
                )?;
                let cb = eval.formula(&line.calcb, skill, level)?;
                return shown(fill(tmpl, &[Arg::Num(ca as f64), Arg::Num(cb as f64)]));
            }
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 && cb == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let label = if line.texta.is_empty() {
                cut_prefix(eval.t.text("StrSkill5").unwrap_or("Fire Damage: "))
            } else {
                cut_prefix(opt_text(&line.texta)?)
            };
            shown(format!("{label}{}", format_range(ca, cb, false, false)))
        }
        42 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 && cb == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_suffix(opt_text(&line.textb)?);
            let val = if ca == 0 && cb < 0 {
                format!("-0.{}", cb.unsigned_abs())
            } else {
                format!("{}.{}", signed(ca), cb.unsigned_abs())
            };
            let sep = if b.is_empty() || b.starts_with(' ') { "" } else { " " };
            let text = if a.is_empty() {
                format!("{val}{sep}{b}")
            } else {
                format!("{a}: {val}{sep}{b}")
            };
            shown(text)
        }
        47 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 && cb == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            shown(format!("{a}{}", format_range(ca, cb, false, false)))
        }
        51 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = opt_text(&line.texta)?;
            let text = if has_format_spec(a) {
                fill(a, &[Arg::Num(ca as f64)])
            } else {
                format!("{ca}{a}")
            };
            shown(text)
        }
        53..=56 => {
            let TipKind::Item { quantity: Some(q), .. } = kind else {
                return Ok(LineOutcome::Hidden);
            };
            if !line.texta.is_empty()
                && let Some(tmpl) = eval.t.text(&line.texta).filter(|s| has_format_spec(s))
            {
                return shown(fill(tmpl, &[Arg::Num(f64::from(q))]));
            }
            if let Some(tmpl) = eval.t.text("scrollbooktext").filter(|s| has_format_spec(s)) {
                return shown(fill(tmpl, &[Arg::Num(f64::from(q))]));
            }
            let label = eval
                .t
                .text("ItemStats1i")
                .map(cut_prefix)
                .filter(|s| !s.is_empty())
                .unwrap_or("Quantity: ");
            shown(format!("{label}{q}"))
        }
        57 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let Some(sec) = format_seconds(eval.t, ca) else {
                return Ok(LineOutcome::Hidden);
            };
            let a = cut_prefix(opt_text(&line.texta)?);
            shown(format!("{a}{sec}"))
        }
        61 => {
            // `ca` is fixed-point 256ths (usmc) and `cb` scales the fractional remainder (e.g. 10 for tenths).
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca <= 0 {
                return Ok(LineOutcome::Hidden);
            }
            let cb = eval.formula(&line.calcb, skill, level)?;
            let whole = ca >> 8;
            let frac = if cb > 1 { ((ca & 0xff) * cb) >> 8 } else { 0 };
            let num = if frac != 0 { format!("{whole}.{frac}") } else { format!("{whole}") };
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_suffix(opt_text(&line.textb)?);
            shown(format!("{a}{num}{b}"))
        }
        63 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_suffix(opt_text(&line.textb)?);
            let sep = if b.is_empty() || b.starts_with(' ') { "" } else { " " };
            let text = if a.is_empty() {
                format!("{}%{sep}{b}", signed(ca))
            } else {
                format!("{a}: {}%{sep}{b}", signed(ca))
            };
            shown(text)
        }
        65 => {
            if line.texta.is_empty() || line.textb.is_empty() {
                return Ok(LineOutcome::Hidden);
            }
            let a = opt_text(&line.texta)?;
            let b = opt_text(&line.textb)?;
            if a.is_empty() || b.is_empty() {
                return Ok(LineOutcome::Hidden);
            }
            shown(format!("{a}: {b}"))
        }
        66 => {
            if line.texta.is_empty() {
                return Ok(LineOutcome::Hidden);
            }
            let a = opt_text(&line.texta)?;
            if a.is_empty() {
                return Ok(LineOutcome::Hidden);
            }
            let ca = eval.formula(&line.calca, skill, level)?;
            shown(fill(a, &[Arg::Num(ca as f64)]))
        }
        67 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = cut_suffix(opt_text(&line.textb)?);
            let sep = if b.is_empty() || b.starts_with(' ') { "" } else { " " };
            let text = if a.is_empty() {
                format!("{}{sep}{b}", signed(ca))
            } else {
                format!("{a}: {}{sep}{b}", signed(ca))
            };
            shown(text)
        }
        68 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_suffix(opt_text(&line.texta)?);
            let b = cut_suffix(opt_text(&line.textb)?);
            shown(format!("{ca}{a}{b}"))
        }
        71 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            if ca == 0 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_prefix(opt_text(&line.texta)?);
            let b = opt_text(&line.textb)?;
            let filled = fill(b, &[Arg::Num(ca as f64)]);
            let text = if a.is_empty() { filled } else { format!("{a}: {filled}") };
            shown(text)
        }
        72 | 73 => {
            let ca = eval.formula(&line.calca, skill, level)?;
            let cb = eval.formula(&line.calcb, skill, level)?;
            if ca == 0 || cb < 1 {
                return Ok(LineOutcome::Hidden);
            }
            let a = cut_suffix(opt_text(&line.texta)?);
            let sep = if a.is_empty() || a.starts_with(' ') { "" } else { " " };
            let text = if a.is_empty() { format!("{ca}/{cb}") } else { format!("{ca}/{cb}{sep}{a}") };
            shown(text)
        }
        _ => Ok(LineOutcome::Unresolved),
    }
}

fn conversion_len(bytes: &[u8]) -> usize {
    parse_conversion(bytes).map_or(0, |c| c.len)
}

fn conversion_bounds(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut first = None;
    let mut last_end = 0;
    let mut i = 0;
    while i < bytes.len() {
        let len = conversion_len(&bytes[i..]);
        if len != 0 {
            if first.is_none() {
                first = Some(i);
            }
            last_end = i + len;
            i += len;
        } else if bytes[i] == b'%' && i + 1 < bytes.len() && bytes[i + 1] == b'%' {
            i += 2;
        } else {
            i += 1;
        }
    }
    first.map(|start| (start, last_end))
}

fn has_format_spec(s: &str) -> bool {
    conversion_bounds(s).is_some()
}

pub(super) fn cut_prefix(s: &str) -> &str {
    match conversion_bounds(s) {
        Some((first, _)) => &s[..first],
        None => s,
    }
}

pub(super) fn cut_suffix(s: &str) -> &str {
    match conversion_bounds(s) {
        Some((_, last_end)) => &s[last_end..],
        None => s,
    }
}

fn seconds_parts(frames: i64) -> Option<(i64, i64, String)> {
    let whole = frames / 25;
    let frac = (frames.abs() % 25) * 10 / 25;
    if whole == 0 && frac == 0 {
        return None;
    }
    let num = if frac != 0 {
        if frames < 0 && whole == 0 {
            format!("-0.{frac}")
        } else {
            format!("{whole}.{frac}")
        }
    } else {
        format!("{whole}")
    };
    Some((whole, frac, num))
}

pub(super) fn format_seconds(table: &SkillDescTable, frames: i64) -> Option<String> {
    let (whole, frac, num) = seconds_parts(frames)?;
    let unit = if whole == 1 && frac == 0 {
        cut_suffix(table.text("StrSkill15").unwrap_or(" second"))
    } else {
        cut_suffix(table.text("StrSkill16").unwrap_or(" seconds"))
    };
    Some(format!("{num}{unit}"))
}

pub(super) fn format_yards(table: &SkillDescTable, units: i64, divisor_three_only: bool) -> Option<String> {
    if units <= 0 {
        return None;
    }
    let tenths = if divisor_three_only { (units * 10) / 3 } else { (units * 20) / 3 };
    let whole = (tenths / 10).max(1);
    let frac = tenths % 10;
    let num = if frac != 0 { format!("{whole}.{frac}") } else { format!("{whole}") };
    // Classic 1.14d selects singular " yard" whenever the whole part is 1 (even with tenths).
    let unit = if whole == 1 {
        cut_suffix(table.text("StrSkill36").unwrap_or(" yard"))
    } else {
        cut_suffix(table.text("StrSkill26").unwrap_or(" yards"))
    };
    Some(format!("{num}{unit}"))
}

pub(super) fn format_range(lo: i64, hi: i64, signed_range: bool, signed_single: bool) -> String {
    if lo == hi {
        if signed_single { signed(lo) } else { format!("{lo}") }
    } else if signed_range {
        format!("{}-{hi}", signed(lo))
    } else {
        format!("{lo}-{hi}")
    }
}

pub(super) fn signed(v: i64) -> String {
    if v >= 0 { format!("+{v}") } else { format!("{v}") }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use d2r_game::skills::Tsv;

    use super::*;
    use crate::presentation::skill_desc::calc;
    use crate::presentation::skill_desc::{DescRank, SkillDescInputs};

    fn test_table() -> SkillDescTable {
        let skills_tsv = concat!(
            "skill\t*Id\tskilldesc\treqlevel\tmaxlvl\tmana\tlvlmana\tmanashift\tminmana\t",
            "ToHit\tLevToHit\tParam1\tParam2\tParam3\tParam4\tEType\tEMin\tEMax\tELen\tMinDam\tMaxDam\tHitShift\n",
            "basic\t1\tbasic_desc\t1\t20\t10\t2\t8\t1\t25\t10\t5\t3\t50\t100\tfire\t10\t20\t50\t5\t10\t8\n",
            "frac_mana\t2\tfrac_desc\t1\t20\t4\t1\t6\t1\t0\t0\t0\t0\t0\t0\t\t0\t0\t0\t0\t0\t8\n",
            "zero_mana\t3\tbasic_desc\t1\t20\t0\t0\t8\t0\t0\t0\t0\t0\t0\t0\t\t0\t0\t0\t0\t0\t8\n",
            "high_mana\t4\tbasic_desc\t1\t20\t120\t1\t6\t1\t0\t0\t0\t0\t0\t0\t\t0\t0\t0\t0\t0\t8\n",
        );
        let desc_tsv = concat!(
            "skilldesc\tstr name\tstr long\tstr mana\tdescmissile1\n",
            "basic_desc\tNameBasic\tLongBasic\t\ttest_missile\n",
            "frac_desc\tNameFrac\tLongFrac\tCustomMana\t\n",
        );
        let missiles_tsv = concat!(
            "Missile\tRange\tLevRange\tSubMissile1\tEType\tEMin\tEMax\tELen\tHitShift\n",
            "test_missile\t50\t0\ttest_sub\tfire\t8\t16\t25\t8\n",
            "test_sub\t90\t0\t\tfire\t0\t0\t0\t8\n",
        );
        let strings: HashMap<String, String> = [
            ("NameBasic", "Basic"),
            ("LongBasic", "Basic skill"),
            ("NameFrac", "Frac"),
            ("LongFrac", "Fractional mana skill"),
            ("CustomMana", "Energy Cost: "),
            ("StrSkill3", "Mana Cost: %d"),
            ("StrSkill3Classic", "Mana Cost: "),
            ("StrSkill5", "Fire Damage: %d-%d"),
            ("StrSkill5Classic", "Fire Damage: "),
            ("StrSkill10", "To Attack Rating: %+d%%"),
            ("StrSkill15", " second"),
            ("StrSkill16", " seconds"),
            ("StrSkill18", "Radius: %d yards"),
            ("StrSkill20", "Duration: "),
            ("StrSkill20Fmt", "Duration: %d seconds"),
            ("StrSkill20Sing", "Duration: %d second"),
            ("StrSkill23", " percent"),
            ("StrSkill26", " yards"),
            ("StrSkill27", "%d bolts"),
            ("ItemStats1i", "Quantity: %d of %d"),
            ("StrSkill36", " yard"),
            ("StrSkill43", "Improved Missile Damage"),
            ("StrSkill96", "Magi: "),
            ("StrSkill50", "Heals: %d-%d"),
            ("StrSkill50Classic", "Heals: "),
            ("SuffixPct", "%"),
            ("PrefixA", "Damage: "),
            ("PrefixColon", "Damage:"),
            ("PrefixBare", "Damage"),
            ("PrefixB", "Bonus "),
            ("CritD2R", "%d%% Chance of Critical Strike"),
            ("CritClassic", "% Chance of Critical Strike"),
            ("SkelSing", " skeleton total"),
            ("SkelPlur", " skeletons total"),
            ("SkelSingFmt", "%d skeleton total"),
            ("SkelPlurFmt", "%d skeletons total"),
            ("PerBladeClassic", " per blade"),
            ("PerBladeD2R", "Mana Cost: %d per blade"),
            ("SelfDmg", " damage to Self"),
            ("SynName", "Ally Skill"),
            ("SynDmg", "Fire Damage per Level"),
            ("SynYards", "Yards per Level"),
            ("SynText", "+1 Bolt per 5 Levels"),
            ("SynFmt", "+1 Bolt per %d Levels"),
            ("ConvertFmt", "Converts %d%% Physical Damage"),
            ("WeaponDmg", "Weapon Damage"),
            ("BaseCap", "Base Skill Level"),
            ("scrollbooktext", "Quantity: %d of 20"),
            ("PlainText", "Always hits target"),
            ("ColoredPrefix", "ÿc3Cold: "),
            ("EmptyKey", ""),
            ("IgnoredKey", "SHOULD NOT APPEAR"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        SkillDescTable::parse(
            &Tsv::parse(skills_tsv.as_bytes()),
            &Tsv::parse(desc_tsv.as_bytes()),
            &Tsv::parse(missiles_tsv.as_bytes()),
            strings,
        )
    }

    fn mk_line(func: u8, texta: &str, textb: &str, calca: &str, calcb: &str) -> DescLine {
        DescLine {
            func,
            decimal_a: None,
            texta: texta.to_owned(),
            textb: textb.to_owned(),
            calca: calc::parse(calca),
            calcb: calc::parse(calcb),
        }
    }

    fn run(
        table: &SkillDescTable,
        inputs: &SkillDescInputs,
        skill_id: u16,
        level: i64,
        line: &DescLine,
        kind: TipKind,
    ) -> LineOutcome {
        let skill = table.skill_index_by_id(skill_id).unwrap();
        let eval = Eval { t: table, inputs, depth: 0 };
        line_outcome(&eval, skill, level, line, kind, Tint::Default)
    }

    fn shown_text(outcome: LineOutcome) -> String {
        match outcome {
            LineOutcome::Shown(tip) => tip.text,
            other => panic!("expected Shown, got {other:?}"),
        }
    }

    #[test]
    fn cut_prefix_and_suffix_handle_conversions_and_literals() {
        assert_eq!(cut_prefix("Fire Damage: %d-%d"), "Fire Damage: ");
        assert_eq!(cut_prefix("Duration: %d seconds"), "Duration: ");
        assert_eq!(cut_prefix("Radius: %1$d yards"), "Radius: ");
        assert_eq!(cut_prefix("100%% Fire Damage"), "100%% Fire Damage");
        assert_eq!(cut_prefix("50% damage"), "50% damage");
        assert_eq!(cut_prefix("Plain Label: "), "Plain Label: ");
        assert_eq!(cut_prefix("ÿc1Fire Damage: %d-%d"), "ÿc1Fire Damage: ");

        assert_eq!(cut_suffix("Mana Cost: %d per second"), " per second");
        assert_eq!(cut_suffix("Duration: %d seconds"), " seconds");
        assert_eq!(cut_suffix("Fire Damage: %d-%d"), "");
        assert_eq!(cut_suffix(" per second"), " per second");
        assert_eq!(cut_suffix("100%% bonus"), "100%% bonus");
        assert_eq!(cut_suffix("50% damage"), "50% damage");
    }

    #[test]
    fn format_seconds_rounds_and_pluralizes() {
        let table = test_table();
        assert_eq!(format_seconds(&table, 0), None);
        assert_eq!(format_seconds(&table, 2), None);
        assert_eq!(format_seconds(&table, 3).as_deref(), Some("0.1 seconds"));
        assert_eq!(format_seconds(&table, 25).as_deref(), Some("1 second"));
        assert_eq!(format_seconds(&table, 30).as_deref(), Some("1.2 seconds"));
        assert_eq!(format_seconds(&table, 45).as_deref(), Some("1.8 seconds"));
        assert_eq!(format_seconds(&table, 50).as_deref(), Some("2 seconds"));
        assert_eq!(format_seconds(&table, -10).as_deref(), Some("-0.4 seconds"));
        assert_eq!(format_seconds(&table, -30).as_deref(), Some("-1.2 seconds"));
    }

    #[test]
    fn format_yards_matches_classic_rules() {
        let table = test_table();
        assert_eq!(format_yards(&table, 0, false), None);
        assert_eq!(format_yards(&table, -3, false), None);
        assert_eq!(format_yards(&table, 1, false).as_deref(), Some("1.6 yard"));
        assert_eq!(format_yards(&table, 2, false).as_deref(), Some("1.3 yard"));
        assert_eq!(format_yards(&table, 3, false).as_deref(), Some("2 yards"));
        assert_eq!(format_yards(&table, 4, false).as_deref(), Some("2.6 yards"));
        assert_eq!(format_yards(&table, 3, true).as_deref(), Some("1 yard"));
        assert_eq!(format_yards(&table, 4, true).as_deref(), Some("1.3 yard"));
        assert_eq!(format_yards(&table, 8, true).as_deref(), Some("2.6 yards"));
        assert_eq!(format_yards(&table, 9, true).as_deref(), Some("3 yards"));
    }

    #[test]
    fn format_range_and_signed_cover_all_flags() {
        assert_eq!(signed(5), "+5");
        assert_eq!(signed(0), "+0");
        assert_eq!(signed(-3), "-3");
        assert_eq!(format_range(10, 20, false, false), "10-20");
        assert_eq!(format_range(10, 20, true, false), "+10-20");
        assert_eq!(format_range(-5, 10, true, false), "-5-10");
        assert_eq!(format_range(10, 10, false, false), "10");
        assert_eq!(format_range(10, 10, true, false), "10");
        assert_eq!(format_range(10, 10, false, true), "+10");
        assert_eq!(format_range(-4, -4, false, true), "-4");
    }

    #[test]
    fn code_1_mana_cost_formats_integer_fractional_and_label_priority() {
        let table = test_table();
        let inputs = SkillDescInputs::default();

        assert_eq!(
            run(&table, &inputs, 3, 1, &mk_line(1, "", "", "", ""), TipKind::Tree),
            LineOutcome::Hidden
        );
        assert_eq!(
            shown_text(run(&table, &inputs, 1, 3, &mk_line(1, "", "", "", ""), TipKind::Tree)),
            "Mana Cost: 14"
        );
        assert_eq!(
            shown_text(run(&table, &inputs, 1, 3, &mk_line(1, "StrSkill3Classic", "", "", ""), TipKind::Tree)),
            "Mana Cost: 14"
        );
        assert_eq!(
            shown_text(run(&table, &inputs, 2, 1, &mk_line(1, "", "", "", ""), TipKind::Tree)),
            "Energy Cost: 1"
        );
        assert_eq!(
            shown_text(run(&table, &inputs, 2, 2, &mk_line(1, "", "", "", ""), TipKind::Tree)),
            "Energy Cost: 1.2"
        );
        assert_eq!(
            shown_text(run(&table, &inputs, 2, 2, &mk_line(1, "StrSkill3", "", "", ""), TipKind::Tree)),
            "Mana Cost: 1.2"
        );
        // Cost above 0x1900 (25 mana) truncates to whole integer even when manashift != 8.
        assert_eq!(
            shown_text(run(&table, &inputs, 4, 2, &mk_line(1, "", "", "", ""), TipKind::Tree)),
            "Mana Cost: 30"
        );
    }

    #[test]
    fn codes_2_through_8_and_32_33_70() {
        let table = test_table();
        let inputs = SkillDescInputs::default();

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(2, "PrefixA", "SuffixPct", "15", ""), TipKind::Tree)), "Damage: +15%");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(2, "PrefixA", "SuffixPct", "-5", ""), TipKind::Tree)), "Damage: -5%");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(2, "PrefixA", "SuffixPct", "0", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(3, "PrefixA", "SuffixPct", "15", ""), TipKind::Tree)), "Damage: 15%");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(4, "PrefixA", "IgnoredKey", "15", ""), TipKind::Tree)), "Damage: +15");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(5, "PrefixA", "IgnoredKey", "15", ""), TipKind::Tree)), "Damage: 15");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(6, "SuffixPct", "IgnoredKey", "15", ""), TipKind::Tree)), "+15%");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(7, "SuffixPct", "IgnoredKey", "15", ""), TipKind::Tree)), "15%");

        assert_eq!(shown_text(run(&table, &inputs, 1, 2, &mk_line(8, "", "", "", ""), TipKind::Tree)), "To Attack Rating: +35 percent");
        assert_eq!(run(&table, &inputs, 2, 1, &mk_line(8, "", "", "", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(32, "PrefixB", "PrefixA", "12", ""), TipKind::Tree)), "Bonus Damage: +12");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(70, "PrefixB", "PrefixA", "12", ""), TipKind::Tree)), "Bonus Damage: +12");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(33, "StrSkill96", "StrSkill43", "", ""), TipKind::Tree), LineOutcome::Hidden);
        assert_eq!(shown_text(run(&table, &inputs, 1, 2, &mk_line(33, "StrSkill96", "StrSkill43", "", ""), TipKind::Tree)), "Magi: Improved Missile Damage");
        assert_eq!(run(&table, &inputs, 1, 2, &mk_line(33, "EmptyKey", "EmptyKey", "", ""), TipKind::Tree), LineOutcome::Hidden);
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(32, "PrefixB", "PrefixA", "0", ""), TipKind::Tree), LineOutcome::Hidden);
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(7, "StrSkill27", "", "5", ""), TipKind::Tree)), "5 bolts");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(3, "StrSkill18", "PerBladeD2R", "4", ""), TipKind::Tree)), "Radius: 4 per blade");
    }

    #[test]
    fn duration_radius_and_plain_text_codes() {
        let table = test_table();
        let inputs = SkillDescInputs::default();

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(12, "StrSkill20", "PrefixB", "50", ""), TipKind::Tree)), "Bonus Duration: 2 seconds");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(12, "EmptyKey", "", "25", ""), TipKind::Tree)), "1 second");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(12, "StrSkill20", "", "0", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(16, "StrSkill20", "", "50", "150"), TipKind::Tree)), "Duration: 2-6 seconds");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(16, "StrSkill20Fmt", "", "25", "25"), TipKind::Tree)), "Duration: 1 second");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(16, "StrSkill20", "", "0", "0"), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(19, "PrefixA", "PrefixB", "3", ""), TipKind::Tree)), "Bonus Damage: 2 yards");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(19, "PrefixA", "", "0", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(25, "PlainText", "", "", ""), TipKind::Tree)), "Always hits target");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(25, "", "", "", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(28, "", "", "", ""), TipKind::Tree)), "Radius: 1 yard");

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(31, "StrSkill20", "", "75", ""), TipKind::Tree)), "Duration: 3 seconds");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(31, "StrSkill20Sing", "StrSkill20Fmt", "25", "25"), TipKind::Tree)), "Duration: 1 second");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(31, "StrSkill20Sing", "StrSkill20Fmt", "100", "25"), TipKind::Tree)), "Duration: 4 seconds");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(31, "StrSkill20", "StrSkill20Fmt", "25", "25"), TipKind::Tree)), "Duration: 1 second");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(31, "StrSkill20", "StrSkill20Fmt", "100", "25"), TipKind::Tree)), "Duration: 4 seconds");

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(37, "PrefixA", "", "8", ""), TipKind::Tree)), "Damage: 2.6 yards");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(37, "PrefixA", "", "0", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(57, "StrSkill20Fmt", "", "100", ""), TipKind::Tree)), "Duration: 4 seconds");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(57, "StrSkill20", "", "0", ""), TipKind::Tree), LineOutcome::Hidden);
    }

    #[test]
    fn ranges_unified_formats_and_mastery_codes() {
        let table = test_table();
        let inputs = SkillDescInputs::default();

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(35, "PrefixBare", "IgnoredKey", "10", "20"), TipKind::Tree)), "Damage: 10-20");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(35, "PrefixColon", "IgnoredKey", "10", "20"), TipKind::Tree)), "Damage: 10-20");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(35, "PrefixA", "IgnoredKey", "10", "20"), TipKind::Tree)), "Damage: 10-20");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(35, "PrefixBare", "", "0", "0"), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(36, "SkelSing", "SkelPlur", "1", ""), TipKind::Tree)), "1 skeleton total");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(36, "SkelSing", "SkelPlur", "3", ""), TipKind::Tree)), "3 skeletons total");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(36, "SkelSingFmt", "SkelPlurFmt", "1", ""), TipKind::Tree)), "1 skeleton total");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(36, "SkelSingFmt", "SkelPlurFmt", "3", ""), TipKind::Tree)), "3 skeletons total");

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(38, "PrefixA", "SuffixPct", "10", "20"), TipKind::Tree)), "Damage: 10-20%");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(38, "PrefixA", "SuffixPct", "10", "10"), TipKind::Tree)), "Damage: 10%");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(52, "PrefixA", "SuffixPct", "10", "20"), TipKind::Tree)), "Damage: +10-20%");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(52, "PrefixA", "SuffixPct", "10", "10"), TipKind::Tree)), "Damage: 10%");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(52, "PrefixA", "SuffixPct", "-5", "20"), TipKind::Tree)), "Damage: -5-20%");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(52, "PrefixA", "SuffixPct", "0", "0"), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(41, "StrSkill5", "", "12", "18"), TipKind::Tree)), "Fire Damage: 12-18");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(41, "StrSkill5Classic", "", "12", "18"), TipKind::Tree)), "Fire Damage: 12-18");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(41, "", "", "12", "18"), TipKind::Tree)), "Fire Damage: 12-18");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(41, "", "", "0", "0"), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(47, "StrSkill50", "", "8", "16"), TipKind::Tree)), "Heals: 8-16");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(47, "StrSkill50Classic", "", "8", "8"), TipKind::Tree)), "Heals: 8");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(47, "StrSkill50", "", "0", "0"), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(51, "CritD2R", "", "15", ""), TipKind::Tree)), "15% Chance of Critical Strike");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(51, "CritClassic", "", "15", ""), TipKind::Tree)), "15% Chance of Critical Strike");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(51, "CritD2R", "", "0", ""), TipKind::Tree), LineOutcome::Hidden);
    }

    #[test]
    fn scroll_tome_fractional_mana_synergy_and_ratio_codes() {
        let table = test_table();
        let mut inputs = SkillDescInputs::default();
        inputs.ranks.insert(1, DescRank { hard: Some(0), effective: Some(0) });

        for code in 53..=56 {
            assert_eq!(
                run(&table, &inputs, 1, 1, &mk_line(code, "scrollbooktext", "", "", ""), TipKind::Tree),
                LineOutcome::Hidden
            );
            assert_eq!(
                run(&table, &inputs, 1, 1, &mk_line(code, "scrollbooktext", "", "", ""), TipKind::Item { rank: None, quantity: None }),
                LineOutcome::Hidden
            );
            assert_eq!(
                shown_text(run(&table, &inputs, 1, 1, &mk_line(code, "scrollbooktext", "", "", ""), TipKind::Item { rank: None, quantity: Some(7) })),
                "Quantity: 7 of 20"
            );
            assert_eq!(
                shown_text(run(&table, &inputs, 1, 1, &mk_line(code, "PlainText", "", "", ""), TipKind::Item { rank: None, quantity: Some(4) })),
                "Quantity: 4 of 20"
            );
        }

        // Code 61: Blade Fury style fractional mana (`usmc` in 256ths, `cb = 10` tenths).
        assert_eq!(shown_text(run(&table, &inputs, 2, 1, &mk_line(61, "StrSkill3Classic", "PerBladeClassic", "usmc", "10"), TipKind::Tree)), "Mana Cost: 1 per blade");
        assert_eq!(shown_text(run(&table, &inputs, 2, 2, &mk_line(61, "StrSkill3Classic", "PerBladeClassic", "usmc", "10"), TipKind::Tree)), "Mana Cost: 1.2 per blade");
        assert_eq!(shown_text(run(&table, &inputs, 2, 3, &mk_line(61, "StrSkill3", "PerBladeD2R", "usmc", "10"), TipKind::Tree)), "Mana Cost: 1.5 per blade");
        assert_eq!(run(&table, &inputs, 3, 1, &mk_line(61, "StrSkill3Classic", "PerBladeClassic", "usmc", "10"), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(42, "SynName", "SynYards", "0", "5"), TipKind::Tree)), "Ally Skill: +0.5 Yards per Level");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(42, "SynName", "SynYards", "2", "0"), TipKind::Tree)), "Ally Skill: +2.0 Yards per Level");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(42, "SynName", "SynYards", "0", "0"), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(63, "SynName", "SynDmg", "8", ""), TipKind::Tree)), "Ally Skill: +8% Fire Damage per Level");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(63, "", "SynDmg", "8", ""), TipKind::Tree)), "+8% Fire Damage per Level");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(63, "SynName", "SynDmg", "0", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(65, "SynName", "SynText", "", ""), TipKind::Tree)), "Ally Skill: +1 Bolt per 5 Levels");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(65, "SynName", "", "", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(66, "ConvertFmt", "", "12", ""), TipKind::Tree)), "Converts 12% Physical Damage");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(66, "ConvertFmt", "", "0", ""), TipKind::Tree)), "Converts 0% Physical Damage");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(66, "", "", "12", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(67, "SynName", "SynDmg", "40", ""), TipKind::Tree)), "Ally Skill: +40 Fire Damage per Level");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(67, "", "SynDmg", "40", ""), TipKind::Tree)), "+40 Fire Damage per Level");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(67, "SynName", "SynDmg", "0", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(68, "SuffixPct", "SelfDmg", "8", ""), TipKind::Tree)), "8% damage to Self");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(68, "SuffixPct", "SelfDmg", "0", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(71, "SynName", "SynFmt", "3", ""), TipKind::Tree)), "Ally Skill: +1 Bolt per 3 Levels");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(71, "SynName", "SynFmt", "0", ""), TipKind::Tree), LineOutcome::Hidden);

        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(72, "WeaponDmg", "IgnoredKey", "3", "4"), TipKind::Tree)), "3/4 Weapon Damage");
        assert_eq!(shown_text(run(&table, &inputs, 1, 1, &mk_line(73, "BaseCap", "IgnoredKey", "2", "5"), TipKind::Tree)), "2/5 Base Skill Level");
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(73, "BaseCap", "IgnoredKey", "blvl", "3"), TipKind::Tree), LineOutcome::Hidden);
        assert_eq!(run(&table, &inputs, 1, 1, &mk_line(72, "WeaponDmg", "", "3", "0"), TipKind::Tree), LineOutcome::Hidden);
    }

    #[test]
    fn monster_table_codes_stay_unresolved_and_color_prefixes_are_preserved() {
        let table = test_table();
        let inputs = SkillDescInputs::default();

        for code in [13, 34, 39, 45] {
            assert_eq!(
                run(&table, &inputs, 1, 1, &mk_line(code, "PrefixA", "", "10", ""), TipKind::Tree),
                LineOutcome::Unresolved,
                "code {code}"
            );
        }

        let skill = table.skill_index_by_id(1).unwrap();
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        let colored = line_outcome(&eval, skill, 1, &mk_line(4, "ColoredPrefix", "", "20", ""), TipKind::Tree, Tint::Set);
        assert_eq!(
            colored,
            LineOutcome::Shown(TipLine { text: "ÿc3Cold: +20".into(), tint: Tint::Set })
        );
    }

    #[test]
    fn scroll_tome_falls_back_to_itemstats1i_without_scrollbooktext() {
        let skills_tsv = "skill\t*Id\tskilldesc\nscroll\t1\tscroll_desc\n";
        let desc_tsv = "skilldesc\tstr name\tstr long\nscroll_desc\tName\tLong\n";
        let missiles_tsv = "Missile\n";
        let strings: HashMap<String, String> = [
            ("Name", "Scroll"),
            ("Long", "Scroll desc"),
            ("StrSkill27", "%d bolts"),
            ("ItemStats1i", "Quantity: %d of %d"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let table = SkillDescTable::parse(
            &Tsv::parse(skills_tsv.as_bytes()),
            &Tsv::parse(desc_tsv.as_bytes()),
            &Tsv::parse(missiles_tsv.as_bytes()),
            strings,
        );
        let inputs = SkillDescInputs::default();
        assert_eq!(
            shown_text(run(&table, &inputs, 1, 1, &mk_line(53, "isc", "", "", ""), TipKind::Item { rank: None, quantity: Some(5) })),
            "Quantity: 5"
        );
    }

    #[test]
    fn damage_codes_delegate_to_damage_module() {
        let table = test_table();
        let inputs = SkillDescInputs { mastery: [Some(0); 4], ..Default::default() };
        for code in [9, 10, 11, 14, 17, 22, 23, 24, 26, 27, 29, 30, 48, 49, 50, 59, 62] {
            let outcome = run(&table, &inputs, 1, 1, &mk_line(code, "StrSkill20", "", "10", "20"), TipKind::Tree);
            assert!(
                matches!(outcome, LineOutcome::Hidden | LineOutcome::Shown(_)),
                "code {code} returned unexpected {outcome:?}"
            );
        }
    }
}
