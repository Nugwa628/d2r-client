//! Ally aim: Enchant (52) and Holy Bolt (101) aimed at a rendered party member or the local player's
//! owned pet.
//!
//! [`FriendlyTargets`] keeps the targeting flags separate from [`SkillCosts`].
//!
//! - Installed skills.txt (host 3.3.93847): `TargetAlly` and `TargetPet` are 1 on Enchant 52 and Holy Bolt 101 (and on
//!   the expansion Cold / Lightning Enchant 408 / 409 monster rows); `leftskill` is 0 for Enchant and 1 for Holy Bolt.
//! - The press is the ordinary typed unit cast (0x0D / 0x0E right, 0x06 / 0x07 left) with unit type 0 (player) or 1
//!   (monster for a pet). The server checks the recipient.

use std::collections::HashMap;

use d2_gs::skill_casts::CastHand;

use super::{SkillCosts, UNIT_MONSTER};

/// skills.txt `TargetAlly` / `TargetPet` by skill id (record index = row).
#[derive(Clone, Debug, Default)]
pub struct FriendlyTargets {
    rows: HashMap<u16, (bool, bool)>,
}

impl FriendlyTargets {
    /// Missing columns leave the table empty: no friendly aim is offered.
    pub fn parse(text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines();
        let Some(header) = lines.next() else { return Self::default() };
        let header: Vec<&str> = header.split('\t').map(str::trim).collect();
        let col = |name: &str| header.iter().position(|h| *h == name);
        let (Some(ally), Some(pet)) = (col("TargetAlly"), col("TargetPet")) else { return Self::default() };
        let mut rows = HashMap::new();
        for (index, line) in lines.filter(|l| !l.trim().is_empty()).enumerate() {
            let Ok(skill) = u16::try_from(index) else { break };
            let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
            let flag = |c: usize| cells.get(c).is_some_and(|v| *v == "1");
            if flag(ally) || flag(pet) {
                rows.insert(skill, (flag(ally), flag(pet)));
            }
        }
        Self { rows }
    }

    fn row(&self, skill: u16) -> Option<(bool, bool)> {
        self.rows.get(&skill).copied()
    }

    /// (any of `hands` has `TargetAlly`, any has `TargetPet`).
    pub fn hands(&self, hands: [Option<u16>; 2]) -> (bool, bool) {
        hands.into_iter().flatten().filter_map(|s| self.row(s)).fold((false, false), |a, r| (a.0 || r.0, a.1 || r.1))
    }
}

impl SkillCosts {
    /// The same skills.txt text's friendly target flags.
    pub fn with_friendly_targets(mut self, text: &str) -> Self {
        self.friendly = FriendlyTargets::parse(text);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendlyAim {
    Player { id: u32, generation: u32 },
    OwnedPet { actor: crate::monster_view::ActorKey, assignment: u64 },
    WarlockMinion { actor: crate::monster_view::ActorKey, owner: crate::world::SkillOwner },
}

impl FriendlyAim {
    pub fn unit(self) -> (u8, u32) {
        match self {
            Self::Player { id, .. } => (0, id),
            Self::OwnedPet { actor, .. } | Self::WarlockMinion { actor, .. } => (UNIT_MONSTER, actor.id.0),
        }
    }

    pub fn allowed(self, costs: Option<&SkillCosts>, skill: u16, hand: CastHand) -> bool {
        let Some(costs) = costs else { return false };
        // trust installed skills.txt TargetAlly / TargetPet rows (Enchant 52, Holy Bolt 101,
        // Unsummon 3, etc.) instead of hardcoding a subset.
        costs.row(skill).is_some_and(|row| hand == CastHand::Right || row.leftskill)
            && costs.friendly.row(skill).is_some_and(|(ally, pet)| match self {
                Self::Player { .. } => ally,
                Self::OwnedPet { .. } => pet,
                Self::WarlockMinion { .. } => pet && skill == 381 && super::warlock_unit_skill(skill) && hand == CastHand::Right,
            })
    }
}

/// A physical friendly cast press is scoped to the drawn placement and its selected own skill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FriendlyPointerCast {
    pub hand: CastHand,
    pub skill: u16,
    pub target: FriendlyAim,
    pub world: crate::world_feed::WorldIdentity,
    pub placement_epoch: u64,
    pub stand: bool,
}

impl FriendlyPointerCast {
    pub fn matches(self, world: Option<crate::world_feed::WorldIdentity>, skill: Option<u16>, source: Option<u32>) -> bool {
        world == Some(self.world) && skill == Some(self.skill) && source.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;

    fn skills_with(entries: &[(u16, u8)]) -> LocalSkills {
        let mut b = vec![0x94, entries.len() as u8, 2, 0, 0, 0];
        for (s, l) in entries {
            b.extend(s.to_le_bytes());
            b.push(*l);
        }
        let (packet, _) = d2_gs::d2gs::decode_world(&b).unwrap().unwrap();
        let mut skills = LocalSkills::new();
        skills.set_player(2, 1);
        let d2_gs::d2gs::WorldEvent::Skill(p) = packet else { panic!("{packet:?}") };
        skills.on_packet(&p);
        skills
    }

    #[test]
    fn ally_aim_installed_rows_guard_and_encode_typed_unit_presses() {
        let installed = std::env::var_os("D2R_ALLY_AIM_SKILLS").map(|path| std::fs::read_to_string(path).unwrap())
            .or_else(|| {
                let files = d2r_assets::gamefiles::active()
                    .or_else(|| d2r_assets::gamefiles::init_from_env().ok().flatten())?;
                let bytes = d2r_assets::item_catalog::CatalogFiles::read(files, SKILLS).ok()?;
                Some(String::from_utf8_lossy(&bytes).into_owned())
            });
        let text = installed.unwrap_or_else(|| {
            let headings = "skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\tTargetAlly\tTargetPet";
            let rows: String = (0..=101).map(|id| {
                let targets = u8::from(matches!(id, 52 | 101));
                format!("skill{id}\t{id}\t{}\t0\t0\t0\t0\t0\t0\t{}\t{targets}\t{targets}\n", u8::from(id != 52), u8::from(id == 52))
            }).collect();
            format!("{headings}\n{rows}")
        });
        let costs = SkillCosts::parse(&text).unwrap().with_friendly_targets(&text);
        let skills = skills_with(&[(36, 1), (52, 1), (101, 1)]);
        let player = FriendlyAim::Player { id: 42, generation: 1 };
        let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(42), spawn: 1 };
        let pet = FriendlyAim::OwnedPet { actor, assignment: 2 };
        let origin = Position { x: 90, y: 120 };
        let point = Position { x: 99, y: 121 };
        let unit_at = |unit_type, id| (matches!(unit_type, 0 | 1) && id == 42).then_some(point);
        let facts = |skill| CastFacts { player: Some(2), position: Some(origin), left_skill: Some(skill),
            right_skill: Some(skill), mana: Some(100), skills: &skills, unit_at: &unit_at, in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2] };
        let guard = CastGuard::new(Some(costs.clone()));
        for (skill, hand, stand, opcode) in [
            (52, CastHand::Right, false, 0x0d), (52, CastHand::Right, true, 0x0e),
            (101, CastHand::Right, false, 0x0d), (101, CastHand::Left, false, 0x06),
            (101, CastHand::Left, true, 0x07),
        ] {
            for (recipient, kind) in [(player, 0), (pet, 1)] {
                let planned = guard.plan(&facts(skill), hand, CastAim::Friendly(recipient), stand).unwrap();
                assert_eq!(planned.command.encode(), [opcode, kind, 0, 0, 0, 42, 0, 0, 0]);
                assert_eq!(planned.target_subtile, [99., 121.]);
            }
        }
        assert_eq!(guard.plan(&facts(52), CastHand::Left, CastAim::Friendly(player), false), Err(CastRefusal::NotLeftSkill(52)));
        assert_eq!(guard.plan(&facts(36), CastHand::Right, CastAim::Friendly(player), false), Err(CastRefusal::FriendlyTarget(36)));
        assert_eq!(CastGuard::default().plan(&facts(52), CastHand::Right, CastAim::Friendly(pet), false), Err(CastRefusal::FriendlyTarget(52)));
        // A table without the target columns offers no friendly aim.
        let bare = CastGuard::new(Some(SkillCosts::parse(&text).unwrap()));
        assert_eq!(bare.plan(&facts(52), CastHand::Right, CastAim::Friendly(player), false), Err(CastRefusal::FriendlyTarget(52)));
        // A held repeat never carries a friendly recipient.
        assert_eq!(guard.plan_pointer_hold(&facts(101), PointerHoldKind::RightFireBolt, CastAim::Friendly(player), false, CastRepeat::Held),
            Err(CastRefusal::FriendlyTarget(101)));
        let missing = CastFacts { unit_at: &|_, _| None, ..facts(101) };
        assert_eq!(guard.plan(&missing, CastHand::Left, CastAim::Friendly(pet), true), Err(CastRefusal::UnknownUnit(42)));
        assert_eq!(guard.plan(&facts(101), CastHand::Right, CastAim::Point { x: 99, y: 121 }, false).unwrap().command.opcode(), 0x0c);
        // The installed rows: Enchant right only, Holy Bolt either hand, both on players and pets.
        assert!(player.allowed(Some(&costs), 52, CastHand::Right) && pet.allowed(Some(&costs), 52, CastHand::Right));
        assert!(!player.allowed(Some(&costs), 52, CastHand::Left));
        assert!(player.allowed(Some(&costs), 101, CastHand::Left) && pet.allowed(Some(&costs), 101, CastHand::Left));
    }
}
