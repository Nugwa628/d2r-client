use std::sync::Arc;

use d2_gs::monsters::ServerUnitId;
use d2r_ui::character_panel::resistance::ResistanceTotal;

use super::*;
use crate::presentation::{InventoryView, model};
use crate::wire::{WireView, native::MonsterStatus, unit_facts::SessionEnd};
use crate::world_pointer::PointerUnit;

const FALLEN: u16 = 19;
const BRUTE: u16 = 20;
const TOTEM: u16 = 21;
const GUARD: u16 = 22;

struct Mod;

impl d2r_ui::assets::Files for Mod {
    fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
        let text = match rel {
            "data/global/excel/monstats.txt" => {
                let mut t = String::from(
                    "Id\tNameStr\tnoRatio\tboss\tAlign\tLevel\tLevel(N)\tLevel(H)\tAC\tAC(N)\tA1TH\tA1TH(N)\n",
                );
                for row in 0..FALLEN {
                    t.push_str(&format!("filler{row}\tfiller\t1\t\t\t1\t1\t1\t1\t1\t1\t1\n"));
                }
                t.push_str("fallen\tFallen\t1\t\t\t3\t40\t80\t600\t900\t1100\t2000\n");
                t.push_str("brute\tBrute\t1\t\t\t50\t60\t90\t300\t300\t200\t200\n");
                t.push_str("totem\tTotem\t1\t\t\t30\t60\t90\t400\t400\t0\t0\n");
                t.push_str("guard\tGuard\t1\t\t1\t30\t60\t90\t10\t10\t10\t10\n");
                t.push_str("normal\tBrute\t\t\t\t12\t20\t30\t100\t100\t100\t100\n");
                t
            }
            "data/global/excel/levels.txt" => "Id\tMonLvlEx(N)\tMonLvlEx(H)\n1\t61\t83\n2\t62\t84\n".into(),
            "data/global/excel/monlvl.txt" => "Level\tAC\n1\t100\n".into(),
            "data/local/lng/strings/monsters.json" => {
                r#"[{"Key":"Fallen","enUS":"Fallen"},{"Key":"Brute","enUS":"Brute"},{"Key":"Totem","enUS":"Totem"},{"Key":"Guard","enUS":"Guard"}]"#.into()
            }
            "data/global/excel/playerclass.txt" => "Player Class\tCode\nPaladin\tpal\nAssassin\tass\n".into(),
            "data/global/excel/charstats.txt" => "class\tBlockFactor\nPaladin\t30\nAssassin\t25\n".into(),
            "data/global/excel/armor.txt" => "code\tgemapplytype\tblock\tmindam\tmaxdam\ttype\nbuc\t2\t10\t1\t3\tshie\n".into(),
            "data/global/excel/weapons.txt" => "code\ttype\nktr\th2h\nssd\tswor\n".into(),
            "data/global/excel/itemtypes.txt" => "Code\tEquiv1\nh2h\tmele\nswor\tmele\nshie\t\nmele\t\n".into(),
            "data/global/excel/difficultylevels.txt" => {
                "Name\tResistPenalty\tResistPenaltyNonExpansion\tResistFloor\nNormal\t0\t0\t-100\nNightmare\t-50\t-20\t-100\n".into()
            }
            _ => return Err(format!("missing {rel}")),
        };
        Ok(text.into_bytes())
    }
}

fn tables() -> Tables {
    let tables = Tables::load(&Mod);
    assert!(tables.combat_monsters().is_some(), "{:?}", tables.missing);
    tables
}

fn item(id: u32, slot: u8, code: &str) -> ItemView {
    let mut item = ItemView {
        id,
        label: code.into(),
        size: [1, 1],
        location: Location::Equipment(slot),
        art: None,
        classic_art: None,
        usable: false,
        hover: Default::default(),
    };
    item.hover.base_code = Some(code.into());
    item.hover.armor_base_code = Some(code.into());
    item
}

fn equipped(snapshot: &mut Snapshot, items: Vec<ItemView>) {
    snapshot.inventory = Some(Arc::new(InventoryView { size: [10, 4], items }));
}

fn player() -> Snapshot {
    let mut s = Snapshot::default();
    s.difficulty = Some(0);
    s.expansion = Some(true);
    s.hud.class = Some(0);
    s.hud.attributes.insert(12, 30);
    s.hud.max_life = Some(120);
    s.hud.max_mana = Some(40);
    s.hud.max_stamina = Some(90);
    s.vital_maxima = [Some(500), Some(40), None];
    s.stat_totals = vec![(2, 60), (20, 15), (348, 40)];
    s.defense_total = Some(500);
    s.attack_ratings = [Some(400), None];
    s
}

fn build(snapshot: &Snapshot, tables: &Tables, seen: &SheetMonsters) -> SheetTips {
    let sheet = model::character_sheet(snapshot, tables, &(None, None));
    SheetTips::build(snapshot, tables, &sheet, seen, &HashMap::new())
}

fn key(id: u32) -> ActorKey {
    ActorKey { id: ServerUnitId(id), spawn: 1 }
}

fn unit(id: u32, interact: bool, corpse: bool) -> PointerUnit {
    PointerUnit {
        key: key(id),
        depth: 0.,
        hoverable: true,
        corpse,
        allied_pet: false,
        owned_pet_assignment: None,
        pet: false,
        interact,
        title: None,
    }
}

fn pointer() -> PointerSnapshot {
    PointerSnapshot {
        units: vec![unit(1, false, false), unit(2, false, false), unit(3, true, false), unit(4, false, false), unit(5, false, true)],
        monster_classes: [(1, BRUTE), (2, TOTEM), (3, BRUTE), (4, GUARD), (5, BRUTE)].map(|(id, c)| (key(id), c)).into(),
        ..Default::default()
    }
}

struct Indexed(&'static str);

impl d2r_ui::assets::Files for Indexed {
    fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
        if rel != "data/global/excel/monstats.txt" {
            return d2r_ui::assets::Files::read(&Mod, rel);
        }
        let mut text = format!("Id\t{}\tNameStr\tnoRatio\tLevel\tAC\tA1TH\tkillable\n", self.0);
        text.push_str("fallen\t19\tFallen\t1\t3\t600\t1100\t1\n");
        text.push_str("Expansion\n");
        text.push_str("brute\t20\tBrute\t1\t50\t300\t200\t1\n");
        text.push_str("duplicate\t20\tGuard\t1\t1\t10\t10\t1\n");
        text.push_str("totem\t21\tTotem\t1\t30\t400\t0\t1\n");
        text.push_str("dummy\t22\tGuard\t1\t30\t10\t125\t\n");
        text.push_str("inert\t23\tGuard\t1\t30\t10\t125\t0\n");
        Ok(text.into_bytes())
    }
}

#[test]
fn indexed_monsters_keep_class_identity_and_ignore_unkillable_rows() {
    for header in ["*hcIdx", "hcIdx"] {
        let (s, t) = (player(), Tables::load(&Indexed(header)));
        let mut p = pointer();
        let mut seen = SheetMonsters::default();
        assert!(build(&s, &t, &seen).view().left_attack_rating.unwrap().starts_with("Fallen:"));
        seen.observe(&s, &t, Some(&p), Some(key(1)), None);
        let brute = Some(SeenMonster { class: BRUTE, level: None });
        assert_eq!((seen.target, seen.attacker), (brute, brute));
        assert_eq!(build(&s, &t, &seen).view().left_attack_rating, Some("Brute: 42%\nAverage chance to hit"));
        // Class 1 is absent even though physical row 1 exists.
        for class in [22, 23, 1, u16::MAX] {
            p.monster_classes.insert(key(4), class);
            seen.observe(&s, &t, Some(&p), Some(key(4)), None);
            assert_eq!((seen.target, seen.attacker), (brute, brute));
        }
        seen.observe(&s, &t, Some(&p), Some(key(2)), None);
        assert_eq!(seen.target, Some(SeenMonster { class: TOTEM, level: None }));
        assert_eq!(seen.attacker, brute);
    }
}
#[test]
fn attack_rating_uses_class_19_until_a_monster_is_hovered() {
    let (s, t) = (player(), tables());
    let tips = build(&s, &t, &SheetMonsters::default());
    assert_eq!(tips.view().left_attack_rating, Some("Fallen: 72%\nAverage chance to hit"));
    assert_eq!(tips.view().right_attack_rating, None, "no rating, no tooltip");
}

#[test]
fn the_hovered_monster_and_the_server_level_replace_the_default() {
    let (mut s, t) = (player(), tables());
    let (pointer, caps) = (pointer(), d2_gs::d2r::ALL_CAPABILITIES);
    let mut seen = SheetMonsters::default();
    seen.observe(&s, &t, Some(&pointer), Some(key(1)), None);
    assert_eq!(build(&s, &t, &seen).view().left_attack_rating, Some("Brute: 42%\nAverage chance to hit"));
    let mut wire = WireView::default();
    wire.native.monster_status.insert(1, MonsterStatus { spawn: 1, level: 90, immunities: 0 });
    s.wire = Some(Arc::new(wire));
    seen.observe(&s, &t, Some(&pointer), Some(key(1)), Some(caps));
    assert_eq!(build(&s, &t, &seen).view().left_attack_rating, Some("Brute: 28%\nAverage chance to hit"));
    // A town NPC, an ally by monstats Align, a corpse and no hover keep the monster.
    for other in [Some(key(3)), Some(key(4)), Some(key(5)), None] {
        seen.observe(&s, &t, Some(&pointer), other, Some(caps));
        assert!(build(&s, &t, &seen).view().left_attack_rating.is_some_and(|l| l.starts_with("Brute: 28%")), "{other:?}");
    }
    // A monster without an attack rating counts for the attack only.
    seen.observe(&s, &t, Some(&pointer), Some(key(2)), None);
    let tips = build(&s, &t, &seen);
    assert!(tips.view().left_attack_rating.is_some_and(|l| l.starts_with("Totem:")));
    assert!(tips.view().defense.is_some_and(|d| d.contains("Brute")));
}

#[test]
fn remembers_area_level_only_for_scaling_expansion_monsters() {
    let (mut s, t) = (player(), tables());
    let mut p = pointer();
    p.monster_classes.insert(key(1), GUARD + 1);
    let mut seen = SheetMonsters::default();
    s.world_identity = Some(crate::world_feed::WorldIdentity { act: 0, area: 1, seed: 9 });
    s.difficulty = Some(1);
    seen.observe(&s, &t, Some(&p), Some(key(1)), None);
    s.world_identity.as_mut().unwrap().area = 2;
    seen.observe(&s, &t, Some(&p), None, None);
    assert_eq!(seen.target.unwrap().level, Some(61));
    s.difficulty = Some(2);
    seen.observe(&s, &t, Some(&p), Some(key(1)), None);
    assert_eq!(seen.target.unwrap().level, Some(84));
    seen.observe(&s, &t, Some(&p), Some(key(2)), None);
    assert_eq!(seen.target.unwrap().level, None, "noRatio");
    s.expansion = Some(false);
    seen.observe(&s, &t, Some(&p), Some(key(1)), None);
    assert_eq!(seen.target.unwrap().level, None);
}

#[test]
fn a_new_game_forgets_the_hovered_monster() {
    let (mut s, t) = (player(), tables());
    let mut seen = SheetMonsters::default();
    seen.observe(&s, &t, Some(&pointer()), Some(key(1)), None);
    s.world_identity = Some(crate::world_feed::WorldIdentity { act: 0, area: 1, seed: 9 });
    assert!(build(&s, &t, &seen).view().left_attack_rating.is_some_and(|l| l.starts_with("Fallen:")));
}

#[test]
fn a_same_seed_reentry_forgets_the_previous_sessions_monster() {
    let (mut s, t) = (player(), tables());
    s.world_identity = Some(crate::world_feed::WorldIdentity { act: 0, area: 1, seed: 9 });
    let mut seen = SheetMonsters::default();
    seen.observe(&s, &t, Some(&pointer()), Some(key(1)), None);
    let tips = build(&s, &t, &seen);
    assert!(tips.view().left_attack_rating.is_some_and(|l| l.starts_with("Brute:")));
    assert!(tips.view().defense.is_some_and(|d| d.contains("Brute")));
    seen.clear();
    seen.observe(&s, &t, None, None, None);
    let tips = build(&s, &t, &seen);
    assert!(tips.view().left_attack_rating.is_some_and(|l| l.starts_with("Fallen:")));
    assert!(tips.view().defense.is_some_and(|d| d.contains("Fallen")));
}

#[test]
fn a_hover_after_the_session_ended_is_not_remembered() {
    let (mut s, t) = (player(), tables());
    let mut seen = SheetMonsters::default();
    seen.observe(&s, &t, Some(&pointer()), Some(key(1)), None);
    let mut wire = WireView::default();
    wire.session_end = Some(SessionEnd::GameExit);
    s.wire = Some(Arc::new(wire));
    seen.observe(&s, &t, Some(&pointer()), Some(key(1)), None);
    s.wire = None;
    let tips = build(&s, &t, &seen);
    assert!(tips.view().left_attack_rating.is_some_and(|l| l.starts_with("Fallen:")));
    assert!(tips.view().defense.is_some_and(|d| d.contains("Fallen")));
}

#[test]
fn defense_counts_vs_hth_and_the_shield_block_of_the_active_set() {
    let (mut s, t) = (player(), tables());
    let seen = SheetMonsters::default();
    let defense = |s: &Snapshot| build(s, &t, &seen).view().defense.map(str::to_owned);
    assert_eq!(defense(&s).as_deref(), Some("Average chance Fallen will hit you: 12%"));
    s.stat_totals.insert(2, (33, 550));
    assert_eq!(defense(&s).as_deref(), Some("Average chance Fallen will hit you: 9%"));
    // (15 + armor.txt 10 + BlockFactor 30) * (60 - 15) / (2 * 30) = 41
    equipped(&mut s, vec![item(1, body_loc::LEFT_ARM, "buc")]);
    assert_eq!(defense(&s).as_deref(), Some("Chance to Block: 41%\nAverage chance Fallen will hit you: 9%"));
    // A broken shield or one on the weapon switch does not block.
    let mut broken = item(1, body_loc::LEFT_ARM, "buc");
    broken.hover.broken = Some(true);
    equipped(&mut s, vec![broken]);
    assert_eq!(defense(&s).as_deref(), Some("Average chance Fallen will hit you: 9%"));
    equipped(&mut s, vec![item(1, 12, "buc")]);
    assert_eq!(defense(&s).as_deref(), Some("Average chance Fallen will hit you: 9%"));
}

#[test]
fn running_hides_standing_defense_and_block() {
    let (mut s, t) = (player(), tables());
    equipped(&mut s, vec![item(1, body_loc::LEFT_ARM, "buc")]);
    let skills = (None, None);
    let mut sheet = model::character_sheet(&s, &t, &skills);
    let seen = SheetMonsters::default();
    let strings = HashMap::new();
    sheet.defense_zero_running = true;
    let tips = SheetTips::build(&s, &t, &sheet, &seen, &strings);
    assert_eq!(tips.view().defense, None);
    assert!(tips.view().left_attack_rating.is_some());
    sheet.defense_zero_running = false;
    assert!(SheetTips::build(&s, &t, &sheet, &seen, &strings).view().defense.is_some());
}

#[test]
fn passive_weapon_block_needs_two_claws() {
    let (mut s, t) = (player(), tables());
    s.hud.class = Some(1);
    let seen = SheetMonsters::default();
    let blocks = |s: &Snapshot| build(s, &t, &seen).view().defense.map(|d| d.starts_with("Chance to Block: 40%"));
    equipped(&mut s, vec![item(1, body_loc::RIGHT_ARM, "ktr"), item(2, body_loc::LEFT_ARM, "ktr")]);
    assert_eq!(blocks(&s), Some(true));
    for gear in [vec![item(1, body_loc::RIGHT_ARM, "ktr")], vec![item(1, body_loc::RIGHT_ARM, "ktr"), item(2, body_loc::LEFT_ARM, "ssd")]] {
        equipped(&mut s, gear);
        assert_eq!(blocks(&s), Some(false));
    }
}

#[test]
fn resistances_break_down_by_the_table_penalty_and_base_vitals_are_kept() {
    let (mut s, t) = (player(), tables());
    let total = |resist, max| ResistanceTotal { resist: Some(resist), max_bonus: Some(max) };
    s.resistance_totals = [total(130, 5), total(0, 0), total(80, 0), ResistanceTotal::default()];
    let seen = SheetMonsters::default();
    let normal = build(&s, &t, &seen);
    assert_eq!(normal.view().fire_resist, Some("Max: +5%\nBonus: +130%"));
    assert_eq!(normal.view().lightning_resist, Some("Bonus: +80%"));
    s.difficulty = Some(1);
    let tips = build(&s, &t, &seen);
    let v = tips.view();
    assert_eq!(v.fire_resist, Some("Max: +5%\nDifficulty Penalty: -50%\nBonus: +130%"));
    assert_eq!(v.cold_resist, Some("Difficulty Penalty: -50%"));
    assert_eq!(v.poison_resist, None, "an unknown total has no breakdown");
    assert_eq!([v.base_max_life, v.base_max_mana, v.base_max_stamina], [Some(120), Some(40), Some(90)]);
}
