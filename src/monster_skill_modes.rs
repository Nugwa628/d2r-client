//! The monster mode a server `0x4C` / `0x4D` cast enters, from the
//! installed tables.
//!
//! A `0x4C` or `0x4D` cast sets the current skill. Its mode can differ from SQ.
//!
//! - For active hireling slots, use the class's cast pose while preserving authored sequences.
//! - For a class skill (monstats `Skill1..8` with positive `Sk#lvl`), use `Sk#mode`.
//!   Unknown codes and long sequence names (`seq_*` in monseq.txt) select SQ.
//! - Other skills use skills.txt `monanim`. An empty or unknown code falls back to SQ.
//!   No installed monster skill exercised that fallback, so its accuracy remains unverified.
//!
//! Public monmode.txt defines rows 0 through 15 as `DT NU WL GH A1 A2 BL SC S1 S2 S3 S4 DD KB xx RN`.
//! Row 14 (`xx`) is the sequence mode. The installed D2R tables omit monmode.txt.

use std::collections::HashMap;
use std::sync::OnceLock;

use d2_gs::monsters::{MonsterClassId, mode};

/// MonStats hireable classes, including both Act V weapon stances.
pub(crate) fn is_hireling_class(class: MonsterClassId) -> bool {
    matches!(class.0, 271 | 338 | 359 | 560 | 561)
}

/// Active Hireling.txt slots for confirmed casts. MonStats already binds RogueMissile
/// and Jab, and monanim selects Glacial Spike's SC and the Iron Wolf's Inferno SQ.
pub(crate) fn hireling_cast_pose(class: MonsterClassId, skill: u16) -> Option<u8> {
    if !is_hireling_class(class) {
        return None;
    }
    if crate::ruleset::d2r() {
        return installed_hireling_poses()?.get(&(class.0, skill)).copied();
    }
    classic_hireling_cast_pose(class, skill)
}

type HirelingPoses = HashMap<(u16, u16), u8>;

fn installed_hireling_poses() -> Option<&'static HirelingPoses> {
    use crate::wire::hire_list::{HIRELING_TXT, SKILLS_TXT, skill_ids};

    static POSES: OnceLock<Option<HirelingPoses>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    POSES
        .get_or_init(|| {
            let read = |rel: &str| files.read(rel).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{rel}: {e}"));
            let poses = read(SKILLS_TXT).and_then(|s| read(HIRELING_TXT).and_then(|h| hireling_poses(&h, &skill_ids(&s))));
            poses.map_err(|e| eprintln!("hireling cast modes unavailable ({e}), using monster skill modes")).ok()
        })
        .as_ref()
}

fn hireling_poses(hireling: &str, skills: &HashMap<String, u16>) -> Result<HirelingPoses, String> {
    let table = Tsv::parse(hireling);
    let class = table.col("Class").ok_or("hireling.txt: missing Class")?;
    let slots: Vec<_> = (1..=6).filter_map(|i| Some((table.col(&format!("Skill{i}"))?, table.col(&format!("Mode{i}"))?))).collect();
    if slots.is_empty() || skills.is_empty() {
        return Err("missing hireling skill slots or skill ids".into());
    }
    let mut poses = HirelingPoses::new();
    for row in &table.rows {
        let Some(class) = row.get(class).and_then(|v| v.trim().parse::<u16>().ok()) else { continue };
        for &(name, pose) in &slots {
            let Some(&skill) = row.get(name).and_then(|v| skills.get(v.trim())) else { continue };
            // Leave Inferno and Glacial Spike to monanim, and exclude passive Iron Skin.
            if matches!((class, skill), (359, 41 | 55) | (560, 145)) {
                continue;
            }
            if let Some(pose @ (mode::ATTACK1 | mode::ATTACK2 | mode::CAST)) = row.get(pose).and_then(|v| v.trim().parse::<u8>().ok()) {
                poses.insert((class, skill), pose);
            }
        }
    }
    if poses.is_empty() {
        return Err("no matching hireling cast modes".into());
    }
    Ok(poses)
}

fn classic_hireling_cast_pose(class: MonsterClassId, skill: u16) -> Option<u8> {
    match (class.0, skill) {
        // Arrows and Inner Sight share the Rogue's bow attack.
        (271, 7 | 8 | 11 | 16 | 31) => Some(mode::ATTACK1),
        // Includes legacy Frozen Armor (40) and installed Chilling Armor (60).
        (359, 36 | 38 | 40 | 42 | 45 | 47 | 49 | 52 | 60) => Some(mode::CAST),
        // Dual wield: Frenzy and Taunt. Iron Skin is passive.
        (560, 147) => Some(mode::ATTACK1),
        (560, 137) => Some(mode::ATTACK2),
        // Two-handed: 1.14d Bash and Stun use A2. Battle Cry is an installed A1 slot.
        (561, 126 | 139) => Some(mode::ATTACK2),
        (561, 146) => Some(mode::ATTACK1),
        _ => None,
    }
}

/// monmode row of the sequence mode.
pub const SEQUENCE: u8 = 14;

/// monmode codes by row (public monmode.txt `code`; row 14's code is `xx`).
const MONMODE_CODES: [&str; 16] = ["DT", "NU", "WL", "GH", "A1", "A2", "BL", "SC", "S1", "S2", "S3", "S4", "DD", "KB", "xx", "RN"];

/// The installed monster skill modes.
#[derive(Debug, Default)]
pub struct SkillModes {
    /// monstats `Id` -> (skill id, monmode row) of its class skills, slot order.
    class: HashMap<String, Vec<(u16, u8)>>,
    /// skills.txt `*Id` -> `monanim` monmode row (None: empty or unknown code).
    monanim: HashMap<u16, Option<u8>>,
}

/// Map monstats `Sk#mode` to its monmode row, defaulting to SQ.
pub fn class_mode(value: &str) -> u8 {
    let v = value.trim();
    if v.len() > 3 {
        return SEQUENCE;
    }
    code_row(v).unwrap_or(SEQUENCE)
}

fn code_row(code: &str) -> Option<u8> {
    if code.eq_ignore_ascii_case("SQ") {
        return Some(SEQUENCE);
    }
    MONMODE_CODES.iter().position(|c| c.eq_ignore_ascii_case(code)).map(|r| r as u8)
}

impl SkillModes {
    /// Builds the table from installed monstats.txt and skills.txt text.
    pub fn parse(monstats: &str, skills: &str) -> Result<Self, String> {
        let skills_t = Tsv::parse(skills);
        let (Some(name), Some(id), Some(anim)) = (skills_t.col("skill"), skills_t.col("*Id"), skills_t.col("monanim")) else {
            return Err("skills.txt: missing skill / *Id / monanim".into());
        };
        let mut by_name: HashMap<String, u16> = HashMap::new();
        let mut monanim = HashMap::new();
        for row in &skills_t.rows {
            let (Some(n), Some(Ok(i))) = (row.get(name), row.get(id).map(|v| v.trim().parse::<u16>())) else { continue };
            by_name.entry(n.trim().to_ascii_lowercase()).or_insert(i);
            monanim.insert(i, row.get(anim).map(|v| v.trim()).filter(|v| !v.is_empty()).and_then(code_row));
        }
        let ms = Tsv::parse(monstats);
        let Some(mid) = ms.col("Id") else { return Err("monstats.txt: missing Id".into()) };
        let slots: Vec<(usize, usize, Option<usize>)> = (1..=8)
            .filter_map(|i| Some((ms.col(&format!("Skill{i}"))?, ms.col(&format!("Sk{i}mode"))?, ms.col(&format!("Sk{i}lvl")))))
            .collect();
        if slots.is_empty() {
            return Err("monstats.txt: missing Skill#/Sk#mode".into());
        }
        let mut class = HashMap::new();
        for row in &ms.rows {
            let Some(m) = row.get(mid).map(|v| v.trim()).filter(|v| !v.is_empty()) else { continue };
            let mut skills = Vec::new();
            for &(sk, mode, lvl) in &slots {
                let Some(skill) = row.get(sk).map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty()) else { continue };
                let level = lvl.and_then(|l| row.get(l)).and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(0);
                let (Some(&skill), true) = (by_name.get(&skill), level > 0) else { continue };
                skills.push((skill, class_mode(row.get(mode).copied().unwrap_or(""))));
            }
            class.insert(m.to_owned(), skills);
        }
        Ok(Self { class, monanim })
    }

    /// The cast mode for `skill`. When a class lists it more than once, the last slot wins.
    pub fn mode_of(&self, monstats: Option<&str>, skill: u16) -> u8 {
        if let Some(mode) = monstats.and_then(|m| self.class.get(m)).and_then(|s| s.iter().rev().find(|(id, _)| *id == skill)).map(|(_, m)| *m) {
            return mode;
        }
        self.monanim.get(&skill).copied().flatten().unwrap_or(SEQUENCE)
    }
}

/// The installed table (None: no installed game files or an unreadable table; casts then enter SQ as before).
pub fn installed() -> Option<&'static SkillModes> {
    static TABLE: OnceLock<Option<SkillModes>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLE
        .get_or_init(|| {
            let text = |rel: &str| files.read(rel).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{rel}: {e}"));
            let built = text("data/global/excel/monstats.txt")
                .and_then(|m| text("data/global/excel/skills.txt").and_then(|s| SkillModes::parse(&m, &s)));
            match built {
                Ok(t) => Some(t),
                Err(e) => {
                    eprintln!("sq monster skill modes UNREAD ({e}): casts enter SQ");
                    None
                }
            }
        })
        .as_ref()
}

/// Pre-warms monster and hireling skill-mode tables once game files are active.
pub(crate) fn prewarm() {
    let _ = installed_hireling_poses();
    let _ = installed();
}

/// The ordinary monster mode from the installed tables, or SQ without them.
pub fn cast_mode(monstats: Option<&str>, skill: u16) -> u8 {
    installed().map_or(SEQUENCE, |t| t.mode_of(monstats, skill))
}

struct Tsv<'a> {
    header: Vec<&'a str>,
    rows: Vec<Vec<&'a str>>,
}

impl<'a> Tsv<'a> {
    fn parse(text: &'a str) -> Self {
        let mut lines = text.trim_start_matches('\u{feff}').lines();
        let header = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
        let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.trim_end_matches('\r').split('\t').collect()).collect();
        Self { header, rows }
    }
    fn col(&self, name: &str) -> Option<usize> {
        self.header.iter().position(|h| *h == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKILLS: &str = "skill\t*Id\tmonanim\n\
        Resurrect\t181\txx\n\
        ShamanFire\t160\tSC\n\
        MagottLay\t163\txx\n\
        Fire Bolt\t36\tSC\n\
        Jab\t10\t\n\
        AndyPoisonBolt\t165\tA1\n";
    const MONSTATS: &str = "Id\t*hcIdx\tSkill1\tSk1mode\tSk1lvl\tSkill2\tSk2mode\tSk2lvl\n\
        fallenshaman1\t58\tResurrect\tseq_shamanresurrect\t1\tShamanFire\tseq_shamanresurrect\t1\n\
        andariel\t156\tAndrialSpray\tseq_andarielspray\t1\tAndyPoisonBolt\tA1\t1\n\
        zombie1\t1\tFire Bolt\tSC\t0\t\t\t\n";

    #[test]
    fn hireling_classes_include_both_act_five_stances() {
        for class in [271, 338, 359, 560, 561] {
            assert!(is_hireling_class(MonsterClassId(class)));
        }
        for class in [0, 58, 270, 272, 337, 339, 358, 360, 559, 562, u16::MAX] {
            assert!(!is_hireling_class(MonsterClassId(class)));
        }
    }

    #[test]
    fn native_hireling_cast_slots_pair_skill_and_mode_by_column() {
        let skills = HashMap::from([("Example".to_string(), 126), ("Other".to_string(), 139)]);
        let table = "Class\tSkill1\tMode1\tSkill2\tMode2\n561\tOther\t7\tExample\t5\n560\tOther\t1\tMissing\t4\n";
        let poses = hireling_poses(table, &skills).unwrap();
        assert_eq!(poses, HashMap::from([((561, 139), mode::CAST), ((561, 126), mode::ATTACK2)]));
        assert!(hireling_poses("Class\tSkill1\n", &skills).is_err());
    }

    #[test]
    fn native_hireling_cast_slots_follow_installed_modes() {
        d2r_assets::gamefiles::require();
        let poses = installed_hireling_poses().expect("installed hireling cast modes");
        for skill in [126, 139] {
            assert_eq!(poses.get(&(561, skill)), Some(&mode::ATTACK1));
            assert_eq!(classic_hireling_cast_pose(MonsterClassId(561), skill), Some(mode::ATTACK2));
        }
        assert_eq!(poses.get(&(359, 60)), Some(&mode::CAST));
        assert_eq!(poses.get(&(560, 137)), Some(&mode::ATTACK2));
        assert_eq!(poses.get(&(271, 8)), Some(&mode::ATTACK1));
        for key in [(359, 40), (359, 41), (359, 55), (338, 10), (560, 145)] {
            assert!(!poses.contains_key(&key), "{key:?}");
        }
    }

    #[test]
    fn hireling_pose_overrides_are_scoped_to_active_class_slots() {
        let slots: &[(u16, u8, &[u16])] = &[
            (271, mode::ATTACK1, &[7, 8, 11, 16, 31]),
            (359, mode::CAST, &[36, 38, 40, 42, 45, 47, 49, 52, 60]),
            (560, mode::ATTACK1, &[147]),
            (560, mode::ATTACK2, &[137]),
            (561, mode::ATTACK2, &[126, 139]),
            (561, mode::ATTACK1, &[146]),
        ];
        for class in [58, 271, 338, 359, 560, 561] {
            for &(owner, pose, skills) in slots {
                for &skill in skills {
                    assert_eq!(hireling_cast_pose(MonsterClassId(class), skill), (class == owner).then_some(pose), "class {class}, skill {skill}");
                }
            }
            for skill in [0, 10, 41, 55, 98, 145, 336, u16::MAX] {
                assert_eq!(hireling_cast_pose(MonsterClassId(class), skill), None, "class {class}, skill {skill}");
            }
        }
    }

    #[test]
    fn sq_class_skills_take_their_monstats_mode() {
        let t = SkillModes::parse(MONSTATS, SKILLS).unwrap();
        assert_eq!(t.mode_of(Some("fallenshaman1"), 181), SEQUENCE, "seq_* -> SQ");
        assert_eq!(t.mode_of(Some("fallenshaman1"), 160), SEQUENCE, "class slot beats monanim SC");
        assert_eq!(t.mode_of(Some("andariel"), 165), 4, "A1");
    }

    #[test]
    fn sq_other_skills_take_monanim() {
        let t = SkillModes::parse(MONSTATS, SKILLS).unwrap();
        assert_eq!(t.mode_of(Some("andariel"), 36), 7, "not a class skill: monanim SC");
        assert_eq!(t.mode_of(Some("zombie1"), 36), 7, "Sk1lvl 0 is no class skill");
        assert_eq!(t.mode_of(None, 163), SEQUENCE, "monanim xx -> SQ");
        assert_eq!(t.mode_of(Some("fallenshaman1"), 10), SEQUENCE, "empty monanim: the former SQ (UNRESOLVED)");
        assert_eq!(t.mode_of(Some("fallenshaman1"), 999), SEQUENCE, "unknown skill");
    }

    #[test]
    fn sq_monstats_mode_codes() {
        assert_eq!(class_mode("A2"), 5);
        assert_eq!(class_mode("SC"), 7);
        assert_eq!(class_mode("S4"), 11);
        assert_eq!(class_mode("NU"), 1);
        assert_eq!(class_mode("seq_maggotlay"), SEQUENCE);
        assert_eq!(class_mode("zz"), SEQUENCE, "unknown code -> SQ");
    }
}
