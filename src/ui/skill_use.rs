//! Red skill icons: the skill bar of Display Active Skill Bindings ([`super::skill_keys::bind_row`]) and
//! the HUD's left and right skill buttons draw a skill red when it cannot be used now.
//!
//! The HUD checks confirmed equipment restrictions and cooldowns before the town and skill rules.
//! Use codes 0 and 6 remain untinted. Other results appear red. Retail aura tint is unconfirmed.
//!
//! | Code | Reason | Test | Here |
//! |---|---|---|---|
//! | 3 | DISABLED | skills.txt `InGame` clear | checked |
//! | 7 | NOLEVEL | total skill level 0 | checked when the effective rank is confirmed |
//! | 6 | AURA | `aura` | checked; no tint (classic gold; the D2R look is UNRESOLVED) |
//! | 5 | PASSIVE | `passive` | checked |
//! | 2 | NOQUANTITY | `scroll` skills: uses left 0; throw and weapon type (`itypea*`/`etypea*`) requirements | uses left and the connected equipment guard for Throw and Frenzy |
//! | 1 | NOMANA | own skill: mana < `(lvlmana * (level - 1) + mana) << manashift` (no `minmana`); item skill: charges 0 | checked with the HUD's confirmed mana; the Blood Mana and shapeshift exceptions are NOT CHECKED |
//! | 4 | SHAPERESTRICT | `restrict` 0 while a states.txt `restrict` state (wolf, bear, delirium) is on | NOT CHECKED (no own states here) |
//! | 1 | NOMANA | `startmana` × 256 above the mana, outside the Inferno state | checked; the Inferno exception is NOT CHECKED |
//! | 8 | BLOCKED | active cooldown | checked for skills with a delay when the delay guard is enabled |
//!
//! A not-checked test never adds red: the server decides.
//!
//! Fire Bolt and Attack appear red in the Rogue Encampment even when the checks above pass.
//! The client assumes the cast guard's town rule also controls the tint. A skill whose `InTown`
//! is not 1 appears red in town. The exact retail rule remains uncertain.
//!
//! Hover keeps `d2r_ui::playtest_hud::UNUSABLE_TINT`. `D2R_CLIENT_SKILL_RED=0` disables the tint.
use std::collections::HashMap;
use std::sync::OnceLock;

use d2r_ui::playtest_hud::LowerHud;

use crate::presentation::{SkillsView, Snapshot};

/// The off switch (module note).
pub const ENV: &str = "D2R_CLIENT_SKILL_RED";

/// Unavailable skill icon shading polish (Town Portal / Identify without scroll or tome,
/// insufficient mana, town-blocked skills). `D2R_SKILL_ICON_SHADE=0` disables the missing-scroll rule.
pub fn skill_icon_shade_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SKILL_ICON_SHADE").map_or(true, |v| v.trim() != "0"))
}

/// Highest skill level used for mana cost, from experience.txt.
const MAX_LEVEL: i64 = 99;

/// The skills.txt columns the use check reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UseRow {
    pub in_game: bool,
    pub in_town: bool,
    pub passive: bool,
    pub aura: bool,
    pub scroll: bool,
    pub mana: i64,
    pub lvlmana: i64,
    pub manashift: u8,
    pub startmana: i64,
    /// Skills.txt `delay`, `localdelay` or `globaldelay` is present and non-zero.
    pub has_delay: bool,
}

/// skills.txt rows by skill id (record index = row; `*Id` checked).
#[derive(Clone, Debug, Default)]
pub struct UseTable {
    rows: HashMap<u16, UseRow>,
}

impl UseTable {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().ok_or("skills.txt: empty")?.split('\t').map(str::trim).collect();
        let col = |name: &str| header.iter().position(|h| *h == name).ok_or_else(|| format!("skills.txt: no column {name}"));
        let id = col("*Id")?;
        let cols = [col("InGame")?, col("InTown")?, col("passive")?, col("aura")?, col("scroll")?, col("mana")?, col("lvlmana")?, col("manashift")?, col("startmana")?];
        let delay_cols = [col("delay").ok(), col("localdelay").ok(), col("globaldelay").ok()];
        let mut rows = HashMap::new();
        for (index, line) in lines.filter(|l| !l.trim().is_empty()).enumerate() {
            let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
            let num = |c: usize| -> Result<i64, String> {
                let v = cells.get(c).copied().unwrap_or("");
                if v.is_empty() { Ok(0) } else { v.parse().map_err(|_| format!("skills.txt row {index}: {} = {v:?}", header[c])) }
            };
            let skill = u16::try_from(index).map_err(|_| "skills.txt: too many rows")?;
            if num(id)? != i64::from(skill) {
                return Err(format!("skills.txt row {index}: *Id is not the row index"));
            }
            let [in_game, in_town, passive, aura, scroll, mana, lvlmana, manashift, startmana] = cols.map(num);
            let manashift = u8::try_from(manashift?).ok().filter(|s| *s <= 8).ok_or_else(|| format!("skills.txt row {index}: manashift"))?;
            let has_delay = delay_cols.into_iter().flatten().any(|c| {
                let v = cells.get(c).copied().unwrap_or("");
                !v.is_empty() && v != "0"
            });
            rows.insert(skill, UseRow { in_game: in_game? == 1, in_town: in_town? == 1, passive: passive? == 1, aura: aura? == 1, scroll: scroll? == 1, mana: mana?, lvlmana: lvlmana?, manashift, startmana: startmana?, has_delay });
        }
        Ok(Self { rows })
    }

    pub fn load(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<Self, String> {
        Self::parse(&String::from_utf8_lossy(&read("data/global/excel/skills.txt")?))
    }

    /// cast-guard 1212: `has_delay` from the 1.14d `delay` for every row the 1.14d table names.
    pub fn with_server_delays(mut self, delays: &crate::server_delay::ServerDelays) -> Self {
        for (skill, row) in &mut self.rows {
            if let Some(d) = delays.get(*skill) {
                row.has_delay = d.delayed();
            }
        }
        self
    }

    pub fn row(&self, skill: u16) -> Option<&UseRow> {
        self.rows.get(&skill)
    }
}

/// Skill availability codes used for HUD tinting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum UseState {
    Usable = 0,
    NoMana = 1,
    NoQuantity = 2,
    Disabled = 3,
    Passive = 5,
    Aura = 6,
    NoLevel = 7,
    /// Skill delay is active.
    Blocked = 8,
}

impl UseState {
    /// Tint red for all codes except 0 and 6.
    pub fn red(self) -> bool {
        !matches!(self, UseState::Usable | UseState::Aura)
    }
}

/// The confirmed inputs of one skill instance; None = not confirmed (that test is skipped).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UseInputs {
    /// Total level (own skill: hard + bonus; item skill: the charge rank).
    pub level: Option<u16>,
    /// The HUD's current mana (whole points).
    pub mana: Option<u32>,
    /// The skill belongs to an item (charges).
    pub item: bool,
    /// Uses left (book or scroll) or item charges left.
    pub quantity: Option<u8>,
}

/// The classic check (module note) on the tests this client can make.
pub fn use_state(row: &UseRow, i: &UseInputs) -> UseState {
    if !row.in_game {
        return UseState::Disabled;
    }
    if i.level == Some(0) {
        return UseState::NoLevel;
    }
    if row.aura {
        return UseState::Aura;
    }
    if row.passive {
        return UseState::Passive;
    }
    if row.scroll && i.quantity == Some(0) {
        return UseState::NoQuantity;
    }
    // The current mana in 1/256: the HUD shows whole points, so the true value lies in [m * 256, m * 256 + 255];
    // red only when even the top of that range is short.
    let mana_top = i.mana.map(|m| i64::from(m) * 256 + 255);
    if i.item {
        if i.quantity == Some(0) {
            return UseState::NoMana;
        }
    } else if let (Some(level), Some(top)) = (i.level, mana_top) {
        let l = (i64::from(level).min(MAX_LEVEL) - 1).max(0);
        let cost = (row.lvlmana * l + row.mana) << row.manashift;
        if top < cost {
            return UseState::NoMana;
        }
    }
    if row.startmana > 0 && mana_top.is_some_and(|top| top < row.startmana * 256) {
        return UseState::NoMana;
    }
    UseState::Usable
}

/// Whether the hero is in town. The cast guard and the skill bar share the result of
/// `casts::hero_in_town` through `Snapshot::hero_town`.
pub fn in_town(snapshot: &Snapshot) -> bool {
    snapshot.hero_town
}

/// Evaluate whether the hero stands in town at the live per-frame
/// drawn hero position `drawn` over `snapshot.world_rooms`, falling back to `snapshot.hero_town` when no
/// rooms or drawn coordinates are available (or when `D2R_TOWN_LIVE_POS=0`).
pub fn in_town_at(snapshot: &Snapshot, drawn: Option<[f32; 2]>) -> bool {
    if !crate::casts::town_live_pos_on() {
        return in_town(snapshot);
    }
    let Some(p) = drawn.filter(|p| p[0].is_finite() && p[1].is_finite() && p[0] >= 0.0 && p[1] >= 0.0) else {
        return in_town(snapshot);
    };
    if snapshot.world_rooms.is_empty() {
        return in_town(snapshot);
    }
    let rooms: Vec<(u8, u16, u16)> = snapshot.world_rooms.iter().map(|r| (r.level, r.tile_x, r.tile_y)).collect();
    let pos = (p[0].round().clamp(0.0, f32::from(u16::MAX)) as u16, p[1].round().clamp(0.0, f32::from(u16::MAX)) as u16);
    crate::casts::hero_level_of(&rooms, Some(pos), snapshot.world_level)
        .map_or(snapshot.hero_town, crate::casts::town_level)
}

/// The installed skills.txt, read once for the town, rank, mana and quantity checks.
fn table() -> Option<&'static UseTable> {
    static TABLE: OnceLock<Option<UseTable>> = OnceLock::new();
    // Read only once the game files are open (`super::once_ready`): None before that, not for the whole process.
    super::once_ready(&TABLE, d2r_assets::gamefiles::active(), |files| {
        use d2r_assets::item_catalog::CatalogFiles;
        UseTable::load(|rel| CatalogFiles::read(files, rel))
            .inspect_err(|e| eprintln!("skill red: no skills.txt use table ({e})"))
            .ok()
            // cast-guard 1212: red under state 121 by the 1.14d `delay`, the rule the server refuses by.
            .map(|t| match crate::server_delay::installed(|rel| CatalogFiles::read(files, rel)).filter(|_| crate::server_delay::server_delay_on()) {
                Some(delays) => t.with_server_delays(delays),
                None => t,
            })
    })
    .and_then(Option::as_ref)
}

/// Pre-warms the skill use/shade evaluation table once game files are active.
pub(crate) fn prewarm() {
    let _ = table();
}

/// `D2R_CLIENT_NO_QUANTITY_IS_ZERO=0` restores the old reading (a book or scroll skill without any 0x22
/// stays usable in the HUD and the cast guard).
pub fn no_quantity_is_zero() -> bool {
    std::env::var("D2R_CLIENT_NO_QUANTITY_IS_ZERO").map_or(true, |v| v.trim() != "0")
}

/// The rule of one frame.
#[derive(Clone, Copy, Default)]
pub struct Rule<'a> {
    table: Option<&'a UseTable>,
    in_town: bool,
    view: Option<&'a SkillsView>,
    mana: Option<u32>,
    weapon_skills: Option<&'a crate::casts::WeaponSkillAvailability>,
    /// Cooldown from the skill delay state or local timer.
    skill_delay: bool,
}

impl<'a> Rule<'a> {
    /// The frame's rule from the snapshot (the table loads on the first frame while the switch is on).
    pub fn of(snapshot: &'a Snapshot) -> Self {
        Self::of_at(snapshot, None)
    }

    /// The frame's rule using the live per-frame drawn hero position for instant town-border updates.
    pub fn of_at(snapshot: &'a Snapshot, drawn: Option<[f32; 2]>) -> Self {
        if !super::switch_on(ENV) {
            return Self::default();
        }
        Self {
            weapon_skills: snapshot.weapon_skills.as_ref(),
            skill_delay: snapshot.skill_delay_active,
            ..Self::with(table(), in_town_at(snapshot, drawn), snapshot.skills.as_deref(), snapshot.hud.mana)
        }
    }

    /// The rule with given inputs (tests, frame dumps).
    pub fn with(table: Option<&'a UseTable>, in_town: bool, view: Option<&'a SkillsView>, mana: Option<u32>) -> Self {
        Self { table, in_town, view, mana, weapon_skills: None, skill_delay: false }
    }

    /// The confirmed inputs of `skill` owned by `source` (None: own skill).
    pub fn inputs(&self, skill: u16, source: Option<u32>) -> UseInputs {
        let entry = self.view.and_then(|v| v.selectable.iter().find(|s| s.id == skill && s.source == source));
        let level = match source {
            Some(_) => entry.and_then(|e| e.charge_rank).map(u16::from),
            None => self.view.and_then(|v| v.effective_ranks.iter().find(|(id, _)| *id == skill)).map(|(_, r)| *r),
        };
        let mut quantity = entry.and_then(|e| e.quantity);
        // 0x22 reports changes when a book or scroll enters or leaves. A character who never held one
        // gets no update. Treat a missing quantity on a confirmed own scroll skill as zero.
        let scroll = self.table.and_then(|t| t.row(skill)).is_some_and(|r| r.scroll);
        if scroll && source.is_none() && self.view.is_some() && quantity.is_none() && no_quantity_is_zero() {
            quantity = Some(0);
        }
        UseInputs { level, mana: self.mana, item: source.is_some(), quantity }
    }

    /// The rule without the town rule: what the skill picker's tooltip asks (`presentation::skill_ui` note).
    pub fn requirements_only(self) -> Self {
        Self { in_town: false, ..self }
    }

    /// Red for a confirmed equipment restriction, skill cooldown delay, the town rule or the use state.
    pub fn unusable(&self, skill: u16, source: Option<u32>) -> bool {
        if self.weapon_skills.is_some_and(|equipment| equipment.blocks(skill)) {
            return true;
        }
        let Some(row) = self.table.and_then(|t| t.row(skill)) else { return false };
        if self.skill_delay && row.has_delay && crate::casts::skill_delay_on() {
            return UseState::Blocked.red();
        }
        let mut inputs = self.inputs(skill, source);
        // When a scroll skill (Town Portal / Identify) has a confirmed skills snapshot
        // but NO matching scroll or tome entry in `selectable` (e.g. player dropped/exhausted their last scroll),
        // shade its icon red (`UseState::NoQuantity`) rather than leaving it bright white.
        if skill_icon_shade_on()
            && row.scroll
            && self.view.is_some()
            && inputs.quantity.is_none()
        {
            inputs.quantity = Some(0);
        }
        (self.in_town && !row.in_town) || use_state(row, &inputs).red()
    }

    /// Marks the HUD's left and right skill buttons.
    pub fn mark_hud(&self, lower: &mut LowerHud<'_>, snapshot: &Snapshot) {
        let hud = &snapshot.hud;
        lower.left_skill.unusable = hud.left_skill.is_some_and(|s| self.unusable(s, hud.left_skill_source));
        lower.right_skill.unusable = hud.right_skill.is_some_and(|s| self.unusable(s, hud.right_skill_source));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::area_state::RoomMessage;

    #[test]
    fn skill_use_flips_white_immediately_when_drawn_focus_leaves_town() {
        let mut snap = Snapshot::default();
        snap.hero_town = true;
        snap.world_level = Some(1);
        snap.world_rooms = vec![
            RoomMessage { added: true, level: 1, tile_x: 952, tile_y: 912 },
            RoomMessage { added: true, level: 2, tile_x: 960, tile_y: 912 },
        ];
        assert!(in_town_at(&snap, Some([4795.0, 4564.0])));
        assert!(
            !in_town_at(&snap, Some([4800.0, 4564.0])),
            "HUD skill red check must flip white on the first drawn frame outside town"
        );
        // Without rooms, falls back cleanly to snapshot.hero_town.
        snap.world_rooms.clear();
        assert!(in_town_at(&snap, Some([4800.0, 4564.0])));
    }

    #[test]
    fn skill_delay_turns_delayed_skills_red_on_hud_and_bar() {
        let mut tsv = String::from("*Id\tInGame\tInTown\tpassive\taura\tscroll\tmana\tlvlmana\tmanashift\tstartmana\tdelay\tlocaldelay\n");
        for id in 0..=59u16 {
            let (delay, localdelay) = match id {
                32 => ("", "150"), // Valkyrie
                59 => ("45", ""),  // Blizzard
                _ => ("", ""),
            };
            tsv.push_str(&format!("{id}\t1\t0\t0\t0\t0\t10\t0\t8\t0\t{delay}\t{localdelay}\n"));
        }
        let tbl = UseTable::parse(&tsv).unwrap();
        assert!(tbl.row(32).unwrap().has_delay && tbl.row(59).unwrap().has_delay && !tbl.row(48).unwrap().has_delay);
        let mut rule = Rule::with(Some(&tbl), false, None, Some(200));
        assert!(!rule.unusable(32, None) && !rule.unusable(59, None) && !rule.unusable(48, None));
        rule.skill_delay = true;
        assert!(rule.unusable(32, None), "Valkyrie must turn red during skill delay");
        assert!(rule.unusable(59, None), "Blizzard must turn red during skill delay");
        assert!(!rule.unusable(48, None), "Nova has no cooldown delay and stays white");
    }

    #[test]
    fn equipment_restriction_tints_skill_ids_above_511_red() {
        use crate::casts::{CastGuard, SkillCosts};
        const HIGH: [u16; 5] = [512, 547, 724, 1110, 2048];
        let mut tsv = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\titypea1\n");
        for id in 0..=2048u16 {
            let itype = if HIGH.contains(&id) { "mele" } else { "" };
            tsv.push_str(&format!("s{id}\t{id}\t1\t0\t8\t0\t0\t0\t0\t{itype}\n"));
        }
        // An unconfirmed inventory blocks every skill with a weapon requirement.
        let blocked = CastGuard::new(Some(SkillCosts::parse(&tsv).unwrap())).weapon_skills(&crate::live_items::LiveItems::new(None), true);
        let mut rule = Rule::with(None, false, None, None);
        rule.weapon_skills = Some(&blocked);
        for id in HIGH {
            assert!(rule.unusable(id, None), "skill {id} must tint red");
        }
        assert!(!rule.unusable(511, None) && !rule.unusable(513, None));
    }

    #[test]
    fn unavailable_skill_icons_shade_red_for_missing_tp_scroll_low_mana_and_town() {
        use crate::presentation::SelectableSkill;
        let mut tsv = String::from("*Id\tInGame\tInTown\tpassive\taura\tscroll\tmana\tlvlmana\tmanashift\tstartmana\n");
        for id in 0..=220u16 {
            let (in_town, scroll, mana, shift) = match id {
                36 => (0, 0, 5, 8),   // Fire Bolt: blocked in town, costs 5 mana
                54 => (0, 0, 24, 8),  // Teleport: blocked in town, costs 24 mana
                220 => (1, 1, 0, 8),  // Town Portal: allowed in town, scroll skill
                _ => (1, 0, 0, 8),
            };
            tsv.push_str(&format!("{id}\t1\t{in_town}\t0\t0\t{scroll}\t{mana}\t0\t{shift}\t0\n"));
        }
        let tbl = UseTable::parse(&tsv).unwrap();
        // 1) Town Portal with NO scroll or tome in selectable -> shaded RED!
        let empty_skills = SkillsView {
            effective_ranks: vec![(36, 1), (54, 1)],
            ..Default::default()
        };
        let rule_outside_low_mana = Rule::with(Some(&tbl), false, Some(&empty_skills), Some(4));
        assert!(rule_outside_low_mana.unusable(220, None), "Town Portal without scroll/tome must shade red");
        assert!(rule_outside_low_mana.unusable(36, None), "Fire Bolt with 4 < 5 mana must shade red");
        assert!(rule_outside_low_mana.unusable(54, None), "Teleport with 4 < 24 mana must shade red");

        // 2) Town Portal WITH 2 scrolls and enough mana: TP white, spells white outside town, spells red in town!
        let with_tp = SkillsView {
            selectable: vec![SelectableSkill { id: 220, source: None, quantity: Some(2), charge_rank: None }],
            effective_ranks: vec![(36, 1), (54, 1)],
            ..Default::default()
        };
        let rule_outside_full = Rule::with(Some(&tbl), false, Some(&with_tp), Some(30));
        assert!(!rule_outside_full.unusable(220, None), "Town Portal with scrolls stays white");
        assert!(!rule_outside_full.unusable(36, None), "Fire Bolt outside town with mana stays white");
        assert!(!rule_outside_full.unusable(54, None), "Teleport outside town with mana stays white");

        let rule_in_town = Rule::with(Some(&tbl), true, Some(&with_tp), Some(30));
        assert!(!rule_in_town.unusable(220, None), "Town Portal in town stays white");
        assert!(rule_in_town.unusable(36, None), "Fire Bolt in town shades red");
        assert!(rule_in_town.unusable(54, None), "Teleport in town shades red");
    }
}
