//! Regression: `boss_death_followup` keys on the `monstats.txt` `Id`, never the HD `monsters.json` token.

use super::*;

const ANCIENT_IDS: [&str; 3] = ["ancientbarb1", "ancientbarb2", "ancientbarb3"];

#[test]
fn retail_ancient_ids_trigger_ancient_death() {
    for id in ANCIENT_IDS {
        assert_eq!(boss_death_followup(id), Some(("ancient_death_hd", 0)), "{id}");
        assert_eq!(boss_death_followup(&id.to_ascii_uppercase()), Some(("ancient_death_hd", 0)), "{id} upper");
    }
}

#[test]
fn distinct_ids_do_not_trigger_ancient_death() {
    for id in ["guardians", "defenders", "protectors", "barbarian", "ancientbarb", "ancientbarb4"] {
        let hit = boss_death_followup(id);
        assert_ne!(hit.map(|(s, _)| s), Some("ancient_death_hd"), "{id}");
    }
}

fn is_ancient(id: &str) -> bool {
    ANCIENT_IDS.iter().any(|a| a.eq_ignore_ascii_case(id.trim()))
}

#[test]
#[ignore = "needs D2R_MOD_DIR pointing at a mod folder with data/global/excel/monstats.txt and data/hd/character/monsters.json"]
fn mod_monsters_with_ancient_hd_tokens_stay_silent() {
    let dir = std::path::PathBuf::from(std::env::var("D2R_MOD_DIR").expect("D2R_MOD_DIR"));
    let monstats = std::fs::read_to_string(dir.join("data/global/excel/monstats.txt")).expect("monstats.txt");
    let json = std::fs::read_to_string(dir.join("data/hd/character/monsters.json")).expect("monsters.json");
    let tokens: std::collections::HashMap<String, String> = serde_json::from_str(&json).expect("monsters.json map");

    let mut lines = monstats.lines();
    let header: Vec<&str> = lines.next().expect("header").split('\t').collect();
    let id_col = header.iter().position(|c| c.eq_ignore_ascii_case("Id")).expect("Id column");

    let mut checked = 0;
    for row in lines {
        let Some(id) = row.split('\t').nth(id_col).map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let Some(token) = tokens.get(id) else { continue };
        if !ANCIENT_IDS.iter().any(|a| a.eq_ignore_ascii_case(token)) || is_ancient(id) {
            continue;
        }
        checked += 1;
        assert_eq!(boss_death_followup(id), None, "{id} (HD token {token}) must not play ancient_death_hd");
    }
    eprintln!("checked {checked} non-ancient rows with ancientbarb* HD tokens");
}
