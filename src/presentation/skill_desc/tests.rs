use super::*;
use crate::presentation::skill_hover_damage::{SkillHoverDamageTable, SkillHoverInputs};
use d2r_ui::assets::GameReader;
use d2_gs::skill_packets::{LocalSkills, SkillEntry, SkillPacket};

fn installed() -> (GameReader, SkillDescTable) {
    d2r_assets::gamefiles::require();
    let reader = GameReader::new().unwrap_or_else(|e| panic!("the installed game files: {e}"));
    let table = SkillDescTable::load(&reader).expect("installed skill description tables");
    (reader, table)
}

/// Sorceress with Blizzard base 20 (+2), Ice Bolt 20, Ice Blast 20 and Glacial Spike 19.
fn ref_sorceress() -> LocalSkills {
    let mut skills = LocalSkills::new();
    skills.set_player(7, 1);
    let hard = [(59u16, 20u8), (39, 20), (45, 20), (55, 19), (40, 1), (50, 1), (65, 1)];
    skills.on_packet(&SkillPacket::List {
        unit_id: 7,
        entries: hard.iter().map(|&(skill, hard)| SkillEntry { skill, hard }).collect(),
    });
    for (skill, hard) in hard {
        skills.on_packet(&SkillPacket::Update { unit_type: 0, unit_id: 7, skill, hard, bonus: 2, remove: false });
    }
    skills
}

fn texts(lines: &[TipLine]) -> Vec<&str> {
    lines.iter().map(|l| l.text.as_str()).collect()
}

#[test]
fn fill_formats_like_the_captures() {
    assert_eq!(fill("Casting Delay: %d seconds", &[Arg::Num(45.0 / 25.0)]), "Casting Delay: 1.8 seconds");
    assert_eq!(fill("Mana Cost: %d", &[Arg::Num(44.0)]), "Mana Cost: 44");
    assert_eq!(fill("%s: %+d%% Cold Damage per Level", &[Arg::Text("Ice Bolt"), Arg::Num(5.0)]), "Ice Bolt: +5% Cold Damage per Level");
    assert_eq!(fill("Cold Damage: %d-%d", &[Arg::Num(2607.0), Arg::Num(2808.0)]), "Cold Damage: 2607-2808");
    assert_eq!(fill("%d", &[Arg::Num(-2.0)]), "-2");
    assert_eq!(fill("%d", &[Arg::Num(3.0 / 9.0)]), "0.3");
    assert_eq!(fill("%2$s: %1$+d", &[Arg::Num(5.0), Arg::Text("Bonus")]), "Bonus: +5");
    assert_eq!(fill("Delay: %.1f s / %03.2f s", &[Arg::Num(2.0), Arg::Num(1.25)]), "Delay: 2.0 s / 1.25 s");
    assert_eq!(fill("Val: %-4i / %#u / %f", &[Arg::Num(7.0), Arg::Num(9.0), Arg::Num(1.5)]), "Val: 7 / 9 / 1.5");
    assert_eq!(fill("50% damage", &[Arg::Num(99.0)]), "50% damage");
    assert_eq!(fill("Pad: % d!", &[Arg::Num(7.0)]), "Pad:  7!");
}

#[test]
fn level_bands_apply_each_increment_at_its_threshold() {
    let lev = [1, 2, 3, 4, 5];
    assert_eq!(bonus_by_level(1, &lev), 0);
    assert_eq!(bonus_by_level(8, &lev), 7);
    assert_eq!(bonus_by_level(16, &lev), 7 + 16);
    assert_eq!(bonus_by_level(22, &lev), 7 + 16 + 18);
    assert_eq!(bonus_by_level(28, &lev), 7 + 16 + 18 + 24);
    assert_eq!(bonus_by_level(30, &lev), 7 + 16 + 6 * 7 + 10);
    assert_eq!(diminishing(1, 10, 80), 10 + 70 * (110 / 7) / 100);
    assert_eq!(diminishing(200, 10, 80), 80);
}

#[test]
fn blizzard_tree_tooltip_matches_ref_26() {
    let (_, table) = installed();
    let inputs = SkillDescInputs::confirmed(&ref_sorceress(), [Some(0); 4], Some(99)).unwrap();
    assert_eq!(inputs.ranks[&59], DescRank { hard: Some(20), effective: Some(22) });
    let lines = table.lines(&inputs, 59, TipKind::Tree).unwrap();
    assert_eq!(texts(&lines), [
        "Blizzard",
        "summons massive shards of ice to destroy your enemies",
        "Maximum Level Reached",
        "",
        "Casting Delay: 1.8 seconds",
        "Duration: 4 seconds",
        "",
        "Current Skill Level: 22 (Base: 20)",
        "Cold Damage: 2607-2808",
        "Mana Cost: 44",
        "",
        "Blizzard Receives Bonuses From:",
        "Ice Bolt: +5% Cold Damage per Level",
        "Ice Blast: +5% Cold Damage per Level",
        "Glacial Spike: +5% Cold Damage per Level",
    ]);
    assert_eq!(lines[0].tint, Tint::Set);
    assert_eq!(lines[1].tint, Tint::Red);
    assert_eq!(lines[11].tint, Tint::Set, "function 40 colour 2 (green)");
    assert_eq!(lines[12].tint, Tint::Red);
}

/// The server reports a skill's effective rank (0x21) only after it changes, so the
/// synergy skills often have a hard rank only. `skill('X'.blvl)` reads the hard rank and still resolves.
#[test]
fn synergies_need_only_the_hard_rank() {
    let (_, table) = installed();
    let mut inputs = SkillDescInputs::confirmed(&ref_sorceress(), [Some(0); 4], Some(99)).unwrap();
    for id in [39u16, 45, 55] {
        inputs.ranks.get_mut(&id).unwrap().effective = None;
    }
    let lines = table.lines(&inputs, 59, TipKind::Tree).unwrap();
    assert!(texts(&lines).contains(&"Cold Damage: 2607-2808"), "{:?}", texts(&lines));
}

#[test]
fn blizzard_bar_tooltip_matches_ref_27() {
    let (_, table) = installed();
    let inputs = SkillDescInputs::confirmed(&ref_sorceress(), [Some(0); 4], Some(99)).unwrap();
    let lines = table.lines(&inputs, 59, TipKind::Bar).unwrap();
    assert_eq!(texts(&lines), [
        "Blizzard",
        "",
        "summons massive shards of ice to destroy your enemies",
        "",
        "Current Skill Level: 22",
        "Casting Delay: 1.8 seconds",
        "Duration: 4 seconds",
        "Cold Damage: 2607-2808",
        "Mana Cost: 44",
    ]);
    assert!(lines.iter().all(|l| l.tint == Tint::Default));
}

#[test]
fn tome_of_identify_matches_ref_28() {
    let (_, table) = installed();
    let inputs = SkillDescInputs::default();
    let lines = table.lines(&inputs, 218, TipKind::Item { rank: None, quantity: Some(2) }).unwrap();
    assert_eq!(texts(&lines), [
        "Tome of Identify",
        "",
        "identify a magic item's properties",
        "",
        "Quantity: 2 of 20",
    ]);
}

#[test]
fn unlearned_skill_shows_required_level_and_next_level() {
    let (_, table) = installed();
    let inputs = SkillDescInputs::confirmed(&ref_sorceress(), [Some(0); 4], Some(99)).unwrap();
    // Frozen Orb (64): absent from the complete list = rank 0.
    let lines = table.lines(&inputs, 64, TipKind::Tree).unwrap();
    let text = texts(&lines);
    assert!(text.contains(&"Required Level: 30"), "{text:?}");
    assert!(!text.iter().any(|t| t.starts_with("Current Skill Level")), "{text:?}");
    let next = text.iter().position(|t| *t == "Next Level").expect("next level block");
    assert!(text[next + 1..].iter().any(|t| t.starts_with("Cold Damage: ")), "{text:?}");
    assert!(lines.iter().skip(1).all(|l| l.tint != Tint::Red), "learnable at level 99: white body");
}

#[test]
fn fire_wall_uses_hard_synergies_before_mastery_and_dps_conversion() {
    let (reader, table) = installed();
    let skills = Tsv::parse(&reader.read(SKILLS).unwrap());
    let desc = Tsv::parse(&reader.read(SKILLDESC).unwrap());
    let fallback = SkillHoverDamageTable::parse(&skills, &desc);
    let mut hero = LocalSkills::new();
    hero.set_player(7, 1);
    hero.on_packet(&SkillPacket::List {
        unit_id: 7,
        entries: [(FIRE_WALL, 1), (37, 5), (41, 7)].map(|(skill, hard)| SkillEntry { skill, hard }).to_vec(),
    });
    hero.on_packet(&SkillPacket::Update { unit_type: 0, unit_id: 7, skill: FIRE_WALL, hard: 1, bonus: 0, remove: false });
    for (mastery, bounds, next) in [(0, [89, 118], [142, 172]), (37, [121, 162], [195, 236])] {
        let inputs = SkillDescInputs::confirmed(&hero, [Some(mastery); 4], None).unwrap();
        let hover = SkillHoverInputs::confirmed(&hero, || [Some(mastery); 3]).unwrap();
        assert_eq!(fallback.row(FIRE_WALL, &hover).unwrap().bounds, bounds);
        let rate = |[min, max]: [u32; 2]| format!("Average Fire Damage: {min}-{max} per second");
        for (kind, expected) in [(TipKind::Tree, vec![rate(bounds), rate(next)]), (TipKind::Bar, vec![rate(bounds)])] {
            let lines = table.lines(&inputs, FIRE_WALL, kind).unwrap();
            let actual: Vec<_> = texts(&lines).into_iter().filter(|s| s.starts_with("Average Fire Damage:")).collect();
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn installed_channel_bar_requires_a_positive_effective_rank() {
    let (_, table) = installed();
    let template = table.text("StrSkillManaCostPerSecond").unwrap();
    let pattern = fill(template, &[Arg::Text("{cost}")]);
    let (prefix, suffix) = pattern.split_once("{cost}").expect("per-second cost placeholder");
    let is_cost = |line: &str| line.starts_with(prefix) && line.ends_with(suffix);
    for (id, above_cap) in [(41, 10), (230, 10), (382, 16)] {
        let mut inputs = SkillDescInputs::default();
        // One trained point with bonuses beyond the training cap of twenty.
        inputs.ranks.insert(id, DescRank { hard: Some(1), effective: Some(33) });
        let ranked = table.lines(&inputs, id, TipKind::Bar).unwrap();
        let expected = fill(template, &[Arg::Num(f64::from(above_cap))]);
        let costs: Vec<_> = texts(&ranked).into_iter().filter(|s| is_cost(s)).collect();
        assert_eq!(costs, [expected.as_str()], "skill {id}: {ranked:?}");
        let title = &ranked[0].text;
        assert!(!title.is_empty());

        for rank in [
            None,
            Some(DescRank { hard: Some(1), effective: None }),
            Some(DescRank { hard: Some(0), effective: Some(0) }),
        ] {
            let mut state = SkillDescInputs::default();
            if let Some(r) = rank {
                state.ranks.insert(id, r);
            }
            let lines = table.lines(&state, id, TipKind::Bar).unwrap();
            assert_eq!(&lines[0].text, title);
            assert!(!texts(&lines).into_iter().any(is_cost), "skill {id} {rank:?}: {lines:?}");
        }
    }
}

#[test]
fn installed_channel_costs_scale_with_effective_rank() {
    let (_, table) = installed();
    let template = table.text("StrSkillManaCostPerSecond").unwrap();
    // Inferno, Arctic Blast and Bind Demon first increase at effective rank 3.
    for (id, initial, at_twenty) in [(41, 4, 8), (230, 4, 8), (382, 9, 13)] {
        let mut inputs = SkillDescInputs::default();
        assert_eq!(table.eval_text(&inputs, id, 0, "mps").unwrap(), 0);
        for (rank, cost) in [(1, initial), (2, initial), (3, initial + 1), (20, at_twenty)] {
            inputs.ranks.insert(id, DescRank { hard: Some(1), effective: Some(rank) });
            let expected = fill(template, &[Arg::Num(f64::from(cost))]);
            let lines = table.lines(&inputs, id, TipKind::Bar).unwrap();
            assert!(texts(&lines).contains(&expected.as_str()), "skill {id} rank {rank}: {lines:?}");
        }
    }
}

#[test]
fn elemental_ranges_agree_with_the_sorceress_hover_table() {
    let (reader, table) = installed();
    let skills_txt = reader.read(SKILLS).unwrap();
    let desc_txt = reader.read(SKILLDESC).unwrap();
    let hover = SkillHoverDamageTable::parse(&Tsv::parse(&skills_txt), &Tsv::parse(&desc_txt));
    let mut skills = LocalSkills::new();
    skills.set_player(7, 1);
    let ids: Vec<u16> = (36..=65).collect();
    skills.on_packet(&SkillPacket::List {
        unit_id: 7,
        entries: ids.iter().map(|&skill| SkillEntry { skill, hard: (skill % 20 + 1) as u8 }).collect(),
    });
    for &skill in &ids {
        skills.on_packet(&SkillPacket::Update { unit_type: 0, unit_id: 7, skill, hard: (skill % 20 + 1) as u8, bonus: 3, remove: false });
    }
    let mastery = [Some(25), Some(40), Some(15)];
    let hover_inputs = SkillHoverInputs::confirmed(&skills, || mastery).unwrap();
    let inputs = SkillDescInputs::confirmed(&skills, [mastery[0], mastery[1], mastery[2], Some(0)], Some(99)).unwrap();
    let mut compared = 0;
    let mut rate_skills = Vec::new();
    for id in ids {
        let Some(row) = hover.row(id, &hover_inputs) else { continue };
        let level = i64::from(inputs.ranks[&id].effective.unwrap());
        let expected = if matches!(id, 41 | FIRE_WALL) {
            let skill = table.by_id[&id];
            let description = &table.descs[table.skills[skill].desc.unwrap()];
            let line = description.desc.iter().find(|line| {
                line.func == 75 && line.texta.eq_ignore_ascii_case(row.key)
            }).expect("installed per-second description row");
            let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
            rate_skills.push(id);
            [line.calca.as_ref().unwrap(), line.calcb.as_ref().unwrap()]
                .map(|operand| eval.expr(operand, skill, level).unwrap())
        } else {
            ["enma", "exma"].map(|operand| table.eval_text(&inputs, id, level, operand).unwrap())
        };
        assert_eq!(expected, row.bounds.map(i64::from), "skill {id}");
        compared += 1;
    }
    assert_eq!(rate_skills, [41, FIRE_WALL]);
    assert!(compared >= 15, "{compared}");
}

#[test]
fn every_installed_description_line_resolves_or_is_listed() {
    let (_, table) = installed();
    // A level 30 character with every skill at 10: count the lines each function drops.
    let inputs = SkillDescInputs {
        ranks: table.skills.iter().map(|s| (s.id, DescRank { hard: Some(10), effective: Some(10) })).collect(),
        mastery: [Some(0); 4],
        level: Some(30),
        ..Default::default()
    };
    let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
    let (mut shown, mut hidden, mut dropped) = (0, 0, Vec::new());
    for (i, skill) in table.skills.iter().enumerate() {
        let Some(d) = skill.desc else { continue };
        let desc = &table.descs[d];
        for line in desc.desc.iter().chain(&desc.dsc2).chain(&desc.dsc3) {
            if line.func == 56 {
                continue;
            }
            match table.line_outcome(&eval, i, 10, line, Tint::Default) {
                LineOutcome::Shown(_) => shown += 1,
                LineOutcome::Hidden => hidden += 1,
                LineOutcome::Unresolved => dropped.push((skill.id, line.func)),
            }
        }
    }
    let unexpected: Vec<_> = dropped.iter().filter(|(_, f)| [18, 36, 40, 41, 74, 75, 76, 77, 78, 79].contains(f)).collect();
    let mut by_func = std::collections::BTreeMap::new();
    for (_, f) in &dropped {
        *by_func.entry(*f).or_insert(0) += 1;
    }
    eprintln!("coverage: {shown} shown, {hidden} hidden, {} dropped by function {by_func:?}, unexpected {unexpected:?}", dropped.len());
    // Supported functions may still drop a line on an UNRESOLVED input: the fractional literal `-6.25`
    // (Inferno Sentry) and the two unbalanced formulas on Summon Defiler.
    assert!(shown >= 1497, "{shown}");
    assert!(hidden >= 2, "threshold-gated lines hidden at rank 10: {hidden}");
    assert!(unexpected.len() <= 3, "{} of {shown} supported lines unresolved: {unexpected:?}", unexpected.len());
}

#[test]
fn installed_warlock_tooltips_resolve_damage_radius_and_synergies() {
    let (_, table) = installed();
    let mut skills = LocalSkills::new();
    skills.set_player(7, 7);
    let ids: Vec<u16> = (373..=402).collect();
    skills.on_packet(&SkillPacket::List {
        unit_id: 7,
        entries: ids.iter().map(|&skill| SkillEntry { skill, hard: 10 }).collect(),
    });
    for &skill in &ids {
        skills.on_packet(&SkillPacket::Update {
            unit_type: 0,
            unit_id: 7,
            skill,
            hard: 10,
            bonus: 0,
            remove: false,
        });
    }
    let inputs = SkillDescInputs::confirmed(&skills, [Some(0); 4], Some(50)).unwrap();
    for &id in &ids {
        let lines = table.lines(&inputs, id, TipKind::Tree).unwrap_or_else(|| panic!("warlock skill {id} missing tooltip"));
        assert!(!lines.is_empty(), "warlock skill {id} empty tooltip");
    }
    // 382 Bind Demon: ln43 damage bonus and func 79 Death Mark synergy.
    let bind_lines = table.lines(&inputs, 382, TipKind::Tree).unwrap();
    let bind = texts(&bind_lines);
    assert!(bind.iter().any(|l| l.contains("275") && l.contains("Damage")), "382 missing ln43 damage: {bind:?}");
    assert!(bind.iter().any(|l| l.contains("Death Mark") && l.contains("+1%") && l.contains("Chance to Bind")), "382 missing func 79 synergy: {bind:?}");

    // 385/386/389 Hexes: func 79 Eldritch Blast duration synergy (+0.2 seconds per level).
    for id in [385u16, 386, 389] {
        let hex_lines = table.lines(&inputs, id, TipKind::Tree).unwrap();
        let hex = texts(&hex_lines);
        assert!(hex.iter().any(|l| l.contains("Eldritch Blast") && l.contains("+0.2")), "{id} missing func 79 synergy: {hex:?}");
    }

    // 395 Miasma Bolt & 399 Miasma Chains: m1nm/m1xm average magic DPS and Enhanced Entropy radius.
    for id in [395u16, 399] {
        let tip_lines = table.lines(&inputs, id, TipKind::Tree).unwrap();
        let tip = texts(&tip_lines);
        assert!(tip.iter().any(|l| l.starts_with("Average Magic Damage:") && l.ends_with("per second")), "{id} missing m1nm/m1xm DPS: {tip:?}");
        assert!(tip.iter().any(|l| l.contains("Miasma Radius: 4 Yards")), "{id} missing miss.rad: {tip:?}");
    }

    // 402 Abyss: (m1nm*25)/par1 DPS and sksrc('Enhanced Entropy'.lvl) radius (7 + 10/5 = 9 yards).
    let abyss_lines = table.lines(&inputs, 402, TipKind::Tree).unwrap();
    let abyss = texts(&abyss_lines);
    assert!(abyss.iter().any(|l| l.starts_with("Average Magic Damage:") && l.ends_with("per second")), "402 missing m1nm/m1xm DPS: {abyss:?}");
    assert!(abyss.iter().any(|l| l.contains("Radius: 9 yards")), "402 missing sksrc miss.rad: {abyss:?}");
}



/// sorc-skills2 (CL1.skill-37 / 61 / 63 / 65): the Sorceress passives' tree tooltips resolve from the installed
/// tables. Their one skilldesc line (descline 74, desccalca `ln12`) is the skills.txt passive value
/// `Param1 + (lvl - 1) * Param2` (installed rows: Warmth `manarecoverybonus` 30/12, Fire Mastery
/// `passive_fire_mastery` 30/7, Lightning Mastery `passive_ltng_mastery` 50/12, Cold Mastery `passive_cold_pierce`
/// 20/5), at the current rank (19) and at the next one (20). Nothing to draw in the world: these skills have no cast.
#[test]
fn sorceress_passive_tooltips_use_the_installed_ln12_values() {
    let (_, table) = installed();
    let mut skills = LocalSkills::new();
    skills.set_player(7, 1);
    // At hard rank 20, "Maximum Level Reached" replaces the Next Level block. Use rank 19 here.
    let hard = [(36u16, 20u8), (37, 19), (61, 19), (63, 19), (65, 19)];
    skills.on_packet(&SkillPacket::List { unit_id: 7, entries: hard.iter().map(|&(skill, hard)| SkillEntry { skill, hard }).collect() });
    for (skill, hard) in hard {
        skills.on_packet(&SkillPacket::Update { unit_type: 0, unit_id: 7, skill, hard, bonus: 0, remove: false });
    }
    let inputs = SkillDescInputs::confirmed(&skills, [Some(0); 4], Some(99)).unwrap();
    // (skill, Param1, Param2) from the installed skills.txt rows named above.
    for (skill, p1, p2) in [(37u16, 30, 12), (61, 30, 7), (63, 50, 12), (65, 20, 5)] {
        let lines = table.lines(&inputs, skill, TipKind::Tree).unwrap_or_else(|| panic!("skill {skill}: no tooltip"));
        let text = texts(&lines);
        eprintln!("passive {skill} tree tooltip: {text:?}");
        assert!(text.contains(&"Current Skill Level: 19"), "{skill}: {text:?}");
        let (now, next) = (p1 + 18 * p2, p1 + 19 * p2);
        let at = text.iter().position(|t| *t == "Current Skill Level: 19").unwrap();
        let has = |from: usize, v: i32| text[from..].iter().any(|t| t.contains(&v.to_string()));
        assert!(has(at + 1, now), "{skill}: rank 19 value {now} missing: {text:?}");
        let n = text.iter().position(|t| *t == "Next Level").unwrap_or_else(|| panic!("{skill}: no Next Level: {text:?}"));
        assert!(has(n + 1, next), "{skill}: rank 20 value {next} missing: {text:?}");
    }
}

/// Druid Lycanthropy (224) passive tooltip and Werewolf (223) / Werebear (228) duration & life bonus scaling
/// across learned ranks and item-granted (hard = 0, effective > 0) ranks from installed skills.txt / skilldesc.txt.
#[test]
fn lycanthropy_and_shapeshift_tooltips_resolve_duration_and_life_bonuses() {
    let (_, table) = installed();
    let druid_inputs = |lycan_hard: u8, lycan_eff: u16| -> SkillDescInputs {
        let mut ranks = BTreeMap::new();
        ranks.insert(223, DescRank { hard: Some(1), effective: Some(1) });
        ranks.insert(228, DescRank { hard: Some(1), effective: Some(1) });
        if lycan_hard > 0 || lycan_eff > 0 {
            ranks.insert(224, DescRank { hard: Some(lycan_hard), effective: Some(lycan_eff) });
        }
        SkillDescInputs { ranks, mastery: [Some(0); 4], level: Some(30), ..Default::default() }
    };

    // Rank 0 Lycanthropy: Werewolf 40 s / +25% life, Werebear 40 s / +75% life.
    let r0 = druid_inputs(0, 0);
    let wolf0 = table.lines(&r0, 223, TipKind::Tree).unwrap();
    let wolf0_t = texts(&wolf0);
    assert!(wolf0_t.contains(&"Duration: 40 seconds"), "{wolf0_t:?}");
    assert!(wolf0_t.contains(&"Max Life: +25%"), "{wolf0_t:?}");
    let bear0 = table.lines(&r0, 228, TipKind::Tree).unwrap();
    let bear0_t = texts(&bear0);
    assert!(bear0_t.contains(&"Duration: 40 seconds"), "{bear0_t:?}");
    assert!(bear0_t.contains(&"Max Life: +75%"), "{bear0_t:?}");

    // Rank 1 Lycanthropy: Lycanthropy shows +20% life / +40 s (Next: +25% / +60 s);
    // Werewolf 80 s / +45% life; Werebear 80 s / +95% life.
    let r1 = druid_inputs(1, 1);
    let lyc1 = table.lines(&r1, 224, TipKind::Tree).unwrap();
    let lyc1_t = texts(&lyc1);
    assert!(lyc1_t.contains(&"Max Life: +20%"), "{lyc1_t:?}");
    assert!(lyc1_t.contains(&"Duration: +40 seconds"), "{lyc1_t:?}");
    assert!(lyc1_t.contains(&"Max Life: +25%"), "{lyc1_t:?}");
    assert!(lyc1_t.contains(&"Duration: +60 seconds"), "{lyc1_t:?}");
    let wolf1 = table.lines(&r1, 223, TipKind::Tree).unwrap();
    assert!(texts(&wolf1).contains(&"Duration: 80 seconds"), "{:?}", texts(&wolf1));
    assert!(texts(&wolf1).contains(&"Max Life: +45%"), "{:?}", texts(&wolf1));
    let bear1 = table.lines(&r1, 228, TipKind::Tree).unwrap();
    assert!(texts(&bear1).contains(&"Duration: 80 seconds"), "{:?}", texts(&bear1));
    assert!(texts(&bear1).contains(&"Max Life: +95%"), "{:?}", texts(&bear1));

    // Rank 5 Lycanthropy (e.g. hard 0 + item-granted 5): Werewolf 160 s / +65% life, Werebear 160 s / +115% life.
    let r5_item = druid_inputs(0, 5);
    let lyc5 = table.lines(&r5_item, 224, TipKind::Tree).unwrap();
    let lyc5_t = texts(&lyc5);
    assert!(lyc5_t.contains(&"Current Skill Level: 5 (Base: 0)"), "{lyc5_t:?}");
    assert!(lyc5_t.contains(&"Max Life: +40%"), "{lyc5_t:?}");
    assert!(lyc5_t.contains(&"Duration: +120 seconds"), "{lyc5_t:?}");
    let wolf5 = table.lines(&r5_item, 223, TipKind::Tree).unwrap();
    assert!(texts(&wolf5).contains(&"Duration: 160 seconds"), "{:?}", texts(&wolf5));
    assert!(texts(&wolf5).contains(&"Max Life: +65%"), "{:?}", texts(&wolf5));
    let bear5 = table.lines(&r5_item, 228, TipKind::Tree).unwrap();
    assert!(texts(&bear5).contains(&"Duration: 160 seconds"), "{:?}", texts(&bear5));
    assert!(texts(&bear5).contains(&"Max Life: +115%"), "{:?}", texts(&bear5));
}

#[test]
fn installed_conditional_affixes_dm78_zero_fire_golem_and_consume_resolve() {
    let (_, table) = installed();

    // dm78 returns 0 at rank 0 (consistent with all other dmXY codes), avoiding stale p(6) on unlearned Blood Oath.
    let zero_inputs = SkillDescInputs { ranks: BTreeMap::new(), mastery: [Some(0); 4], level: Some(30), ..Default::default() };
    assert_eq!(table.eval_text(&zero_inputs, 378, 0, "dm78").unwrap(), 0);
    assert!(table.eval_text(&zero_inputs, 378, 1, "dm78").unwrap() > 0);

    // Warlock Bind Demon (382) threshold-gated affixes (lvl/5, lvl/10, lvl/15, lvl/20) appear only once unlocked.
    let bind_at = |lvl: u16| -> Vec<String> {
        let mut ranks = BTreeMap::new();
        ranks.insert(382, DescRank { hard: Some(lvl.min(20) as u8), effective: Some(lvl) });
        let inputs = SkillDescInputs { ranks, mastery: [Some(0); 4], level: Some(50), ..Default::default() };
        table.lines(&inputs, 382, TipKind::Tree).unwrap().into_iter().map(|l| l.text).collect()
    };
    let b1 = bind_at(1);
    assert!(!b1.iter().any(|l| l.contains("Extra Strong") || l.contains("Extra Fast")), "rank 1 must hide lvl 5+ affixes: {b1:?}");
    let b10 = bind_at(10);
    assert!(b10.iter().any(|l| l.contains("Extra Strong")), "rank 10 shows lvl 5 affix: {b10:?}");
    assert!(b10.iter().any(|l| l.contains("Extra Fast")), "rank 10 shows lvl 10 affix: {b10:?}");
    assert!(!b10.iter().any(|l| l.contains("Spectral Hit")), "rank 10 hides lvl 15 affix: {b10:?}");
    let b20 = bind_at(20);
    assert!(b20.iter().any(|l| l.contains("Spectral Hit")), "rank 20 shows lvl 15 affix: {b20:?}");

    // Necromancer Skeleton Mastery (69): Magi missile damage line (StrSkill43) is hidden at rank 1 and shown at rank 2,
    // while Magi life (StrSkill96) is shown from rank 1.
    let sm_at = |lvl: u16| -> Vec<String> {
        let mut ranks = BTreeMap::new();
        ranks.insert(69, DescRank { hard: Some(lvl as u8), effective: Some(lvl) });
        let inputs = SkillDescInputs { ranks, mastery: [Some(0); 4], level: Some(50), ..Default::default() };
        table.lines(&inputs, 69, TipKind::Bar).unwrap().into_iter().map(|l| l.text).collect()
    };
    let magi_missile = table.text("StrSkill43").expect("StrSkill43");
    let sm1 = sm_at(1);
    let sm2 = sm_at(2);
    assert!(!sm1.iter().any(|l| l == magi_missile), "rank 1 must hide {magi_missile:?}: {sm1:?}");
    assert!(sm2.iter().any(|l| l == magi_missile), "rank 2 must show {magi_missile:?}: {sm2:?}");

    // Necromancer Fire Golem (94): descfunc 41 renders Fire Damage range.
    let mut fg_ranks = BTreeMap::new();
    fg_ranks.insert(94, DescRank { hard: Some(10), effective: Some(10) });
    let fg_inputs = SkillDescInputs { ranks: fg_ranks, mastery: [Some(0); 4], level: Some(50), ..Default::default() };
    let fg = table.lines(&fg_inputs, 94, TipKind::Bar).unwrap();
    assert!(texts(&fg).iter().any(|l| l.starts_with("Fire Damage:")), "{:?}", texts(&fg));

    // Warlock Consume (381): descfunc 78 renders the unconsumed demon hint line.
    let mut consume_ranks = BTreeMap::new();
    consume_ranks.insert(381, DescRank { hard: Some(10), effective: Some(10) });
    let consume_inputs = SkillDescInputs { ranks: consume_ranks, mastery: [Some(0); 4], level: Some(50), ..Default::default() };
    let consume = table.lines(&consume_inputs, 381, TipKind::Tree).unwrap();
    assert!(texts(&consume).iter().any(|l| l.contains("Summon or Bind a demon")), "{:?}", texts(&consume));
}

fn make_tsv(header: &[&str], rows: &[&[&str]]) -> Tsv {
    let mut buf = header.join("\t");
    buf.push('\n');
    for row in rows {
        buf.push_str(&row.join("\t"));
        buf.push('\n');
    }
    Tsv::parse(buf.as_bytes())
}

fn string_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect()
}

fn base_ui_strings() -> HashMap<String, String> {
    string_map(&[
        ("StrSkill1", "Next Level"),
        ("StrSkill2", "Current Skill Level: %d"),
        ("StrSkill3", "Mana Cost: %d"),
        ("StrSkill4", "Damage: %d-%d"),
        ("StrSkill5", "Fire Damage: %d-%d"),
        ("StrSkill6", "Cold Damage: %d-%d"),
        ("StrSkill7", "Lightning Damage: %d-%d"),
        ("StrSkill8", "Poison Damage: %d-%d"),
        ("StrSkill10", "To Attack Rating: %+d%%"),
        ("StrSkill13", "Cold Length: %d seconds"),
        ("StrSkill14", "Poison Length: "),
        ("StrSkill15", " second"),
        ("StrSkill16", " seconds"),
        ("StrSkill18", "Radius: %d yards"),
        ("StrSkill20", "Duration: "),
        ("StrSkill23", " percent"),
        ("StrSkill26", " yards"),
        ("StrSkill27", "%d bolts"),
        ("ItemStats1i", "Quantity: %d of %d"),
        ("StrSkill34", "Mana Cost: %d per second"),
        ("StrSkill36", " yard"),
        ("StrSkill39", "Magic Damage: %d-%d"),
        ("StrSkill50", "Heals: %d-%d"),
        ("StrSkill63", "over %d seconds"),
        ("StrSkill63Patch", "over "),
        ("StrSkill68", "Average "),
        ("StrSkill82", "Fire Duration: %d seconds"),
        ("StrSkill83", "Fire Explosion Damage: %d-%d"),
        ("StrSkill91", "Bolt Damage: %d-%d"),
        ("StrSkill116", "Maximum Level Reached"),
        ("StrSkill117", "Skill Level: %d (item)"),
        ("TooltipSkillLevelBonus", "Current Skill Level: %d (Base: %d)"),
        ("skilldesc3", "Required Level: %d"),
        ("scrollbooktext", "Quantity: %d of 20"),
        ("Sksyn", "%s Receives Bonuses From:"),
    ])
}

#[test]
fn classic_mana_fallback_minmana_and_fractional_formatting() {
    let skills = make_tsv(
        &["*Id", "skill", "skilldesc", "reqlevel", "maxlvl", "mana", "lvlmana", "manashift", "minmana"],
        &[
            &["1", "floor_spell", "floor_d", "1", "20", "1", "0", "8", "5"],
            &["2", "frac_spell", "frac_d", "1", "20", "4", "1", "6", "1"],
        ],
    );
    let desc = make_tsv(
        &["skilldesc", "str name", "str long", "str mana", "descline1"],
        &[
            &["floor_d", "FloorTitle", "FloorLong", "CustomMana", "1"],
            &["frac_d", "FracTitle", "FracLong", "CustomMana", "1"],
        ],
    );
    let missiles = make_tsv(&["Missile"], &[]);
    let mut strings = base_ui_strings();
    strings.extend(string_map(&[
        ("FloorTitle", "Floor Spell"),
        ("FloorLong", "Tests minmana floor"),
        ("FracTitle", "Frac Spell"),
        ("FracLong", "Tests fractional mana"),
        ("CustomMana", "Spirit Cost: "),
    ]));
    let table = SkillDescTable::parse(&skills, &desc, &missiles, strings);

    let mut ranks = BTreeMap::new();
    ranks.insert(1, DescRank { hard: Some(1), effective: Some(1) });
    ranks.insert(2, DescRank { hard: Some(2), effective: Some(2) });
    let inputs = SkillDescInputs { ranks, mastery: [Some(0); 4], level: Some(10), ..Default::default() };

    let floor_lines = table.lines(&inputs, 1, TipKind::Bar).unwrap();
    assert!(texts(&floor_lines).contains(&"Spirit Cost: 5"), "{:?}", texts(&floor_lines));

    let frac_lines = table.lines(&inputs, 2, TipKind::Bar).unwrap();
    assert!(texts(&frac_lines).contains(&"Spirit Cost: 1.2"), "{:?}", texts(&frac_lines));
}

#[test]
fn classic_descline_codes_end_to_end_tree_bar_and_item() {
    let skills = make_tsv(
        &[
            "*Id", "skill", "skilldesc", "reqlevel", "maxlvl", "mana", "lvlmana", "manashift", "minmana",
            "ToHit", "LevToHit", "HitShift", "MinDam", "MaxDam", "EType", "EMin", "EMax", "ELen",
            "Param1", "Param2",
        ],
        &[
            &["1", "alpha", "alpha_d", "1", "20", "10", "2", "8", "1", "20", "10", "8", "6", "12", "fire", "10", "20", "50", "5", "2"],
            &["2", "venom", "venom_d", "1", "20", "8", "0", "8", "1", "0", "0", "0", "0", "0", "pois", "256", "512", "50", "0", "0"],
            &["3", "burn", "burn_d", "1", "20", "6", "0", "8", "1", "0", "0", "4", "0", "0", "fire", "16", "32", "0", "0", "0"],
            &["4", "tome", "tome_d", "1", "1", "0", "0", "8", "0", "0", "0", "8", "0", "0", "", "0", "0", "0", "0", "0"],
            &["5", "multi", "multi_d", "1", "20", "4", "1", "6", "1", "0", "0", "8", "4", "8", "mag", "12", "18", "0", "3", "4"],
        ],
    );
    let desc = make_tsv(
        &[
            "skilldesc", "str name", "str long", "descmissile1", "descmissile2",
            "descline1", "desctexta1", "desctextb1", "desccalca1", "desccalcb1",
            "descline2", "desctexta2", "desctextb2", "desccalca2", "desccalcb2",
            "descline3", "desctexta3", "desctextb3", "desccalca3", "desccalcb3",
            "descline4", "desctexta4", "desctextb4", "desccalca4", "desccalcb4",
            "descline5", "desctexta5", "desctextb5", "desccalca5", "desccalcb5",
            "descline6", "desctexta6", "desctextb6", "desccalca6", "desccalcb6",
            "dsc2line1", "dsc2texta1", "dsc2textb1", "dsc2calca1", "dsc2calcb1",
            "dsc2line2", "dsc2texta2", "dsc2textb2", "dsc2calca2", "dsc2calcb2",
            "dsc2line3", "dsc2texta3", "dsc2textb3", "dsc2calca3", "dsc2calcb3",
            "dsc2line4", "dsc2texta4", "dsc2textb4", "dsc2calca4", "dsc2calcb4",
            "dsc2line5", "dsc2texta5", "dsc2textb5", "dsc2calca5", "dsc2calcb5",
            "dsc3line1", "dsc3texta1", "dsc3textb1", "dsc3calca1", "dsc3calcb1",
            "dsc3line2", "dsc3texta2", "dsc3textb2", "dsc3calca2", "dsc3calcb2",
            "dsc3line3", "dsc3texta3", "dsc3textb3", "dsc3calca3", "dsc3calcb3",
            "dsc3line4", "dsc3texta4", "dsc3textb4", "dsc3calca4", "dsc3calcb4",
            "dsc3line5", "dsc3texta5", "dsc3textb5", "dsc3calca5", "dsc3calcb5",
            "dsc3line6", "dsc3texta6", "dsc3textb6", "dsc3calca6", "dsc3calcb6",
            "dsc3line7", "dsc3texta7", "dsc3textb7", "dsc3calca7", "dsc3calcb7",
        ],
        &[
            &[
                "alpha_d", "TAlpha", "LAlpha", "bolt_m", "nova_m",
                "1", "", "", "", "",
                "2", "PfxDmg", "SfxPct", "15", "",
                "8", "", "", "", "",
                "9", "", "", "", "",
                "10", "", "", "", "",
                "24", "StrSkill91", "", "", "",
                "12", "StrSkill20", "", "50", "",
                "16", "StrSkill20", "", "25", "75",
                "19", "PfxRad", "", "3", "",
                "25", "NotePlain", "", "", "",
                "28", "", "", "", "",
                "40", "Sksyn", "TAlpha", "2", "",
                "42", "AllyName", "SynYds", "0", "5",
                "63", "AllyName", "SynPct", "8", "",
                "65", "AllyName", "SynNote", "", "",
                "67", "AllyName", "SynFlat", "40", "",
                "71", "AllyName", "SynFmt", "3", "",
                "13", "PfxDmg", "", "10", "",
            ],
            &[
                "venom_d", "TVenom", "LVenom", "", "",
                "11", "", "", "", "",
                "14", "", "", "", "",
                "3", "PfxVal", "SfxPct", "20", "",
                "4", "PfxVal", "", "5", "",
                "5", "PfxVal", "", "7", "",
                "6", "SfxPct", "", "9", "",
                "7", "SfxPct", "", "11", "",
                "31", "StrSkill20", "", "75", "",
                "32", "PfxB", "PfxVal", "4", "",
                "33", "PfxB", "MagiTxt", "", "",
                "36", "SingSkel", "PlurSkel", "2", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
            ],
            &[
                "burn_d", "TBurn", "LBurn", "burn_m", "",
                "22", "", "", "", "",
                "26", "", "", "", "",
                "27", "", "", "", "",
                "23", "StrSkill82", "", "", "",
                "29", "PfxRad", "", "", "",
                "30", "StrSkill82", "", "", "",
                "35", "PfxBare", "", "10", "20",
                "37", "PfxRad", "", "6", "",
                "38", "PfxVal", "SfxPct", "10", "20",
                "41", "StrSkill5", "", "12", "18",
                "47", "StrSkill50", "", "8", "16",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
            ],
            &[
                "tome_d", "TTome", "LTome", "", "",
                "53", "isc", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
                "", "", "", "", "",
            ],
            &[
                "multi_d", "TMulti", "LMulti", "bolt_m", "nova_m",
                "17", "PfxVal", "PfxB", "10", "20",
                "48", "", "", "", "",
                "49", "PfxSmite", "", "", "",
                "50", "StrSkill91", "", "", "",
                "51", "CritClassic", "", "15", "",
                "52", "PfxVal", "SfxPct", "10", "20",
                "57", "StrSkill20", "", "100", "",
                "59", "StrSkill5", "", "5", "15",
                "61", "StrSkill3", "SfxPer", "usmc", "10",
                "62", "PfxB", "PfxVal", "m2en", "m2ex",
                "66", "ConvFmt", "", "25", "",
                "68", "SfxPct", "SelfDmg", "8", "",
                "70", "PfxB", "PfxVal", "3", "",
                "72", "WpnDmg", "", "3", "4",
                "73", "CapLbl", "", "blvl", "5",
                "34", "PfxVal", "", "1", "",
                "39", "PfxVal", "", "1", "",
                "45", "PfxVal", "", "1", "",
            ],
        ],
    );
    let missiles = make_tsv(
        &["Missile", "Range", "LevRange", "SubMissile1", "HitShift", "EType", "EMin", "EMax"],
        &[
            &["bolt_m", "50", "0", "", "8", "ltng", "30", "40"],
            &["nova_m", "25", "0", "", "8", "cold", "12", "24"],
            &["burn_m", "75", "0", "burn_sub", "3", "fire", "15", "25"],
            &["burn_sub", "90", "0", "", "8", "fire", "0", "0"],
        ],
    );
    let mut strings = base_ui_strings();
    strings.extend(string_map(&[
        ("TAlpha", "Alpha"),
        ("LAlpha", "First line\nSecond line"),
        ("TVenom", "Venom"),
        ("LVenom", "Poison test"),
        ("TBurn", "Burn"),
        ("LBurn", "Fire test"),
        ("TTome", "Scroll"),
        ("LTome", "Quantity test"),
        ("TMulti", "Multi"),
        ("LMulti", "Extended codes"),
        ("PfxDmg", "Damage: "),
        ("PfxVal", "Value: "),
        ("PfxBare", "Range"),
        ("PfxB", "Extra "),
        ("MagiTxt", "Improved Damage"),
        ("PfxRad", "Radius: "),
        ("PfxSmite", "Bash:"),
        ("SfxPct", "%"),
        ("SfxPer", " per shot"),
        ("NotePlain", "Always hits"),
        ("AllyName", "Ally"),
        ("SynYds", "Yards per Level"),
        ("SynPct", "Fire Damage per Level"),
        ("SynNote", "+1 Bolt"),
        ("SynFlat", "Damage per Level"),
        ("SynFmt", "+1 per %d Levels"),
        ("SingSkel", " pet"),
        ("PlurSkel", " pets"),
        ("CritClassic", "% Chance to Crit"),
        ("ConvFmt", "Converts %d%% Damage"),
        ("SelfDmg", " to Self"),
        ("WpnDmg", "Weapon Damage"),
        ("CapLbl", "Base Cap"),
        ("isc", "Scroll"),
    ]));
    let table = SkillDescTable::parse(&skills, &desc, &missiles, strings);

    let mut ranks = BTreeMap::new();
    for id in 1..=5u16 {
        ranks.insert(id, DescRank { hard: Some(2), effective: Some(2) });
    }
    let inputs = SkillDescInputs { ranks, mastery: [Some(0); 4], level: Some(20), ..Default::default() };

    let alpha_tree = table.lines(&inputs, 1, TipKind::Tree).unwrap();
    let at = texts(&alpha_tree);
    assert_eq!(at[0], "Alpha");
    assert_eq!(at[1], "First line");
    assert_eq!(at[2], "Second line");
    assert!(at.contains(&"Radius: 1 yard"), "{at:?}");
    assert!(at.contains(&"Always hits"), "{at:?}");
    assert!(at.contains(&"Radius: 2 yards"), "{at:?}");
    assert!(at.contains(&"Duration: 1-3 seconds"), "{at:?}");
    assert!(at.contains(&"Duration: 2 seconds"), "{at:?}");
    assert!(at.contains(&"Bolt Damage: 10-20"), "{at:?}");
    assert!(at.contains(&"Fire Damage: 10-20"), "{at:?}");
    assert!(at.contains(&"Damage: 6-12"), "{at:?}");
    assert!(at.contains(&"To Attack Rating: +30 percent"), "{at:?}");
    assert!(at.contains(&"Damage: +15%"), "{at:?}");
    assert!(at.contains(&"Mana Cost: 12"), "{at:?}");
    assert!(at.contains(&"Alpha Receives Bonuses From:"), "{at:?}");
    assert!(at.contains(&"Ally: +0.5 Yards per Level"), "{at:?}");
    assert!(at.contains(&"Ally: +8% Fire Damage per Level"), "{at:?}");
    assert!(at.contains(&"Ally: +1 Bolt"), "{at:?}");
    assert!(at.contains(&"Ally: +40 Damage per Level"), "{at:?}");
    assert!(at.contains(&"Ally: +1 per 3 Levels"), "{at:?}");

    let venom_bar = table.lines(&inputs, 2, TipKind::Bar).unwrap();
    let vt = texts(&venom_bar);
    assert!(vt.contains(&"Poison Length: 2 seconds"), "{vt:?}");
    assert!(vt.contains(&"Poison Damage: 50-100 over 2 seconds"), "{vt:?}");
    assert!(vt.contains(&"Value: 20%"), "{vt:?}");
    assert!(vt.contains(&"Value: +5"), "{vt:?}");
    assert!(vt.contains(&"Value: 7"), "{vt:?}");
    assert!(vt.contains(&"+9%"), "{vt:?}");
    assert!(vt.contains(&"11%"), "{vt:?}");
    assert!(vt.contains(&"Duration: 3 seconds"), "{vt:?}");
    assert!(vt.contains(&"Extra Value: +4"), "{vt:?}");
    assert!(vt.contains(&"Extra Improved Damage"), "{vt:?}");
    assert!(vt.contains(&"2 pets"), "{vt:?}");

    // Code 22 uses 3 streams and "Average " prefix matching D2R conversions.
    let burn_bar = table.lines(&inputs, 3, TipKind::Bar).unwrap();
    let bt = texts(&burn_bar);
    assert!(bt.contains(&"Average Fire Damage: 35-58 per second"), "{bt:?}");
    assert!(bt.contains(&"Average Fire Damage: 25-50 per second"), "{bt:?}");
    assert!(bt.contains(&"Average Fire Damage: 75-150 per second"), "{bt:?}");
    assert!(bt.contains(&"Fire Duration: 3 seconds"), "{bt:?}");
    assert!(bt.contains(&"Fire Duration: 3.6 seconds"), "{bt:?}");
    assert!(bt.contains(&"Radius: 50 yards"), "{bt:?}");
    assert!(bt.contains(&"Range: 10-20"), "{bt:?}");
    assert!(bt.contains(&"Radius: 2 yards"), "{bt:?}");
    assert!(bt.contains(&"Value: 10-20%"), "{bt:?}");
    assert!(bt.contains(&"Fire Damage: 12-18"), "{bt:?}");
    assert!(bt.contains(&"Heals: 8-16"), "{bt:?}");

    // Codes 53..=56 mark quantity_skill and render via TipKind::Item quantity.
    let tome_item = table.lines(&inputs, 4, TipKind::Item { rank: Some(5), quantity: Some(9) }).unwrap();
    assert_eq!(texts(&tome_item), ["Scroll", "", "Quantity test", "", "Quantity: 9 of 20"]);
    let tome_bar = table.lines(&inputs, 4, TipKind::Bar).unwrap();
    assert_eq!(texts(&tome_bar), ["Scroll", "", "Quantity test"]);

    let multi_tree = table.lines(&inputs, 5, TipKind::Tree).unwrap();
    let mt = texts(&multi_tree);
    assert!(mt.contains(&"Extra Value: 10-20 per second"), "{mt:?}");
    assert!(mt.contains(&"Magic Damage: 12-18"), "{mt:?}");
    assert!(mt.contains(&"Bash: +4-8"), "{mt:?}");
    assert!(mt.contains(&"Bolt Damage: 30-40"), "{mt:?}");
    assert!(mt.contains(&"15% Chance to Crit"), "{mt:?}");
    assert!(mt.contains(&"Value: +10-20%"), "{mt:?}");
    assert!(mt.contains(&"Duration: 4 seconds"), "{mt:?}");
    assert!(mt.contains(&"Fire Damage: 5-15 per second"), "{mt:?}");
    assert!(mt.contains(&"Mana Cost: 1.2 per shot"), "{mt:?}");
    assert!(mt.contains(&"Extra Value: 12-24"), "{mt:?}");
    assert!(mt.contains(&"Converts 25% Damage"), "{mt:?}");
    assert!(mt.contains(&"8% to Self"), "{mt:?}");
    assert!(mt.contains(&"Extra Value: +3"), "{mt:?}");
    assert!(mt.contains(&"3/4 Weapon Damage"), "{mt:?}");
    assert!(mt.contains(&"2/5 Base Cap"), "{mt:?}");
}

#[test]
fn stat_formula_handles_joined_prejoin_hidden_case_and_valshift() {
    let skills = make_tsv(
        &["*Id", "skill", "skilldesc", "reqlevel", "maxlvl"],
        &[&["1", "probe", "probe_d", "1", "20"]],
    );
    let desc = make_tsv(&["skilldesc", "str name"], &[&["probe_d", "Probe"]]);
    let missiles = make_tsv(&["Missile"], &[]);
    let table = SkillDescTable::parse(&skills, &desc, &missiles, string_map(&[("Probe", "Probe")]));

    // Pre-join with empty stat_ids returns Unresolved::Stat.
    let pre = SkillDescInputs::default();
    assert_eq!(table.eval_text(&pre, 1, 1, "stat('energy'.accr)"), Err(Unresolved::Stat("energy".into())));

    // Joined stats: case-insensitive lookup, base/accr/mod, absent stat defaults to 0, ValShift=8 vitals.
    let mut stat_ids = HashMap::new();
    stat_ids.insert("energy".to_owned(), 1u16);
    stat_ids.insert("maxhp".to_owned(), 7u16);
    stat_ids.insert("bonus_stat".to_owned(), 50u16);
    stat_ids.insert("hidden_stat".to_owned(), 60u16);
    let mut base = BTreeMap::new();
    base.insert(1, 20);
    base.insert(7, 100 << 8);
    let mut accr = BTreeMap::new();
    accr.insert(1, 35);
    accr.insert(7, 125 << 8);
    let mut hidden = BTreeSet::new();
    hidden.insert(60);
    let inputs = SkillDescInputs {
        level: Some(10),
        stats: SkillDescStats { joined: true, stat_ids: Arc::new(stat_ids), base, accr, hidden },
        ..Default::default()
    };

    assert_eq!(table.eval_text(&inputs, 1, 1, "stat('ENERGY'.base)"), Ok(20));
    assert_eq!(table.eval_text(&inputs, 1, 1, "stat('Energy'.accr)"), Ok(35));
    assert_eq!(table.eval_text(&inputs, 1, 1, "stat('energy'.mod)"), Ok(15));
    assert_eq!(table.eval_text(&inputs, 1, 1, "stat('maxhp'.accr)/256"), Ok(125));
    assert_eq!(table.eval_text(&inputs, 1, 1, "stat('bonus_stat'.accr)"), Ok(0));
    assert_eq!(table.eval_text(&inputs, 1, 1, "stat('hidden_stat'.accr)"), Err(Unresolved::Stat("hidden_stat".into())));
    assert_eq!(table.eval_text(&inputs, 1, 1, "stat('no_such_stat'.accr)"), Err(Unresolved::Missing("stat no_such_stat".into())));

    // Strict joined gate: pre-join rejects accr/mod even if base/accr maps are populated; base still reads present values.
    let mut pre_base = BTreeMap::new();
    pre_base.insert(1, 20);
    let mut pre_accr = BTreeMap::new();
    pre_accr.insert(1, 35);
    let pre_partial = SkillDescInputs {
        stats: SkillDescStats {
            joined: false,
            stat_ids: inputs.stats.stat_ids.clone(),
            base: pre_base,
            accr: pre_accr,
            hidden: BTreeSet::new(),
        },
        ..Default::default()
    };
    assert_eq!(table.eval_text(&pre_partial, 1, 1, "stat('energy'.base)"), Ok(20));
    assert_eq!(table.eval_text(&pre_partial, 1, 1, "stat('energy'.accr)"), Err(Unresolved::Stat("energy".into())));
    assert_eq!(table.eval_text(&pre_partial, 1, 1, "stat('energy'.mod)"), Err(Unresolved::Stat("energy".into())));
    assert_eq!(table.eval_text(&pre_partial, 1, 1, "stat('bonus_stat'.base)"), Err(Unresolved::Stat("bonus_stat".into())));

    // Joined accr does not fall back to base, and mod subtracts in i64 without 32-bit wrapping.
    let mut wide_base = BTreeMap::new();
    wide_base.insert(1, 20);
    wide_base.insert(7, i32::MIN);
    let mut wide_accr = BTreeMap::new();
    wide_accr.insert(7, i32::MAX);
    let wide_inputs = SkillDescInputs {
        stats: SkillDescStats {
            joined: true,
            stat_ids: inputs.stats.stat_ids.clone(),
            base: wide_base,
            accr: wide_accr,
            hidden: BTreeSet::new(),
        },
        ..Default::default()
    };
    assert_eq!(table.eval_text(&wide_inputs, 1, 1, "stat('energy'.accr)"), Ok(0));
    assert_eq!(table.eval_text(&wide_inputs, 1, 1, "stat('energy'.mod)"), Ok(-20));
    assert_eq!(table.eval_text(&wide_inputs, 1, 1, "stat('maxhp'.mod)"), Ok(i64::from(i32::MAX) - i64::from(i32::MIN)));
}

#[test]
fn guarded_shifts_mps_minmana_missile_256_codes_level_zero_and_header_fallbacks() {
    let skills = make_tsv(
        &[
            "Id", "skill", "skilldesc", "reqlevel", "maxlvl",
            "mana", "lvlmana", "manashift", "minmana",
            "HitShift", "MinDam", "MaxDam", "EType", "EMin", "EMax", "ELen",
        ],
        &[
            &["1", "channeled", "chan_d", "1", "20", "1", "0", "2", "4", "8", "10", "20", "pois", "50", "100", "50"],
            &["2", "bad_shift", "chan_d", "1", "20", "10", "0", "-3", "0", "99", "5", "10", "fire", "5", "10", "0"],
            &["51", "custom_wall", "chan_d", "1", "20", "0", "0", "8", "0", "8", "0", "0", "fire", "10", "20", "0"],
        ],
    );
    let desc = make_tsv(
        &["skilldesc", "str name", "descline1"],
        &[&["chan_d", "Chan", "14"]],
    );
    let missiles = make_tsv(
        &["Missile", "HitShift", "MinDamage", "MaxDamage", "EType", "EMin", "Emax"],
        &[&["bolt", "0", "1792", "2560", "fire", "128", "256"]],
    );
    let mut strings = base_ui_strings();
    strings.insert("Chan".into(), "Chan".into());
    strings.insert("StrSkill63Patch".into(), "over %d seconds".into());
    let table = SkillDescTable::parse(&skills, &desc, &missiles, strings);
    let inputs = SkillDescInputs { mastery: [Some(0); 4], ..Default::default() };

    // minmana=4 -> 1024/256ths -> (1024 * 25 / 2) >> 8 = 50.
    assert_eq!(table.eval_text(&inputs, 1, 1, "mps"), Ok(50));
    assert_eq!(table.eval_text(&inputs, 1, 0, "mps"), Ok(0));

    // Malformed shifts clamp safely without panicking.
    assert_eq!(table.eval_text(&inputs, 2, 1, "usmc"), Ok(10));
    assert_eq!(table.eval_text(&inputs, 2, 1, "enms"), Ok(i64::MAX));
    assert_eq!(table.eval_text(&inputs, 2, 1, "pnms"), Ok(i64::MAX));

    // Missile 256ths physical codes and lowercase "Emax" header fallback.
    assert_eq!(table.eval_text(&inputs, 1, 1, "miss('bolt'.dmns)"), Ok(1792));
    assert_eq!(table.eval_text(&inputs, 1, 1, "miss('bolt'.dmxs)"), Ok(2560));
    assert_eq!(table.eval_text(&inputs, 1, 1, "miss('bolt'.pnms)"), Ok(1792));
    assert_eq!(table.eval_text(&inputs, 1, 1, "miss('bolt'.pxms)"), Ok(2560));
    assert_eq!(table.eval_text(&inputs, 1, 1, "miss('bolt'.edxs)"), Ok(256));

    // Level <= 0 guards return 0 for physical, missile_elemental, missile_phys_256, and custom ID 51 without vanilla synergy.
    assert_eq!(table.eval_text(&inputs, 1, 0, "damn"), Ok(0));
    assert_eq!(table.eval_text(&inputs, 1, 0, "miss('bolt'.edxs)"), Ok(0));
    assert_eq!(table.eval_text(&inputs, 1, 0, "miss('bolt'.dmns)"), Ok(0));
    assert_eq!(table.eval_text(&inputs, 51, 0, "enma"), Ok(0));

    // StrSkill63Patch with %d is sanitized via cut_prefix.
    let mut ranks = BTreeMap::new();
    ranks.insert(1, DescRank { hard: Some(1), effective: Some(1) });
    let bar_inputs = SkillDescInputs { ranks, mastery: [Some(0); 4], ..Default::default() };
    let bar = table.lines(&bar_inputs, 1, TipKind::Bar).unwrap();
    assert!(texts(&bar).contains(&"Poison Damage: 2500-5000 over 2 seconds"), "{:?}", texts(&bar));
}

#[test]
fn poison_mastery_and_low_hitshift_synergy_guard() {
    let skills = make_tsv(
        &[
            "*Id", "skill", "skilldesc", "reqlevel", "maxlvl", "HitShift",
            "EType", "EMin", "EMinLev1", "EMax", "EMaxLev1", "ELen", "EDmgSymPerCalc",
        ],
        &[
            &["1", "acid_low", "acid_d", "1", "20", "0", "pois", "48", "0", "336", "0", "75", "100"],
            &["2", "sentry_mid", "sentry_d", "1", "20", "4", "ltng", "16", "0", "88", "22", "0", "100"],
            &["3", "bolt_hi", "bolt_d", "1", "20", "8", "ltng", "1", "0", "40", "8", "0", "100"],
            &["51", "plain_wall", "wall_d", "1", "20", "4", "fire", "15", "9", "20", "9", "0", ""],
        ],
    );
    let desc = make_tsv(
        &["skilldesc", "str name", "descline1", "descline2"],
        &[
            &["acid_d", "Acid", "10", "14"],
            &["sentry_d", "Sentry", "10", ""],
            &["bolt_d", "Bolt", "10", ""],
            &["wall_d", "Wall", "27", ""],
        ],
    );
    let missiles = make_tsv(&["Missile"], &[]);
    let mut strings = base_ui_strings();
    strings.extend(string_map(&[("Acid", "Acid"), ("Sentry", "Sentry"), ("Bolt", "Bolt"), ("Wall", "Wall")]));
    let table = SkillDescTable::parse(&skills, &desc, &missiles, strings);

    let mut ranks = BTreeMap::new();
    for id in [1u16, 2, 3, 51] {
        ranks.insert(id, DescRank { hard: Some(1), effective: Some(1) });
    }
    // 50% poison mastery (index 3) stacks after 100% synergy: min = 48*2*1.5 = 144, max = 336*2*1.5 = 1008.
    let inputs = SkillDescInputs { ranks, mastery: [Some(0), Some(0), Some(0), Some(50)], level: Some(10), ..Default::default() };
    assert_eq!(table.eval_text(&inputs, 1, 1, "enms"), Ok(144));
    assert_eq!(table.eval_text(&inputs, 1, 1, "exms"), Ok(1008));
    let acid_lines = table.lines(&inputs, 1, TipKind::Bar).unwrap();
    assert!(texts(&acid_lines).contains(&"Poison Damage: 42-295 over 3 seconds"), "{:?}", texts(&acid_lines));
    assert!(texts(&acid_lines).contains(&"Poison Damage: 0-3"), "{:?}", texts(&acid_lines));

    // HitShift=4 with EMin=16 (n=256 > 1<<4=16) applies +100% synergy -> min = 2.
    assert_eq!(table.eval_text(&inputs, 2, 1, "enma"), Ok(2));
    // HitShift=8 with EMin=1, EMinLev1=0 (n=256 == 1<<8) skips synergy on min -> stays 1, max doubles to 80.
    assert_eq!(table.eval_text(&inputs, 3, 1, "enma"), Ok(1));
    assert_eq!(table.eval_text(&inputs, 3, 1, "exma"), Ok(80));
    // Skill ID 51 with empty EDmgSymPerCalc resolves without requiring vanilla Fire Wall synergy.
    let wall_lines = table.lines(&inputs, 51, TipKind::Bar).unwrap();
    assert!(texts(&wall_lines).contains(&"Average Fire Damage: 70-93 per second"), "{:?}", texts(&wall_lines));
}

#[test]
fn multiline_descline_18_reverses_while_str_long_stays_forward() {
    let skills = make_tsv(
        &["*Id", "skill", "skilldesc", "reqlevel", "maxlvl"],
        &[&["1", "ward", "ward_d", "1", "20"]],
    );
    let desc = make_tsv(
        &[
            "skilldesc", "str name", "str long",
            "dsc2line1", "dsc2texta1",
            "descline1", "desctexta1",
            "dsc3line1", "dsc3texta1",
        ],
        &[&["ward_d", "TWard", "LWard", "18", "NoteDsc2", "18", "NoteDesc", "18", "NoteDsc3"]],
    );
    let missiles = make_tsv(&["Missile"], &[]);
    let mut strings = base_ui_strings();
    strings.extend(string_map(&[
        ("TWard", "Ward"),
        ("LWard", "Long top\nLong bottom"),
        ("NoteDsc2", "Dsc2 bottom\nDsc2 top"),
        ("NoteDesc", "Desc bottom\nDesc top"),
        ("NoteDsc3", "Dsc3 bottom\nDsc3 top"),
        ("EmptyNote", ""),
    ]));
    let table = SkillDescTable::parse(&skills, &desc, &missiles, strings);

    let mut ranks = BTreeMap::new();
    ranks.insert(1, DescRank { hard: Some(1), effective: Some(1) });
    let inputs = SkillDescInputs { ranks, mastery: [Some(0); 4], level: Some(10), ..Default::default() };

    let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
    let empty_18 = DescLine { func: 18, texta: "EmptyNote".into(), ..Default::default() };
    assert_eq!(table.line_outcome(&eval, 0, 1, &empty_18, Tint::Default), LineOutcome::Hidden);
    let missing_18 = DescLine { func: 18, texta: "NoSuchKey".into(), ..Default::default() };
    assert_eq!(table.line_outcome(&eval, 0, 1, &missing_18, Tint::Default), LineOutcome::Unresolved);

    let tree = table.lines(&inputs, 1, TipKind::Tree).unwrap();
    assert_eq!(texts(&tree), [
        "Ward",
        "Long top",
        "Long bottom",
        "",
        "Dsc2 top",
        "Dsc2 bottom",
        "",
        "Current Skill Level: 1",
        "Desc top",
        "Desc bottom",
        "",
        "Next Level",
        "Desc top",
        "Desc bottom",
        "",
        "Dsc3 top",
        "Dsc3 bottom",
    ]);

    // Multiline descline 18 propagates active ÿc tint forward across \n before reversing, and ÿc0 resets to Default.
    let mut colored_out = Vec::new();
    push_line(
        &mut colored_out,
        TipLine { text: "ÿc1First\nSecond\nÿc0Third\nFourth".into(), tint: Tint::Default },
        true,
    );
    assert_eq!(
        colored_out,
        vec![
            TipLine { text: "Fourth".into(), tint: Tint::Default },
            TipLine { text: "ÿc0Third".into(), tint: Tint::Red },
            TipLine { text: "Second".into(), tint: Tint::Red },
            TipLine { text: "ÿc1First".into(), tint: Tint::Default },
        ],
    );
}

#[test]
fn desc_damage_accessor_covers_all_modes_and_pet_damage() {
    let skills = make_tsv(
        &[
            "*Id", "skill", "skilldesc", "HitShift", "SrcDam", "MinDam", "MaxDam",
            "EType", "EMin", "EMax", "ELen", "Param1", "Param2",
        ],
        &[
            &["1", "combo", "combo_d", "8", "128", "10", "20", "ltng", "5", "15", "0", "50", "5"],
            &["2", "multi", "multi_d", "8", "0", "4", "8", "fire", "10", "20", "0", "0", "0"],
        ],
    );
    let desc = make_tsv(
        &[
            "skilldesc", "str name", "descdam", "ddam calc1", "ddam calc2",
            "p1dmelem", "p1dmmin", "p1dmmax", "p2dmelem", "p2dmmin", "p2dmmax", "p3dmelem", "p3dmmin", "p3dmmax",
        ],
        &[
            &["combo_d", "Combo", "18", "par1", "par2", "ltng", "enma", "exma", "fire", "10", "20", "cold", "3", "6"],
            &["multi_d", "Multi", "28", "3", "", "", "", "", "", "", "", "", "", ""],
        ],
    );
    let missiles = make_tsv(&["Missile"], &[]);
    let table = SkillDescTable::parse(&skills, &desc, &missiles, string_map(&[("Combo", "Combo"), ("Multi", "Multi")]));
    let inputs = SkillDescInputs { mastery: [Some(0); 4], ..Default::default() };

    let combo = table.desc_damage(&inputs, 1, 1).unwrap();
    assert_eq!(combo.descdam, 18);
    assert_eq!(combo.ddam_calc, [Some(50), Some(5)]);
    assert_eq!((combo.phys_min, combo.phys_max), (20, 35));
    assert_eq!(combo.pet_damage, vec![
        ("ltng".into(), 5, 15),
        ("fire".into(), 10, 20),
        ("cold".into(), 3, 6),
    ]);

    let multi = table.desc_damage(&inputs, 2, 1).unwrap();
    assert_eq!(multi.descdam, 28);
    assert_eq!((multi.phys_min, multi.phys_max, multi.elem_min, multi.elem_max), (12, 24, 30, 60));
}

#[test]
fn synthetic_summon_aura_section_ordering_learned_and_unlearned() {
    let skills = make_tsv(
        &[
            "*Id", "skill", "skilldesc", "reqlevel", "maxlvl", "mana", "lvlmana", "manashift", "minmana",
            "Param1", "Param2", "Param7", "calc1", "passivecalc1", "passivecalc3",
        ],
        &[&[
            "10", "spirit_pack", "spirit_pack_d", "6", "20", "15", "5", "8", "1",
            "10", "5", "4", "20", "50*256", "5*lvl",
        ]],
    );
    let desc = make_tsv(
        &[
            "skilldesc", "str name", "str long",
            "dsc2line4", "dsc2texta4", "dsc2calca4", "dsc2calcb4",
            "descline1", "desctexta1",
            "descline2", "desctexta2", "desctextb2", "desccalca2",
            "descline3", "desctexta3", "desctextb3", "desccalca3",
            "descline4", "desctexta4", "desccalca4", "desccalcb4",
            "descline5", "desctexta5", "desctextb5", "desccalca5",
            "descline6", "desctexta6", "desccalca6",
            "dsc3line1", "dsc3texta1", "dsc3textb1", "dsc3calca1",
            "dsc3line2", "dsc3texta2", "dsc3textb2", "dsc3calca2",
            "dsc3line3", "dsc3texta3", "dsc3textb3",
            "dsc3line4", "dsc3texta4", "dsc3textb4", "dsc3calca4",
        ],
        &[&[
            "spirit_pack_d", "NamePack", "LongPack",
            "73", "MaxCap", "blvl", "max(2+ulvl/6,2)",
            "1", "ManaLbl",
            "2", "ElemAura", "StrSkill23", "lvl*par7",
            "2", "LifeAura", "StrSkill23", "25+ulvl",
            "35", "PetDmg", "1+pst3", "6+pst3",
            "3", "PetLife", "HpUnit", "(1+pst1/256)*(100+clc1)/100",
            "5", "PetCount", "min(lvl,15)",
            "40", "Sksyn", "NamePack", "4",
            "63", "AllyA", "SynDmgPct", "8",
            "65", "AllyB", "SynText",
            "67", "AllyC", "SynBonus", "10",
        ]],
    );
    let missiles = make_tsv(&["Missile"], &[]);
    let mut strings = base_ui_strings();
    strings.extend(string_map(&[
        ("NamePack", "Spirit Pack"),
        ("LongPack", "Summons spectral allies with an aura"),
        ("MaxCap", "Base Skill Level"),
        ("ManaLbl", "Mana Cost: "),
        ("ElemAura", "Aura Elemental Damage: "),
        ("LifeAura", "Aura Max Life: "),
        ("PetDmg", "Minion Damage"),
        ("PetLife", "Minion Life: "),
        ("HpUnit", " hit points"),
        ("PetCount", "Maximum Minions: "),
        ("AllyA", "Totem"),
        ("SynDmgPct", "Minion Damage per Level"),
        ("AllyB", "Energy"),
        ("SynText", "+1% Spell Damage"),
        ("AllyC", "Mastery"),
        ("SynBonus", "Life per Level"),
    ]));
    let table = SkillDescTable::parse(&skills, &desc, &missiles, strings);

    // Learned at slvl = blvl = 2, ulvl = 6.
    let mut learned_ranks = BTreeMap::new();
    learned_ranks.insert(10, DescRank { hard: Some(2), effective: Some(2) });
    let learned_inputs = SkillDescInputs { ranks: learned_ranks, mastery: [Some(0); 4], level: Some(6), ..Default::default() };
    let learned = table.lines(&learned_inputs, 10, TipKind::Tree).unwrap();
    assert_eq!(texts(&learned), [
        "Spirit Pack",
        "Summons spectral allies with an aura",
        "",
        "2/3 Base Skill Level",
        "",
        "Current Skill Level: 2",
        "Maximum Minions: 2",
        "Minion Life: 61 hit points",
        "Minion Damage: 11-16",
        "Aura Max Life: +31 percent",
        "Aura Elemental Damage: +8 percent",
        "Mana Cost: 20",
        "",
        "Next Level",
        "Maximum Minions: 3",
        "Minion Life: 61 hit points",
        "Minion Damage: 16-21",
        "Aura Max Life: +31 percent",
        "Aura Elemental Damage: +12 percent",
        "Mana Cost: 25",
        "",
        "Spirit Pack Receives Bonuses From:",
        "Totem: +8% Minion Damage per Level",
        "Energy: +1% Spell Damage",
        "Mastery: +10 Life per Level",
    ]);

    // Unlearned at base = 0, effective = 0, ulvl = 6: hides Current Skill Level and blvl==0 cap, shows Required + Next.
    let mut unlearned_ranks = BTreeMap::new();
    unlearned_ranks.insert(10, DescRank { hard: Some(0), effective: Some(0) });
    let unlearned_inputs = SkillDescInputs { ranks: unlearned_ranks, mastery: [Some(0); 4], level: Some(6), ..Default::default() };
    let unlearned = table.lines(&unlearned_inputs, 10, TipKind::Tree).unwrap();
    let ut = texts(&unlearned);
    assert_eq!(ut[0], "Spirit Pack");
    assert_eq!(ut[2], "Required Level: 6");
    assert!(!ut.iter().any(|l| l.starts_with("Current Skill Level")), "{ut:?}");
    let next_idx = ut.iter().position(|&l| l == "Next Level").expect("Next Level header");
    assert_eq!(ut[next_idx + 1], "Maximum Minions: 1");
    assert!(ut[next_idx + 1..].contains(&"Mana Cost: 15"), "{ut:?}");
    assert!(ut.contains(&"Spirit Pack Receives Bonuses From:"), "{ut:?}");
}

#[test]
#[ignore]
fn data_dir_skill_tooltip_sweep() {
    use std::path::{Path, PathBuf};

    fn collect_json_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_json_files(&path, out);
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
                out.push(path);
            }
        }
    }

    let data_dir = PathBuf::from(
        std::env::var("SKILL_DESC_DATA_DIR").expect("set SKILL_DESC_DATA_DIR to a data/ directory"),
    );
    let base_dir = std::env::var("SKILL_DESC_BASE_DATA_DIR").ok().map(PathBuf::from);
    let dump_skill = std::env::var("SKILL_DESC_DUMP_SKILL").ok();

    let read_bytes = |p: &Path| std::fs::read(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    let read_text = |p: &Path| String::from_utf8_lossy(&read_bytes(p)).into_owned();

    let skills_tsv = Tsv::parse(&read_bytes(&data_dir.join("global/excel/skills.txt")));
    let desc_tsv = Tsv::parse(&read_bytes(&data_dir.join("global/excel/skilldesc.txt")));
    let missiles_tsv = Tsv::parse(&read_bytes(&data_dir.join("global/excel/missiles.txt")));
    let isc_tsv = Tsv::parse(&read_bytes(&data_dir.join("global/excel/itemstatcost.txt")));

    let mut strings = HashMap::new();
    if let Some(base) = &base_dir {
        for rel in ["local/lng/strings/skills.json", "local/lng/strings/ui.json", "local/lng/strings/item-modifiers.json"] {
            let p = base.join(rel);
            if p.exists() {
                let loaded = strings_en(&read_text(&p)).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
                for (k, v) in loaded {
                    strings.entry(k).or_insert(v);
                }
            }
        }
    }
    let mut mod_jsons = Vec::new();
    collect_json_files(&data_dir.join("local/lng/strings"), &mut mod_jsons);
    mod_jsons.sort();
    for p in &mod_jsons {
        let rel = p.strip_prefix(&data_dir).unwrap().to_string_lossy().replace('\\', "/");
        let full_rel = format!("data/{rel}");
        d2r_assets::item_catalog::insert_namespaced_strings(
            &mut strings,
            &full_rel,
            &read_bytes(p),
            d2r_assets::item_catalog::DEFAULT_LANGUAGE,
        );
    }

    let table = SkillDescTable::parse(&skills_tsv, &desc_tsv, &missiles_tsv, strings);

    let mut stat_ids = HashMap::new();
    for row in &isc_tsv.rows {
        let stat = isc_tsv.get(row, "Stat").trim();
        let Ok(id) = isc_tsv.get(row, "*ID").trim().parse::<u16>() else { continue };
        if !stat.is_empty() {
            stat_ids.insert(stat.to_ascii_lowercase(), id);
        }
    }
    let mut base_stats = BTreeMap::new();
    let mut accr_stats = BTreeMap::new();
    for &(name, val) in &[
        ("strength", 20),
        ("dexterity", 20),
        ("energy", 20),
        ("vitality", 20),
        ("hitpoints", 55 << 8),
        ("maxhp", 55 << 8),
        ("mana", 25 << 8),
        ("maxmana", 25 << 8),
        ("stamina", 80 << 8),
        ("maxstamina", 80 << 8),
        ("level", 6),
    ] {
        if let Some(&id) = stat_ids.get(name) {
            base_stats.insert(id, val);
            accr_stats.insert(id, val);
        }
    }
    let stats = SkillDescStats {
        joined: true,
        stat_ids: Arc::new(stat_ids),
        base: base_stats,
        accr: accr_stats,
        hidden: BTreeSet::new(),
    };

    let make_inputs = |active_id: Option<u16>, slvl: u16| -> SkillDescInputs {
        let mut ranks = BTreeMap::new();
        for s in &table.skills {
            let r = if active_id == Some(s.id) { slvl } else { 0 };
            ranks.insert(s.id, DescRank { hard: Some(r as u8), effective: Some(r) });
        }
        SkillDescInputs { ranks, mastery: [Some(0); 4], level: Some(6), stats: stats.clone() }
    };

    if let Some(target_name) = dump_skill.as_deref() {
        let mut found = None;
        for row in &skills_tsv.rows {
            let Ok(id) = skills_tsv.get(row, "*Id").parse::<u16>() else { continue };
            let sk_name = skills_tsv.get(row, "skill");
            let title_match = table
                .by_id
                .get(&id)
                .and_then(|&idx| table.skills[idx].desc)
                .and_then(|d| table.text(&table.descs[d].title))
                .is_some_and(|t| t.eq_ignore_ascii_case(target_name));
            if sk_name.eq_ignore_ascii_case(target_name) || title_match {
                found = Some((id, sk_name.to_owned()));
                break;
            }
        }
        let (id, sk_name) = found.unwrap_or_else(|| panic!("dump skill {target_name:?} not found"));
        let inputs = make_inputs(Some(id), 2);
        let tip = table.lines(&inputs, id, TipKind::Tree).unwrap_or_else(|| panic!("no tooltip for {sk_name} ({id})"));
        println!("=== DUMP {target_name} (id={id}, row={sk_name:?}, slvl=blvl=2, ulvl=6) ===");
        for l in &tip {
            println!("  [{:?}] {}", l.tint, l.text);
        }
        println!("=== END DUMP ===");
    }

    let classic_classes = ["ama", "sor", "nec", "pal", "bar", "dru", "ass"];
    let mut desc_page: HashMap<String, i64> = HashMap::new();
    for row in &desc_tsv.rows {
        let key = desc_tsv.get(row, "skilldesc");
        if !key.is_empty() {
            desc_page.insert(key.to_owned(), num(desc_tsv.get(row, "SkillPage")));
        }
    }

    let mut player_skills = Vec::new();
    for row in &skills_tsv.rows {
        let cls = skills_tsv.get(row, "charclass");
        let sd = skills_tsv.get(row, "skilldesc");
        let Ok(id) = skills_tsv.get(row, "*Id").parse::<u16>() else { continue };
        if classic_classes.contains(&cls) && desc_page.get(sd).copied().unwrap_or(0) > 0 && table.by_id.contains_key(&id) {
            player_skills.push((id, cls.to_owned(), skills_tsv.get(row, "skill").to_owned(), sd.to_owned()));
        }
    }

    let (mut p_blank, mut p_slots, mut p_shown, mut p_hidden, mut p_unres, mut p_raw_fmt) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for (id, cls, sk_name, _sd) in &player_skills {
        let inputs = make_inputs(Some(*id), 2);
        let idx = table.by_id[id];
        let Some(d_idx) = table.skills[idx].desc else { continue };
        let desc = &table.descs[d_idx];
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        let mut rendered_any = false;
        for (sec, list) in [("dsc2", &desc.dsc2), ("desc", &desc.desc), ("dsc3", &desc.dsc3)] {
            for (slot, line) in list.iter().enumerate() {
                p_slots += 1;
                match table.line_outcome_for(&eval, idx, 2, line, TipKind::Tree, Tint::Default) {
                    LineOutcome::Shown(tip) => {
                        p_shown += 1;
                        rendered_any = true;
                        if tip.text.contains("%d") || tip.text.contains("%s") || tip.text.contains("%+d") {
                            p_raw_fmt += 1;
                            println!(
                                "  PLAYER RAW FMT: [{cls}] {sk_name} (id={id}) {sec}[{}] func={} -> {:?}",
                                slot + 1,
                                line.func,
                                tip.text,
                            );
                        }
                    }
                    LineOutcome::Hidden => p_hidden += 1,
                    LineOutcome::Unresolved => {
                        p_unres += 1;
                        let reason = table
                            .diagnose_line(&eval, idx, 2, line, TipKind::Tree, Tint::Default)
                            .unwrap_or_else(|| "unknown".into());
                        println!(
                            "  PLAYER UNRESOLVED: [{cls}] {sk_name} (id={id}) {sec}[{}] func={} texta={:?} textb={:?} -> {reason}",
                            slot + 1,
                            line.func,
                            line.texta,
                            line.textb,
                        );
                    }
                }
            }
        }
        if !rendered_any && (!desc.dsc2.is_empty() || !desc.desc.is_empty() || !desc.dsc3.is_empty()) {
            p_blank += 1;
            println!("  PLAYER BLANK BODY: [{cls}] {sk_name} (id={id})");
        }
    }
    println!(
        "PLAYER SWEEP: skills={}, blank_body={}, raw_fmt={}, slots={}, shown={}, hidden={}, unresolved={}",
        player_skills.len(), p_blank, p_raw_fmt, p_slots, p_shown, p_hidden, p_unres
    );

    // Full skilldesc.txt sweep across every row.
    let mut skill_by_desc: HashMap<String, usize> = HashMap::new();
    for row in &skills_tsv.rows {
        let sd = skills_tsv.get(row, "skilldesc");
        let Ok(id) = skills_tsv.get(row, "*Id").parse::<u16>() else { continue };
        if !sd.is_empty()
            && let Some(&idx) = table.by_id.get(&id)
        {
            skill_by_desc.entry(sd.to_owned()).or_insert(idx);
        }
    }
    let (mut all_rows, mut matched_rows, mut all_slots, mut all_shown, mut all_hidden, mut all_unres) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut hist: BTreeMap<(u8, String), usize> = BTreeMap::new();
    for row in &desc_tsv.rows {
        let sd_key = desc_tsv.get(row, "skilldesc");
        if sd_key.is_empty() {
            continue;
        }
        all_rows += 1;
        let Some(&idx) = skill_by_desc.get(sd_key) else { continue };
        matched_rows += 1;
        let id = table.skills[idx].id;
        let Some(d_idx) = table.skills[idx].desc else { continue };
        let desc = &table.descs[d_idx];
        let inputs = make_inputs(Some(id), 2);
        let eval = Eval { t: &table, inputs: &inputs, depth: 0 };
        for list in [&desc.dsc2, &desc.desc, &desc.dsc3] {
            for line in list {
                all_slots += 1;
                match table.line_outcome_for(&eval, idx, 2, line, TipKind::Tree, Tint::Default) {
                    LineOutcome::Shown(_) => all_shown += 1,
                    LineOutcome::Hidden => all_hidden += 1,
                    LineOutcome::Unresolved => {
                        all_unres += 1;
                        let reason = table
                            .diagnose_line(&eval, idx, 2, line, TipKind::Tree, Tint::Default)
                            .unwrap_or_else(|| "unknown".into());
                        *hist.entry((line.func, reason)).or_insert(0) += 1;
                    }
                }
            }
        }
    }
    println!(
        "FULL SKILLDESC SWEEP: rows={}, matched_skills={}, slots={}, shown={}, hidden={}, unresolved={}",
        all_rows, matched_rows, all_slots, all_shown, all_hidden, all_unres
    );
    if !hist.is_empty() {
        println!("UNRESOLVED HISTOGRAM (func, reason) => count:");
        for ((func, reason), count) in &hist {
            println!("  func={func:2} count={count:4} reason={reason}");
        }
    }
    assert_eq!(p_blank, 0, "expected 0 blank player skills");
}
