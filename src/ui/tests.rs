//! clientui CPU tests, and the GPU frame dump (`UI_GPU_DUMP=<dir>`, skipped without it).
use std::collections::VecDeque;

use d2r_ui::bindings::{Input, COMMANDS};
use d2r_ui::options::store::{self, MemBackend, Store};
use d2r_ui::options::{Host, Support};

use super::*;

fn store_with(doc: &str) -> Store {
    let mut b = MemBackend::default();
    b.docs.insert(store::DOC.into(), doc.into());
    Store::load(Box::new(b), |_| None)
}

const LAYOUTS: &[&str] = &[
    include_str!("../../../d2r-engine/crates/d2r-ui/layouts/settingspanelhd.json"),
    include_str!("../../../d2r-engine/crates/d2r-ui/layouts/videooptionspanelhd.json"),
    include_str!("../../../d2r-engine/crates/d2r-ui/layouts/gameplayoptionspanelhd.json"),
    include_str!("../../../d2r-engine/crates/d2r-ui/layouts/vieweroptionspanelhd.json"),
];

/// Every `optionId` / `valueOf` string of the options window's layouts.
fn layout_ids() -> Vec<String> {
    let mut out = Vec::new();
    for text in LAYOUTS {
        for key in ["\"optionId\"", "\"valueOf\""] {
            let mut rest = *text;
            while let Some(i) = rest.find(key) {
                rest = &rest[i + key.len()..];
                let Some(open) = rest.find('"') else { break };
                let tail = &rest[open + 1..];
                let Some(close) = tail.find('"') else { break };
                let id = &tail[..close];
                // a row id (store ids have a dot, window values a colon; `vram`), not a following key
                if id.contains('.') || id.contains(':') || id == "vram" {
                    out.push(id.to_string());
                }
                rest = &tail[close..];
            }
        }
    }
    out
}

#[test]
fn every_option_of_the_window_and_the_store_has_a_client_verdict() {
    let mut ids: Vec<String> = store::viewer_defs().iter().map(|d| d.id.to_string()).collect();
    ids.extend(layout_ids());
    ids.sort();
    ids.dedup();
    let missing: Vec<&String> = ids.iter().filter(|id| !support::OPTION_IDS.contains(&id.as_str())).collect();
    assert!(missing.is_empty(), "options without a row in support::OPTION_IDS: {missing:?}");
    for id in support::OPTION_IDS {
        let s = support::option(id);
        assert_ne!(s, Support::NotYet("no client reader"), "{id} falls through to the default verdict");
        if let Support::NotYet(r) | Support::NotApplicable(r) = s {
            assert!(!r.is_empty(), "{id}: a reason");
        }
    }
    // Print the option coverage table.
    for id in support::OPTION_IDS {
        let s = support::option(id);
        println!("| `{id}` | {} | {} |", support::word(s), support::reason(s));
    }
}

#[test]
fn every_controls_command_has_a_client_verdict() {
    for c in COMMANDS {
        let s = support::command(c.id);
        assert_ne!(s, Support::NotYet("no client reader"), "{} falls through to the default verdict", c.id);
        println!("| `{}` | {} | {} | {} |", c.id, c.name, support::word(s), support::reason(s));
    }
    assert_eq!(support::command("hud"), Support::Applies);
    for id in ["belt_show", "belt1", "belt2", "belt3", "belt4"] {
        assert_eq!(support::command(id), Support::Applies, "{id}");
    }
    // the game commands the client carries out have a row and apply (Move Up / Down / Left / Right included)
    let rows = [
        "character", "inventory", "quest_log", "skill_tree", "skill_pick", "clear_screen", "chat", "run", "run_lock", "stand_still",
        "force_move", "show_items", "say0", "say1", "say2", "say3", "say4", "say5", "say6", "say7", "fly_forward", "fly_back",
        "fly_left", "fly_right",
    ];
    for id in rows {
        assert_eq!(support::command(id), Support::Applies, "{id}");
    }
    let log_off = std::env::var_os("D2R_MESSAGE_LOG_TOGGLE").is_some_and(|v| v == "0");
    let log = if log_off { Support::NotYet("switched off (D2R_MESSAGE_LOG_TOGGLE=0)") } else { Support::Applies };
    assert_eq!(support::command("message_log"), log);
    // Mini Map follows the automap rows (the world host), Legacy Toggle the live rows (same verdict as Zoom)
    let minimap = if automap::minimap_v_on() { support::command("automap") } else { Support::NotYet("switched off (D2R_AUTOMAP_MINIMAP_V=0)") };
    assert_eq!(support::command("minimap"), minimap);
    assert_eq!(support::command("toggle_renderer"), support::command("zoom"));
}

/// Under `D2R_CLIENT_SKILL_KEYS=0` the client keeps the key file alone: every Controls row that sets a key file command
/// says so, except Zoom and Automap, which the client also reads from their rows (`menu`). The rest is unaffected.
#[test]
fn controls_rows_with_a_key_file_target_are_not_applicable_without_the_skill_key_rule() {
    let mut targeted = 0;
    for (ci, c) in COMMANDS.iter().enumerate() {
        let off = support::command_with(c.id, false);
        let on = support::command_with(c.id, true);
        if skill_keys::target_id(ci).is_some() && !matches!(c.id, "zoom" | "automap") {
            targeted += 1;
            assert!(matches!(off, Support::NotApplicable(_)), "{}: {off:?}", c.id);
            assert!(!support::reason(off).is_empty(), "{}: a reason", c.id);
        } else {
            assert_eq!(off, on, "{} does not depend on the switch", c.id);
        }
    }
    assert_eq!(targeted, 50, "rows that set a key file command, Zoom and Automap apart");
    for id in ["chat", "minimap", "toggle_renderer", "hud", "loot_filter", "show_items_unfiltered"] {
        assert_eq!(skill_keys::target_id_of(id), None, "{id} is read from its own row");
        assert_eq!(support::command_with(id, false), support::command_with(id, true), "{id}");
    }
    assert_eq!(support::command_with("character", true), Support::Applies);
    assert_eq!(support::command("zoom"), support::command_with("zoom", false));
}

/// L11perf (M4): the viewer's monster density change (key B, `viewer.monster_density`) has no client path;
/// the server spawns the monsters, so a density change cannot cause a client lag. Crowd arrival is measured
/// instead (frame-bench group spawn).
#[test]
fn monster_density_controls_are_server_owned_in_the_client() {
    for id in ["spawn_density", "spawn_mode"] {
        assert!(matches!(support::command(id), Support::NotApplicable(_)), "{id}");
    }
    for id in ["viewer.monster_density", "viewer.monster_mode", "viewer.monsters"] {
        assert!(matches!(support::option(id), Support::NotApplicable(_)), "{id}");
    }
}

#[test]
fn host_notes_name_the_client() {
    let h: Host = support::CLIENT;
    assert_eq!(h.note(Support::Applies), None);
    assert_eq!(h.note(Support::NextStart).as_deref(), Some("applies at the next start of the client"));
    assert_eq!(h.note(Support::NotYet("x")).as_deref(), Some("not in the client yet: x"));
    assert_eq!(h.note(Support::NotApplicable("y")).as_deref(), Some("not used by the client: y"));
}

#[test]
fn switches_turn_off_only_on_off_words() {
    assert!(switch_value(None));
    assert!(switch_value(Some("1")));
    assert!(switch_value(Some("")));
    for off in ["0", "off", "OFF", "false", "no", " 0 "] {
        assert!(!switch_value(Some(off)), "{off}");
    }
}

#[test]
fn start_exports_take_the_world_host_video_rows_only() {
    let doc = r#"{"format":"d2rvs-options","version":2,"options":{"video.vsync":false,"video.framerate_cap":"60","video.shadow_quality":"low","video.anti_aliasing":"off","video.dlss_sr":"balanced","viewer.monsters":false}}"#;
    let s = store_with(doc);
    let all = store::video::exports(&s);
    let ours = boot::exports_of(&s, |_| false);
    let names: Vec<&str> = ours.iter().map(|(k, _)| *k).collect();
    assert!(names.contains(&"D2R_SHADOW_QUALITY"), "{all:?} -> {ours:?}");
    assert!(names.contains(&"D2R_ANTIALIASING"), "{all:?} -> {ours:?}");
    assert!(all.iter().any(|(key, value)| *key == "D2R_DLSS_SR" && value == "balanced"));
    assert!(!names.contains(&"D2R_DLSS_SR"), "{ours:?}");
    assert!(matches!(support::option("video.dlss_sr"), Support::NotYet(_)));
    assert!(!names.contains(&"D2R_PRESENT") && !names.contains(&"D2R_FRAMECAP"), "{ours:?}");
    // the run's own variable wins
    let kept = boot::exports_of(&s, |k| k == "D2R_SHADOW_QUALITY");
    assert!(kept.iter().all(|(k, _)| *k != "D2R_SHADOW_QUALITY"));
    // every exported variable belongs to a row the table marks "applies at the next start"
    // every exported variable belongs to a row the table marks "applies at the next start", or a row the client
    // also applies live
    for id in support::START_EXPORTS {
        assert!(support::option(id) == Support::NextStart || support::WORLD_LIVE.contains(id), "{id}");
    }
    assert_eq!(boot::EXPORTED.len(), support::START_EXPORTS.len());
}

#[test]
fn bestiary_module_off_leaves_no_row_and_no_pending_catalogue() {
    let env = |k: &str| (k == BESTIARY_ENV).then(|| "0".to_string());
    let m = boot::start_with(&d2r_modules::Switches::parse(None), &env);
    assert!(m.bestiary.is_none());
    assert!(matches!(m.boot.status("bestiary"), Some(d2r_modules::Status::Off(_))));
    let m = boot::start_with(&d2r_modules::Switches::parse(Some("-bestiary")), &|_| None);
    assert!(m.bestiary.is_none());
}

#[test]
fn hud_rows_and_percentiles() {
    let mut t = hud::Timing::default();
    let t0 = std::time::Instant::now();
    for i in 0..11u64 {
        let at = t0 + std::time::Duration::from_micros(i * 6_944);
        t.begin(at);
        t.end(at + std::time::Duration::from_micros(500));
    }
    assert_eq!(t.intervals().len(), 10);
    let p50 = hud::Timing::pct(t.intervals(), 0.5);
    assert!((p50 - 6.944).abs() < 0.01, "{p50}");
    assert_eq!(hud::Timing::pct(&VecDeque::new(), 0.5), 0.);
    let f = hud::Facts { size: [1920, 1080], act: Some(0), area: Some(1), seed: None, position: Some([5120.0, 4980.0]), world_drawn: true, no_vsync: false };
    let l = hud::lines(&t, &f, "H");
    assert!(l[0].starts_with("D2R CLIENT  1920X1080 VSYNC  144.0 FPS"), "{}", l[0]);
    assert_eq!(l[1], "CONNECTED  ACT 1  AREA 1  POS 5120.0 4980.0  WORLD DRAWN");
    // After a waypoint to Frigid Highlands the Load Act area stays 109; the hero's room level 111 names the area.
    assert_eq!(hud::area_of(109, Some(111)), 111);
    assert_eq!(hud::area_of(109, None), 109);
    let snap = crate::presentation::Snapshot {
        world_identity: Some(crate::world_feed::WorldIdentity { act: 4, area: 109, seed: 7 }),
        hero_level: Some(111),
        ..Default::default()
    };
    if crate::ui::switch_on(hud::AREA_HERO_ENV) {
        let frigid = hud::Facts::of(&snap, [1920, 1080], true);
        assert_eq!((frigid.act, frigid.area), (Some(4), Some(111)));
        assert!(hud::lines(&t, &hud::Facts { seed: None, ..frigid }, "H")[1].starts_with("CONNECTED  ACT 5  AREA 111"));
    }
    let entry = hud::Facts::of(&crate::presentation::Snapshot { hero_level: None, ..snap }, [1920, 1080], true);
    assert_eq!(entry.area, Some(109));
    // The server's game seed in decimal, in glyphs the bitmap font has (the loop below checks `l`)
    let seeded = hud::lines(&t, &hud::Facts { seed: Some(0x4f3c_21a7), ..f }, "H");
    assert_eq!(seeded[1], "CONNECTED  ACT 1  AREA 1  SEED 1329340839  POS 5120.0 4980.0  WORLD DRAWN");
    assert!(seeded[1].chars().all(|c| c == ' ' || d2r_ui::text_hud::glyph_bits(c) != 0));
    assert_eq!(l[2], "{H} HUD  {ESC} MENU");
    // every character of the rows has a glyph (the 5x7 font has upper case only)
    for line in &l {
        for (c, _) in d2r_ui::text_hud::parse_markup(line) {
            assert!(c == ' ' || d2r_ui::text_hud::glyph_bits(c) != 0, "{c:?} in {line}");
        }
    }
    let none = hud::lines(&t, &hud::Facts::default(), "H");
    assert!(none[1].contains("NO WORLD YET"));
    let free = hud::lines(&t, &hud::Facts { no_vsync: true, ..f }, "H");
    assert!(free[0].starts_with("D2R CLIENT  1920X1080 NO VSYNC  144.0 FPS"), "{}", free[0]);
}

/// realm's cog: the online game settings window draws the installed `onlinegamesettingspanelhd.json` (its
/// `basedOn` frame merged) with the one page `onlinegameoptionspanelhd.json`; every control of the page names an
/// option of the store; a change is kept in RAM and Cancel returns to the applied value.
#[test]
fn online_game_settings_window_binds_the_installed_page() {
    use d2r_ui::assets::{Files, GameReader};
    use d2r_ui::options::{self as opts, Page};
    use d2r_ui::overlay::{Overlay, Screen};
    use store::online::{self, ids};
    let reader = GameReader::new().expect("the installed game files");
    // the installed page: every control widget is one of the store's (widget, id) pairs
    let text = String::from_utf8_lossy(&reader.read(&format!("data/global/ui/layouts/{}", opts::ONLINE)).expect("installed page")).to_string();
    let page = d2r_ui::jsonc::parse(&text).expect("page parses");
    let table = d2r_ui::jsonc::find(&page, "OptionsTable").expect("OptionsTable");
    let mut controls = Vec::new();
    let mut control_rows = Vec::new();
    for row in table["children"].as_array().into_iter().flatten() {
        let row_name = row["name"].as_str().unwrap_or("");
        for w in row["children"].as_array().into_iter().flatten() {
            let (ty, name) = (w["type"].as_str().unwrap_or(""), w["name"].as_str().unwrap_or(""));
            println!("online page: {} {ty} {name} {}", row_name, w["fields"]);
            // a number field sits in a `Widget` container beside its background image
            let inner = w["children"].as_array().into_iter().flatten().find(|c| c["type"] == "NumericInputTextBoxWidget");
            match (ty, inner) {
                ("TextBoxWidget", _) => {}
                ("Widget", Some(n)) => {
                    controls.push(n["name"].as_str().unwrap_or("").to_string());
                    control_rows.push(row_name.to_string());
                }
                _ => {
                    controls.push(name.to_string());
                    control_rows.push(row_name.to_string());
                }
            }
        }
    }
    let unbound: Vec<&String> = controls.iter().filter(|n| online::id_of(n).is_none()).collect();
    assert!(unbound.is_empty() && !controls.is_empty(), "controls without an option id: {unbound:?}");
    let settings: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut o = Overlay::new(Box::new(reader), Some(settings.clone())).expect("overlay");
    o.options.restrict_to_npc_speech(); // realm_ui's start; the cog's window is not restricted
    menu::configure_realm(&mut o);
    menu::open_online_game_settings(&mut o);
    assert_eq!(o.screen, Screen::Options);
    assert_eq!(opts::page_in(&o.assets, o.options.panel, 0), Page::OnlineGame, "the panel's one tab");
    let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
    let out = o.frame(&input, 1920, 1080);
    println!("online game settings: {} quads, rows {:?}", out.list.quads.len(), o.options.listed);
    assert!(o.assets.layout(opts::ONLINE_SETTINGS).get("basedOn").is_none(), "the frame merged its base");
    assert_eq!(d2r_ui::options::tab_count(&o.assets), 6, "the options layout is untouched");
    const HIDDEN_TERROR_ROWS: [&str; 3] = [
        "Row DesecratedZonesEnabled",
        "Row OfflineDesecratedZonesEnabled",
        "Row OfflineNewGameSettingsEffectNote",
    ];
    let listed_names: Vec<&str> = o.options.listed.iter().map(|(n, _)| n.as_str()).collect();
    for hidden in HIDDEN_TERROR_ROWS {
        assert!(!listed_names.contains(&hidden), "{hidden} must be hidden: {listed_names:?}");
    }
    let expected_rows: Vec<&String> = control_rows.iter().filter(|r| !HIDDEN_TERROR_ROWS.contains(&r.as_str())).collect();
    assert!(!expected_rows.is_empty());
    for row_name in &expected_rows {
        assert!(listed_names.contains(&row_name.as_str()), "missing control row {row_name}: {listed_names:?}");
    }
    let missing: Vec<_> = o.assets.missing.borrow().clone();
    assert!(missing.iter().all(|m| !m.contains("onlinegame") && !m.contains("settingspanelhd")), "{missing:?}");
    // a change stays in RAM; Cancel returns it; the window's store is the realm's one store
    settings.write().unwrap().set(ids::MAX_PLAYERS, 4.into());
    assert!(o.options.dirty());
    o.options.discard();
    assert_eq!(settings.read().unwrap().get_i64(ids::MAX_PLAYERS), 8);
    // Default on the page resets the page's options only
    settings.write().unwrap().set(ids::LEVEL_DIFFERENCE, true.into());
    settings.write().unwrap().set(store::ids::SOUND, 30.into());
    o.options.defaults(Page::OnlineGame);
    assert!(!settings.read().unwrap().get_bool(ids::LEVEL_DIFFERENCE));
    assert_eq!(settings.read().unwrap().get_i64(store::ids::SOUND), 30);
    // Settings opens the options layout again
    menu::open_options(&mut o);
    assert_eq!(o.options.panel, opts::SETTINGS);
    for id in online::WIDGETS.iter().map(|(_, id)| *id) {
        assert_ne!(support::option(id), Support::NotYet("no client reader"), "{id} has a client verdict");
    }
}

#[test]
fn hud_key_and_option_follow_the_viewer_sync_rule() {
    let shared: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(store_with(
        r#"{"format":"d2rvs-options","version":2,"options":{"viewer.hud":false}}"#,
    )));
    let mut h = hud::HudState::default();
    assert!(h.visible);
    h.sync(&shared);
    assert!(!h.visible, "a stored value is applied");
    h.toggle();
    h.sync(&shared);
    assert!(shared.read().unwrap().get_bool(store::viewer::ids::HUD), "the key press is written to the store");
    shared.write().unwrap().set(store::viewer::ids::HUD, false.into());
    h.sync(&shared);
    assert!(!h.visible, "a store change is applied");
    // the key is the shared table's (H by default, Shift+H is not the HUD key)
    let b = d2r_ui::bindings::Bindings::default();
    assert!(hud::is_hud_key(&b, Input::Key(0x48)));
    assert!(!hud::is_hud_key(&b, Input::ShiftKey(0x48)));
}

#[test]
fn sound_slider_reaches_the_client_mixer() {
    use d2r_audio::mix::Mixer;
    let mixer = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [8, 8])));
    audio::adopt_mixer(&mixer);
    let shared: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(store_with(
        r#"{"format":"d2rvs-options","version":2,"options":{"audio.advanced_preset":"2","audio.advanced_monsters_2":30,"audio.advanced_ui_1":10}}"#,
    )));
    audio::apply(40, 100, &shared);
    let a = audio::applied().expect("applied");
    assert_eq!((a.sound, a.music), (40, 100));
    assert!(a.sound_on && a.compressor);
    let monsters = d2r_audio::advanced::Category::Monsters;
    for c in d2r_audio::advanced::Category::ALL {
        assert!(audio::slot(c).is_some(), "{c:?} has a slider");
    }
    assert_eq!(a.advanced[audio::slot(monsters).unwrap()], 30, "the selected preset's values: {:?}", a.advanced);
    assert_eq!(a.advanced[audio::slot(d2r_audio::advanced::Category::Ui).unwrap()], 100, "another preset's value is not used");
    {
        let m = mixer.lock().unwrap();
        for ch in monsters.channels() {
            assert!((m.channel_multiplier(ch) - 0.30).abs() < 1e-6, "{ch}");
        }
        assert!(!m.mute && !m.bypass_compressors);
    }
    assert_eq!((d2r_audio::music::sound_volume(), d2r_audio::music::music_volume()), (40, 100), "music seam");
    shared.write().unwrap().set(store::viewer::ids::AUDIO, false.into());
    shared.write().unwrap().set(store::viewer::ids::AUDIO_COMPRESSOR, false.into());
    audio::apply(140, -3, &shared);
    let a = audio::applied().expect("applied");
    assert_eq!((a.sound, a.music), (100, 0));
    let m = mixer.lock().unwrap();
    assert!(m.mute && m.bypass_compressors, "Sound On / Sound Compressor off");
}

#[test]
fn live_rows_follow_the_viewer_rule() {
    use live::{step, Step};
    // first frame: the stored value, unless the run's own variable set the start value
    assert_eq!(step(None, 2, 3, false), Step::Set(2));
    assert_eq!(step(None, 2, 3, true), Step::Keep);
    assert_eq!(step(None, 3, 3, false), Step::Keep);
    // a store change is applied; an owner change is written back
    assert_eq!(step(Some((3, 3)), 1, 3, true), Step::Set(1));
    assert_eq!(step(Some((3, 3)), 3, 4, false), Step::Store(4));
    assert_eq!(step(Some((3, 4)), 3, 4, false), Step::Keep);
    assert_eq!(live::present_mode(true), wgpu::PresentMode::Fifo);
    assert_eq!(live::present_mode(false), wgpu::PresentMode::AutoNoVsync);
    // the redraw timer: focused VSync on lets hardware FIFO pace natively (Duration::ZERO)
    let shared: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(store_with(
        r#"{"format":"d2rvs-options","version":2,"options":{"video.vsync":true}}"#,
    )));
    let refresh = std::time::Duration::from_micros(6_944);
    assert_eq!(live::pacing(refresh, &shared), std::time::Duration::ZERO);
    shared.write().unwrap().set(store::video::ids::VSYNC, false.into());
    let off = live::pacing(refresh, &shared);
    assert_eq!(off, if cfg!(feature = "world") { std::time::Duration::ZERO } else { refresh });
}

#[test]
fn chat_font_size_row_is_the_games_and_stores_the_number() {
    use d2r_ui::options::store::gameplay::ids::CHAT_FONT_SIZE;
    assert_eq!(CHAT_FONT_SIZE, d2r_ui::frontend::chat::CHAT_FONT_SIZE, "the lobby chat's id");
    let s = store_with(r#"{"format":"d2rvs-options","version":2,"options":{}}"#);
    assert_eq!(s.get(CHAT_FONT_SIZE).as_u64(), Some(1), "default Medium");
    assert_eq!(support::option(CHAT_FONT_SIZE), Support::Applies);
    // the game's row (installed layout) has the states our row lists, in order
    let g = d2r_ui::assets::GameReader::new().expect("the installed game files");
    use d2r_ui::assets::Files;
    let text = String::from_utf8_lossy(&g.read("data/global/ui/layouts/gameplayoptionspanelhd.json").expect("game layout")).to_string();
    let game = d2r_ui::jsonc::parse(&text).expect("parses");
    let row = d2r_ui::jsonc::find(&game, "ChatFontSize").expect("the game's ChatFontSize widget");
    let own = d2r_ui::jsonc::parse(LAYOUTS[2]).unwrap();
    let ours = d2r_ui::jsonc::find(&own, "ChatFontSize").unwrap();
    let norm = |v: &serde_json::Value| -> Vec<String> {
        v["fields"]["states"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().trim_start_matches('@').to_string()).collect()
    };
    println!("game ChatFontSize fields: {}", row["fields"]);
    assert_eq!(norm(row), norm(ours));
    assert_eq!(row["type"], "CarouselWidget");
    assert_eq!(ours["type"], row["type"]);
    assert_eq!(ours["fields"]["optionId"], CHAT_FONT_SIZE);

    // The overlay owns the binding and states, but imports the installed tooltip.
    let imports = ours["importFields"].as_array().expect("ChatFontSize imports");
    assert!(imports.iter().any(|key| key == "tooltipString"));
    assert!(!imports.iter().any(|key| key == "states" || key == "optionId"));
    assert!(ours["fields"].get("tooltipString").is_none());
    let tooltip = row["fields"]["tooltipString"].as_str().expect("installed ChatFontSize tooltip");
    assert!(!tooltip.trim().is_empty());

    let assets = d2r_ui::assets::Assets::load(Box::new(g)).expect("installed UI assets");
    let gameplay = assets.layout(d2r_ui::options::GAMEPLAY);
    assert!(gameplay.is_object(), "Gameplay layout: {:?}", assets.missing.borrow());
    let resolved = d2r_ui::jsonc::find(&gameplay, "ChatFontSize").expect("resolved ChatFontSize widget");
    assert!(resolved.get("importFields").is_none());
    assert_eq!(resolved["type"], row["type"]);
    assert_eq!(resolved["fields"]["optionId"], CHAT_FONT_SIZE);
    assert_eq!(resolved["fields"]["states"], ours["fields"]["states"]);
    assert_eq!(resolved["fields"]["tooltipString"], tooltip);
}

/// The GPU frames of the lane (`UI_GPU_DUMP=<dir>`): HUD on and off, the menu, every options page and the
/// Bestiary opened from the menu, 1920x1080, through the window's passes (`Renderer::composite_rgba_with`: the UI
/// pass, then the text HUD pass, as `presentation::window` records them). Background: flat grey (no world).
#[test]
fn ui_gpu_dump() {
    let Some(dir) = std::env::var_os("UI_GPU_DUMP").map(std::path::PathBuf::from) else {
        eprintln!("ui_gpu_dump: UI_GPU_DUMP not set, skipped");
        return;
    };
    use d2r_ui::assets::GameReader;
    use d2r_ui::overlay::{Overlay, Screen};
    let (w, h) = (1920u32, 1080u32);
    let reader = GameReader::new().expect("installed game files (D2R_GAME_FILES)");
    let settings: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut o = Overlay::new(Box::new(reader), Some(settings.clone())).expect("overlay");
    menu::configure(&mut o);

    let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .expect("graphics adapter");
    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("ui dump"), ..Default::default() }))
        .expect("graphics device");
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = d2r_ui::gpu::Renderer::new(&device, &queue, format);
    let background: Vec<u8> = std::iter::repeat_n([40u8, 40, 40, 255], (w * h) as usize).flatten().collect();
    let mut timing = hud::Timing::default();
    let t0 = std::time::Instant::now();
    for i in 0..60u64 {
        let at = t0 + std::time::Duration::from_micros(i * 6_944);
        timing.begin(at);
        timing.end(at + std::time::Duration::from_micros(800));
    }
    let facts = hud::Facts { size: [w, h], act: Some(0), area: Some(1), seed: None, position: Some([5120.0, 4980.0]), world_drawn: false, no_vsync: false };
    let strings = |k: &str| o.assets.strings.get(k).cloned();
    let key = hud::hud_key_text(o.options.bindings(), &strings);
    let lines = hud::lines(&timing, &facts, &key);
    let mut hud_state = hud::HudState::default();
    std::fs::create_dir_all(&dir).expect("dump dir");
    let mut written = Vec::new();
    let mut dump = |name: &str, o: &mut Overlay, hud_state: &mut hud::HudState, frames: usize| {
        let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
        let mut out = o.frame(&input, w, h);
        for _ in 1..frames {
            out = o.frame(&input, w, h);
        }
        let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &background, w, h, |enc, view| {
            hud_state.encode(&device, &queue, enc, view, format, &lines); // beneath the UI, as the window draws it
            renderer.encode(&device, &queue, enc, view, &out.list, o.glyphs(), w, h);
        })
        .expect("composite");
        let inked = rgba.chunks(4).filter(|p| p[..3] != [40, 40, 40]).count();
        let file = dir.join(format!("ui_{name}_1920x1080.rgba"));
        std::fs::write(&file, &rgba).expect("write dump");
        eprintln!("ui_gpu_dump: {name}: screen {:?}, {} quads, {inked} pixels inked", o.screen, out.list.quads.len());
        written.push((name.to_string(), inked));
    };
    // `UI_GPU_ONLY=<group>[,<group>..]` draws only the named groups (menu, belt, skill_bar, pets, corner,
    // town, recbgra, hud_bars), so one launch stays under the 60 s GPU hold. The additional hud_stamina
    // sequence requires an explicit selection to keep the default dump unchanged.
    let only = std::env::var("UI_GPU_ONLY").ok();
    let want = |group: &str| only.as_deref().is_none_or(|o| o.split(',').any(|g| g.trim() == group));
    eprintln!("ui_gpu_dump: groups {}", only.as_deref().unwrap_or("all"));
    // Each group must run alone: the game files a later group reads (pettype.txt, the name tables) are opened here,
    // not by an earlier group (gpu14: the pets group alone found no active game files).
    let _ = d2r_assets::gamefiles::init_from_env();
    if want("menu") {
    dump("hud_on", &mut o, &mut hud_state, 1);
    hud_state.toggle();
    dump("hud_off", &mut o, &mut hud_state, 1);
    hud_state.toggle();
    menu::open_from_hud(&mut o);
    dump("pause", &mut o, &mut hud_state, 3);
    assert_eq!(o.screen, Screen::Pause);
    // the Options row by keys, as the window delivers them
    o.open(Screen::Options);
    let tabs = d2r_ui::options::tab_count(&o.assets);
    for t in 0..tabs {
        o.options.tab = t;
        let page = format!("{:?}", d2r_ui::options::page(&o.assets, t)).to_lowercase();
        dump(&format!("options_{t}_{page}"), &mut o, &mut hud_state, 3);
        assert_eq!(o.screen, Screen::Options);
    }
    menu::key_vk(&mut o, d2r_ui::overlay::VK_ESCAPE);
    assert_eq!(o.screen, Screen::Pause, "Esc in the options window returns to the menu");
    // character select's cog: the online game settings window, then back to the options layout
    menu::open_online_game_settings(&mut o);
    dump("online_game_settings", &mut o, &mut hud_state, 3);
    menu::open_options(&mut o);
    o.open(Screen::Pause);
    // the Bestiary row: the module's catalogue first (the page adopted it at configure)
    o.bestiary.wait_loaded().expect("bestiary catalogue from the client module");
    let rows = {
        let mut rows = Vec::new();
        o.custom(&d2r_ui::ui::Input::default(), w, h, |ui| rows = d2r_ui::pause::all_rows(ui));
        rows
    };
    assert!(rows.iter().any(|r| r.message == d2r_ui::bestiary::OPEN_MESSAGE), "the menu lists the Bestiary");
    menu::choose(&mut o, d2r_ui::bestiary::OPEN_MESSAGE).expect("the Bestiary row"); // from the menu, as a keyboard user
    dump("bestiary", &mut o, &mut hud_state, 4);
    assert_eq!(o.screen, Screen::Bestiary);
    }
    // the belt hover and the letter bind row, drawn as the window draws them (`draw_lower`, the bind row,
    // then the item box over the hovered cell, `belt_tip` + `item_tooltip`), pointer on belt slot 1.
    if want("belt") {
        use d2r_ui::belt_panel::{BeltItem, BeltState};
        use d2r_ui::playtest_hud::{Icon, LowerHud, SkillSlot};
        let art = ["data/hd/global/ui/items/misc/potion/healing_potion.sprite", "data/hd/global/ui/items/misc/potion/greater_mana_potion.sprite"];
        let icon = |i: usize| d2r_ui::inventory::icon_sheet(art[i]);
        let items = [
            BeltItem { id: 10, slot: 0, icon: icon(0), label: "Healing Potion" },
            BeltItem { id: 11, slot: 1, icon: icon(1), label: "Greater Mana Potion" },
        ];
        let state = BeltState { boxes: None, items: &items };
        let mut cursor = [-1f32, -1.];
        o.custom(&d2r_ui::ui::Input::default(), w, h, |u| {
            if let Some(l) = d2r_ui::belt_panel::BeltLayout::from_layout(&u.assets.layout(d2r_ui::belt_panel::HUD_PANEL), &u.assets.profile) {
                let c = l.cell_rect(u, 1);
                cursor = [c.x + c.w * 0.5, c.y + c.h * 0.5];
            }
        });
        let input = d2r_ui::ui::Input { dt: 1. / 60., cursor, ..Default::default() };
        let mut hovered = None;
        let out = o.custom(&input, w, h, |u| {
            let lower = LowerHud { belt: std::array::from_fn(|c| items.iter().find(|i| i.slot == c as u8).and_then(|i| i.icon).map(|sheet| Icon { sheet, frame: 0 })), ..Default::default() };
            let _ = d2r_ui::playtest_hud::draw_lower(u, &lower);
            let keys = ["D", "J"];
            let binds: Vec<_> = keys.iter().map(|k| SkillSlot { icon: Some(Icon { sheet: "Spells/Sorceress/SoSkillicon", frame: 0 }), hotkey: Some(k), quantity: None, unusable: false }).collect();
            d2r_ui::playtest_hud::draw_skill_binds(u, &binds);
            hovered = belt_tip::hovered(u, false, &state, &[], false);
            if let Some(hv) = hovered {
                let facts = d2r_ui::item_tooltip::ItemFacts { name: items[usize::from(hv.slot)].label, ..Default::default() };
                let _ = d2r_ui::item_tooltip::draw_item(u, hv.cell, &facts, &|_| None);
            }
        });
        let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &background, w, h, |enc, view| {
            renderer.encode(&device, &queue, enc, view, &out.list, o.glyphs(), w, h);
        })
        .expect("composite");
        let inked = rgba.chunks(4).filter(|p| p[..3] != [40, 40, 40]).count();
        std::fs::write(dir.join("ui_belt_hover_1920x1080.rgba"), &rgba).expect("write dump");
        eprintln!("ui_gpu_dump: belt_hover: cursor {cursor:?}, hovered {hovered:?}, {} quads, {inked} pixels inked", out.list.quads.len());
        assert_eq!(hovered.map(|h| h.item_id), Some(11), "the pointer is on belt slot 1");
        written.push(("belt_hover".to_string(), inked));
    }
    // the skill bar of Display Active Skill Bindings with Quick Cast off (the default store), drawn as the
    // window draws it (`skill_keys::bind_row` of the server's slots, then `draw_skill_binds`), the client default keys;
    // out of town and in the Rogue Encampment with the installed skills.txt use check (`skill_use`), the HUD's skill
    // buttons with it.
    if want("skill_bar") {
        use crate::presentation::{SkillHotkey, SkillSide, SkillsView, Snapshot};
        use d2r_assets::item_catalog::CatalogFiles;
        use d2r_ui::playtest_hud::{Icon, LowerHud, SkillSlot};
        let defaults: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
        assert!(!quick_cast::enabled(&defaults), "Quick Cast off by default");
        let shown = skill_keys::binds_shown(&defaults);
        assert!(shown, "the bar shows without Quick Cast");
        let files = d2r_assets::gamefiles::require();
        let table = skill_use::UseTable::load(|rel| CatalogFiles::read(files, rel)).expect("installed skills.txt");
        let mut view = SkillsView { effective_ranks: [36u16, 38, 39, 40, 41].map(|id| (id, 1)).to_vec(), ..Default::default() };
        for (slot, skill) in [36u16, 38, 39, 40, 41].into_iter().enumerate() {
            view.hotkeys[slot] = Some(SkillHotkey { skill, side: SkillSide::Right, source: None });
        }
        let mut keys: [Option<String>; 16] = Default::default();
        for (i, k) in ["D", "J", "L", "U", "X"].into_iter().enumerate() {
            keys[i] = Some(k.to_string());
        }
        let icon_of = |id: u16| Some(Icon { sheet: "Spells/Sorceress/SoSkillicon", frame: u32::from(id - 36) * 2 });
        for (name, level) in [("skill_bar", 2u16), ("skill_bar_town", 1)] {
            let mut snapshot = Snapshot { skills: Some(std::sync::Arc::new(view.clone())), world_level: Some(level), hero_town: level == 1, ..Default::default() };
            snapshot.hud.left_skill = Some(39);
            snapshot.hud.right_skill = Some(36);
            snapshot.hud.mana = Some(100);
            let rule = skill_use::Rule::with(Some(&table), skill_use::in_town(&snapshot), snapshot.skills.as_deref(), snapshot.hud.mana);
            let binds = skill_keys::bind_row(shown, &snapshot, icon_of, |id, source| rule.unusable(id, source), &keys);
            assert_eq!(binds.len(), 5);
            let mut lower = LowerHud { left_skill: SkillSlot { icon: icon_of(39), ..Default::default() }, right_skill: SkillSlot { icon: icon_of(36), hotkey: Some("D"), ..Default::default() }, ..Default::default() };
            rule.mark_hud(&mut lower, &snapshot);
            let red: Vec<bool> = binds.iter().map(|b| b.unusable).collect();
            if level == 1 {
                assert!(red[0] && lower.right_skill.unusable, "Fire Bolt (InTown 0) red in town");
            } else {
                assert!(red.iter().all(|r| !r) && !lower.left_skill.unusable && !lower.right_skill.unusable);
            }
            let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
            let out = o.custom(&input, w, h, |u| {
                let _ = d2r_ui::playtest_hud::draw_lower(u, &lower);
                d2r_ui::playtest_hud::draw_skill_binds(u, &binds);
            });
            let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &background, w, h, |enc, view| {
                renderer.encode(&device, &queue, enc, view, &out.list, o.glyphs(), w, h);
            })
            .expect("composite");
            let inked = rgba.chunks(4).filter(|p| p[..3] != [40, 40, 40]).count();
            std::fs::write(dir.join(format!("ui_{name}_1920x1080.rgba")), &rgba).expect("write dump");
            eprintln!("ui_gpu_dump: {name}: level {level}, {} buttons, red {red:?}, hud red {:?}, {} quads, {inked} pixels inked", binds.len(), (lower.left_skill.unusable, lower.right_skill.unusable), out.list.quads.len());
            written.push((name.to_string(), inked));
        }
    }
    // Draw summon portraits with the installed pettype.txt and layout via the window's `pets::Pets::draw`.
    // Render both reference sets, including pets_ref2 at the reference resolution of 3840 x 2160.
    // Then show a golem at 40% life and one skeleton (count 1 with its bar) beside an Act 2 hireling.
    if want("pets") {
        use d2_gs::hirelings::PetEntry;
        let types = pets::PetTypes::installed().expect("installed pettype.txt");
        let pets = pets::Pets::default();
        let entry = |pet: u32, pet_type: u8, monster_class: u16| PetEntry { pet, owner: 1, pet_type, monster_class, name: None };
        let ref2 = pets::portraits(types, &pets::ref_pets(1), 1, |_| None);
        let ref1 = pets::portraits(types, &[entry(5, 13, 423)], 1, |_| None);
        let low = pets::portraits(types, &[entry(6, 3, 290), entry(7, 4, 363)], 1, |p| (p == 6).then_some(40));
        let hireling_layout = d2r_ui::hireables_panel::HireablesLayout::load(&o.assets).expect("hireling frame layout");
        let hireling = d2r_ui::hireables_panel::HireablesFrame { present: true, draw_hp: true, life_percent: Some(100), icon: Some("act2hireableicon"), name: Some("Rasan") };
        // hud-ui 2026-12-10: the hireling at 16 % (red bar) on the top row, the summons after it (golem 40 %: orange).
        let low_hireling = d2r_ui::hireables_panel::HireablesFrame { life_percent: Some(16), ..hireling };
        let second = d2r_ui::hireables_panel::Slot::Second(0);
        for (name, set, with_hireling, size) in [
            ("pets_ref2", &ref2, false, [w, h]),
            ("pets_ref2_4k", &ref2, false, [3840, 2160]),
            ("pets_ref1", &ref1, false, [w, h]),
            ("pets_low_hireling", &low, true, [w, h]),
        ] {
            let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
            let mut rects = Vec::new();
            let out = o.custom(&input, size[0], size[1], |u| {
                if with_hireling {
                    let _ = low_hireling.draw_in(u, &hireling_layout, hireling_layout.bar_colors_for_life(low_hireling.life_percent), second);
                }
                rects = pets.draw(u, set, usize::from(with_hireling));
            });
            let back: Vec<u8> = std::iter::repeat_n([40u8, 40, 40, 255], (size[0] * size[1]) as usize).flatten().collect();
            let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &back, size[0], size[1], |enc, view| {
                renderer.encode(&device, &queue, enc, view, &out.list, o.glyphs(), size[0], size[1]);
            })
            .expect("composite");
            let inked = rgba.chunks(4).filter(|p| p[..3] != [40, 40, 40]).count();
            std::fs::write(dir.join(format!("ui_{name}_{}x{}.rgba", size[0], size[1])), &rgba).expect("write dump");
            let shown: Vec<_> = set.iter().map(|p| (p.pet_type, p.icon.as_str(), p.count, p.life_percent)).collect();
            eprintln!("ui_gpu_dump: {name}: {}x{}, {shown:?}, rects {rects:?}, {} quads, {inked} pixels inked", size[0], size[1], out.list.quads.len());
            assert!(rects.len() >= 2 * set.len(), "portrait and name of every summon drawn: {rects:?}");
            if name == "pets_ref2_4k" {
                // In the reference capture, the opaque Spirit bar (entry 1) measures RGB (19, 93, 5)
                // at its centre over the grey background.
                let (x, y) = (46 + 175 + 60, 60 - 19 + 9);
                let i = ((y * size[0] + x) * 4) as usize;
                eprintln!("ui_gpu_dump: pets_ref2_4k: Spirit bar centre ({x}, {y}) = {:?}", &rgba[i..i + 4]);
                assert_eq!(&rgba[i..i + 3], [19, 93, 5], "the measured retail bar colour");
            }
            if name == "pets_low_hireling" {
                // Retail 2026-12-10: below 25 % red (240, 4, 29), below 50 % orange (209, 133, 33).
                let s = size[1] as f32 / 2160.;
                let px = |x: f32, y: f32| {
                    let i = (((y * s) as u32 * size[0] + (x * s) as u32) * 4) as usize;
                    [rgba[i], rgba[i + 1], rgba[i + 2]]
                };
                let (merc, golem) = (px(46. + 6., 60. - 19. + 9.), px(46. + 175. + 20., 60. - 19. + 9.));
                eprintln!("ui_gpu_dump: pets_low_hireling: hireling bar {merc:?}, golem bar {golem:?}");
                assert_eq!((merc, golem), ([240, 4, 29], [209, 133, 33]), "hireling 16 % red, golem 40 % orange");
            }
            written.push((name.to_string(), inked));
        }
        // Draw the hireling and low-life summons across the top. The first column uses the authored
        // `allies::ref_allies` fixture (Paladin 100%, Sorceress 40%, Barbarian without a 0x7F percentage).
        // Hover the hireling portrait. With the installed 700 ms delay, the tooltip stays hidden at 0 and
        // 300 ms and appears at 800 ms with its bottom-left corner at the entry + tooltipOffset.
        {
            use crate::ui::allies;
            let allies_state = allies::Allies::default();
            let set = allies::ref_allies();
            let (size, scale) = ([w, h], h as f32 / 2160.);
            // the hireling's portrait: second-set entry 0 (installed rect (46, 266) + secondSetPosition (0, -206))
            let cursor = [(46. + 60.) * scale, (60. + 60.) * scale];
            let t0 = std::time::Instant::now();
            for ms in [0u64, 300, 800] {
                let now = t0 + std::time::Duration::from_millis(ms);
                let input = d2r_ui::ui::Input { dt: 1. / 60., cursor, ..Default::default() };
                let mut drawn = (Vec::new(), 0, None, None);
                let out = o.custom(&input, size[0], size[1], |u| {
                    let entry = hireling.draw_in(u, &hireling_layout, hireling_layout.bar_colors_for_life(hireling.life_percent), second);
                    let _ = pets.draw(u, &low, 1);
                    let (rects, index) = allies_state.draw(u, &set);
                    let bound = [Some(d2r_ui::bindings::Input::Key(0x4F)), None];
                    let tip = allies_state.hireling_tip(u, entry.portrait, bound, &[], false, now);
                    drawn = (rects, index, entry.portrait, tip);
                });
                if ms < 800 {
                    assert!(drawn.3.is_none(), "no tooltip before 700 ms ({ms} ms)");
                    continue;
                }
                let back: Vec<u8> = std::iter::repeat_n([40u8, 40, 40, 255], (size[0] * size[1]) as usize).flatten().collect();
                let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &back, size[0], size[1], |enc, view| {
                    renderer.encode(&device, &queue, enc, view, &out.list, o.glyphs(), size[0], size[1]);
                })
                .expect("composite");
                let inked = rgba.chunks(4).filter(|p| p[..3] != [40, 40, 40]).count();
                std::fs::write(dir.join(format!("ui_pets_allies_tip_{}x{}.rgba", size[0], size[1])), &rgba).expect("write dump");
                eprintln!(
                    "ui_gpu_dump: pets_allies_tip: {} players drawn, hireling portrait {:?}, tooltip {:?}, rects {:?}, {} quads, {inked} pixels inked",
                    drawn.1, drawn.2, drawn.3, drawn.0, out.list.quads.len()
                );
                assert_eq!(drawn.1, 3, "three class icons installed");
                assert_eq!(drawn.2, Some(d2r_ui::draw::Rect::new(46. * scale, 60. * scale, 120. * scale, 120. * scale)), "the hireling on the top row");
                let tip = drawn.3.expect("the hireling tooltip after 700 ms");
                assert!((tip.x - (46. + 160.) * scale).abs() < 0.5 && (tip.y + tip.h - (60. + 115.) * scale).abs() < 0.5, "tooltipOffset is the box's bottom-left: {tip:?}");
                written.push(("pets_allies_tip".to_string(), inked));
            }
        }
    }
    // The experience and stamina bars from confirmed server state: the 1.14d server's own writers (`d2gs_send`)
    // through the client decoder and `model::lower_hud` with the installed tables, five steps of one Sorceress, each
    // with the clock at its HUD place ("10:37 PM", the retail capture's text). Then the overlay's own Show Clock frame.
    if want("hud_bars") {
        use crate::presentation::model::{lower_hud, BeltParts, OpenPanels};
        use crate::presentation::{tables::Tables, Snapshot};
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{decode_world, Position, WorldEvent};
        use d2_gs::d2gs_send;
        fn send(world: &mut ClientWorld, bytes: &[u8]) {
            let (event, len) = decode_world(bytes).unwrap().expect("one whole frame");
            assert_eq!(len, bytes.len());
            world.apply(&event);
        }
        let stat = |id: u8, value: u32| d2gs_send::set_attribute(u16::from(id), value).unwrap();
        let tables = Tables::load(&GameReader::new().expect("installed game files (D2R_GAME_FILES)"));
        let belt = BeltParts::new(None, &tables);
        let keys: [Option<String>; 4] = Default::default();
        let p = Position { x: 5646, y: 5524 };
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned { id: 7, class: 1, name: b"Sage".to_vec(), position: p });
        let steps: [(&str, Vec<Vec<u8>>); 5] = [
            ("hud_bars_join", vec![stat(12, 1), stat(11, 84 << 8), stat(10, 84 << 8)]),
            ("hud_bars_kill_run", vec![d2gs_send::experience(250, 0), d2gs_send::vitals_small(21, p.x, p.y, 0, 0)]),
            ("hud_bars_level_up", vec![d2gs_send::experience(500, 250), stat(12, 2), d2gs_send::vitals_small(0, p.x, p.y, 0, 0)]),
            ("hud_bars_recover", vec![d2gs_send::experience(1000, 500), d2gs_send::vitals_medium(50, 20, 63, p.x, p.y, 0, 0)]),
            ("hud_bars_max_level", vec![d2gs_send::experience(3_520_485_254, 1000), stat(12, 99), d2gs_send::vitals_small(84, p.x, p.y, 0, 0)]),
        ];
        let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
        let clock_box = |rgba: &[u8]| {
            let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0u32, 0u32);
            for y in 0..120 {
                for x in 1600..w {
                    let q = &rgba[((y * w + x) * 4) as usize..][..3];
                    if u32::from(q[0]) + u32::from(q[1]) + u32::from(q[2]) > 300 {
                        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                    }
                }
            }
            [x0, y0, x1, y1]
        };
        let mut boxes = Vec::new();
        let mut fills = Vec::new();
        for (name, messages) in &steps {
            for m in messages {
                send(&mut world, m);
            }
            let snapshot = Snapshot { hud: world.hud.clone(), ..Default::default() };
            let lower = lower_hud(&snapshot, &tables, &belt, &keys, OpenPanels::default());
            let out = o.custom(&input, w, h, |u| {
                let _ = d2r_ui::playtest_hud::draw_lower(u, &lower);
                d2r_ui::hud::clock(u, "10:37 PM");
            });
            let width = |file: &str| out.list.quads.iter()
                .find(|q| matches!(&q.tex, d2r_ui::draw::Tex::Sheet(s) if s.name.ends_with(file)))
                .map_or(0., |q| q.dst[2]);
            let (xp_w, st_w) = (width("/experience_bar.sprite"), width("/stamina_bar.sprite"));
            let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &background, w, h, |enc, view| {
                renderer.encode(&device, &queue, enc, view, &out.list, o.glyphs(), w, h);
            })
            .expect("composite");
            let inked = rgba.chunks(4).filter(|q| q[..3] != [40, 40, 40]).count();
            std::fs::write(dir.join(format!("ui_{name}_1920x1080.rgba")), &rgba).expect("write dump");
            let clock = clock_box(&rgba);
            eprintln!(
                "ui_gpu_dump: {name}: experience {:?} {:?}, stamina {:?} {:?}, fill widths xp {xp_w:.1} px stamina {st_w:.1} px, clock glyphs {clock:?}, {inked} pixels inked",
                lower.experience, lower.experience_points, lower.stamina_fill, lower.stamina.current,
            );
            fills.push((lower.experience, lower.stamina_fill, xp_w, st_w));
            boxes.push(clock);
            written.push((name.to_string(), inked));
        }
        // the overlay's own frame with Show Clock on (the window's HUD clock), at the local time
        settings.write().unwrap().set(store::gameplay::ids::SHOW_CLOCK, serde_json::Value::from(true));
        o.open(Screen::Closed);
        let out = o.frame(&input, w, h);
        let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &background, w, h, |enc, view| {
            renderer.encode(&device, &queue, enc, view, &out.list, o.glyphs(), w, h);
        })
        .expect("composite");
        let inked = rgba.chunks(4).filter(|q| q[..3] != [40, 40, 40]).count();
        std::fs::write(dir.join("ui_hud_bars_clock_live_1920x1080.rgba"), &rgba).expect("write dump");
        let live = clock_box(&rgba);
        eprintln!("ui_gpu_dump: hud_bars_clock_live: {} quads, clock glyphs {live:?}, {inked} pixels inked", out.list.quads.len());
        written.push(("hud_bars_clock_live".to_string(), inked));
        settings.write().unwrap().set(store::gameplay::ids::SHOW_CLOCK, serde_json::Value::from(false));
        // the steps: each bar moves with its own messages only
        let fractions: Vec<_> = fills.iter().map(|f| (f.0, f.1)).collect();
        assert_eq!(fractions, [(Some(0.), Some(1.)), (Some(0.5), Some(0.25)), (Some(0.), Some(0.)), (Some(0.5), Some(0.75)), (Some(0.), Some(1.))]);
        // level 99: the HUD experience bar is empty (retail), no fill quad
        assert!(fills[1].2 > 0. && (fills[3].2 - fills[1].2).abs() < 0.01 && fills[4].2 == 0., "{fills:?}");
        assert!(fills[2].3 == 0. && (fills[1].3 * 3. - fills[3].3).abs() < 0.01 && (fills[1].3 * 4. - fills[4].3).abs() < 0.01, "{fills:?}");
        // the retail captures of 2026-12-10 at 1080 lines: "10:37 PM" glyphs at x 1820..1891, y 40..51
        let near = |got: u32, want: f32, tol: f32| (got as f32 - want).abs() <= tol;
        for b in &boxes {
            assert!(near(b[2], 1891., 2.) && near(b[1], 40., 2.) && near(b[3], 51., 2.) && near(b[0], 1820., 3.), "clock glyphs {boxes:?}");
        }
        assert!(near(live[2], 1891., 2.) && near(live[1], 40., 2.) && near(live[3], 51., 2.), "live clock glyphs {live:?}");
    }
    let low = only.as_deref() == Some("hud_stamina_low");
    if low || (only.is_some() && want("hud_stamina")) {
        hud_stamina::dump(&mut o, low, &dir, &mut written, |list, glyphs| {
            renderer.composite_rgba(&device, &queue, &background, w, h, list, glyphs).expect("stamina composite")
        });
    }
    // the town pictures (the viewer automap of `automap.rs`, full screen and minimap) of Lut Gholein, the
    // Pandemonium Fortress and Harrogath, hero at the level centre, over the grey background.
    #[cfg(feature = "world")]
    if want("town") {
        use d2r_map::generation::automap::{AutomapGrid, AutomapTables};
        use d2r_map::generation::seed_pairing::UserSeed;
        use d2r_map::generation::seed_world::{PlanOptions, SeedGenerator};
        let root = std::env::var("D2R_ROOT").map(std::path::PathBuf::from).expect("D2R_ROOT (generator data) for the town frames");
        d2r_assets::gamefiles::require();
        let mut src = d2r_map::generation::assembly::Roots::layout(&root).expect("generator roots");
        let mut read = |p: &str| d2r_assets::source::AssetSource::read(&mut src, p).map(|b| b.bytes().to_vec()).map_err(|e| e.to_string());
        let tables = AutomapTables::load(&mut read).expect("automap tables");
        let mut g = SeedGenerator::open(&root).expect("seed generator");
        for level in [40, 103, 109] {
            let t = std::time::Instant::now();
            let sp = g.level_plan(UserSeed::CommandLine(3101), 0, level, &PlanOptions::default()).expect("town plan");
            let map = AutomapGrid::build(&tables, &sp.plan, &[], &mut read).expect("town automap");
            let centre = map.towns.first().map(|c| c.centre).expect("town pictures");
            let file = sp.plan.pieces.first().map(|p| p.file);
            let mut am = automap::am::Automap::from_map(&device, &queue, format, map, std::path::Path::new(""), automap::am::Layout::Center).expect("town overlay");
            for (layout, name) in [(automap::am::Layout::Center, "full"), (automap::am::Layout::Left, "mini")] {
                am.layout = layout;
                am.update(&device, &queue, [centre[0] * 10., 0., centre[1] * 10.]);
                let rgba = am.composite_rgba(&device, &queue, &background, w, h).expect("town composite");
                let inked = rgba.chunks(4).filter(|p| p[..3] != [40, 40, 40]).count();
                let frame = format!("town{level}_{name}");
                std::fs::write(dir.join(format!("ui_{frame}_1920x1080.rgba")), &rgba).expect("write dump");
                eprintln!("ui_gpu_dump: {frame}: file {file:?}, {} pictures, {} rooms revealed, centre {centre:?}, {inked} pixels inked, {:.0} ms", am.town_pictures(), am.revealed_rooms(), t.elapsed().as_secs_f64() * 1e3);
                assert!(am.town_pictures() > 0);
                written.push((frame, inked));
            }
        }
    }
    if want("corner") {
        // the Loading Screen row's `corner` (the game's logo group, bottom right) on the black frame, at 125 ms
        // (the fade-in half way) and at 1 s.
        let mut logo = super::corner_logo::CornerLogo::default();
        let black: Vec<u8> = std::iter::repeat_n([0u8, 0, 0, 255], (w * h) as usize).flatten().collect();
        let t0 = std::time::Instant::now();
        for name in super::corner_logo::sheet_names(&o.assets) {
            o.assets.sheet(&name);
        }
        logo.quads(&o.assets, [w, h], t0);
        logo.finish_resample();
        for (ms, frame) in [(0u64, ""), (125, "corner_fade"), (1000, "corner_1s")] {
            let quads = logo.quads(&o.assets, [w, h], t0 + std::time::Duration::from_millis(ms));
            if frame.is_empty() {
                continue; // the first show starts the clock
            }
            let mut list = d2r_ui::draw::DrawList::new();
            for (sheet, src, dst, alpha) in &quads {
                list.quad(d2r_ui::draw::Tex::Sheet(sheet.clone()), *src, *dst, [1., 1., 1., *alpha]);
            }
            let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &black, w, h, |enc, view| {
                renderer.encode(&device, &queue, enc, view, &list, o.glyphs(), w, h);
            })
            .expect("corner composite");
            let inked = rgba.chunks(4).filter(|p| p[..3] != [0, 0, 0]).count();
            std::fs::write(dir.join(format!("ui_{frame}_1920x1080.rgba")), &rgba).expect("write dump");
            let rects: Vec<String> = quads.iter().map(|q| format!("{}x{} at [{:.1}, {:.1}, {:.1}, {:.1}]", q.0.frame_w, q.0.h, q.2[0], q.2[1], q.2[2], q.2[3])).collect();
            eprintln!("ui_gpu_dump: {frame}: {} parts {rects:?}, alpha {:.2}, {inked} pixels inked", quads.len(), quads.first().map_or(0., |q| q.3));
            assert_eq!(quads.len(), 4, "the four LoadingScreen widgets");
            written.push((frame.to_string(), inked));
        }
    }
    if want("recbgra") {
        // a BGRA window image reaches the recorder as RGBA with the same values (each texel's channels).
        let (bw, bh) = (w, h);
        let texel = |x: u32, y: u32| [(x * 7 % 256) as u8, (y * 3 % 256) as u8, ((x + y) % 256) as u8, (255 - (x ^ y) % 256) as u8];
        let logical: Vec<u8> = (0..bh).flat_map(|y| (0..bw).flat_map(move |x| texel(x, y))).collect();
        let stored: Vec<u8> = logical.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect(); // BGRA byte order
        let swap = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ui bgra swap"),
            size: wgpu::Extent3d { width: bw, height: bh, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        let extent = wgpu::Extent3d { width: bw, height: bh, depth_or_array_layers: 1 };
        queue.write_texture(swap.as_image_copy(), &stored, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bw * 4), rows_per_image: Some(bh) }, extent);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut conv = super::recorder::BgraToRgba::new(&device, [bw, bh]);
        let row = (bw * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("ui bgra readback"), size: u64::from(row * bh), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("ui bgra") });
        let rgba_tex = conv.rgba(&device, &mut enc, &swap);
        assert_eq!(rgba_tex.format(), wgpu::TextureFormat::Rgba8Unorm, "the recorder's copy takes it");
        enc.copy_texture_to_buffer(rgba_tex.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(bh) } }, extent);
        queue.submit([enc.finish()]).expect("GPU test submission failed");
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        let errors: Vec<String> = pollster::block_on(scope.pop()).into_iter().map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "validation: {errors:?}");
        let got: Vec<u8> = {
            let mapped = buf.slice(..).get_mapped_range().expect("mapped readback");
            (0..bh as usize).flat_map(|y| mapped[y * row as usize..y * row as usize + bw as usize * 4].to_vec()).collect()
        };
        let wrong = got.chunks(4).zip(logical.chunks(4)).filter(|(a, b)| a != b).count();
        eprintln!("ui_gpu_dump: recbgra: {bw}x{bh} Bgra8Unorm -> Rgba8Unorm, {wrong} texels differ, first {:?} (logical {:?})", &got[..4], &logical[..4]);
        assert_eq!(wrong, 0, "every texel keeps its channels");
        assert!(super::recorder::recordable(wgpu::TextureFormat::Bgra8Unorm) && !super::recorder::recordable(wgpu::TextureFormat::Bgra8UnormSrgb));
    }
    for line in menu::module_report() {
        eprintln!("ui_gpu_dump: {line}");
    }
    eprintln!("ui_gpu_dump: adapter {} ({:?}, driver {}), {} frames", info.name, info.backend, info.driver_info, written.len());
    if low { assert_eq!(written.len(), 10); }
    let on = written.iter().find(|w| w.0 == "hud_on").map(|w| w.1).unwrap_or(0);
    let off = written.iter().find(|w| w.0 == "hud_off").map(|w| w.1).unwrap_or(0);
    assert!(!want("menu") || (on > 1000 && off == 0), "the HUD rows show with the HUD on only ({on} / {off})");
    let partial = |name: &str| ["skill_bar", "town", "pets", "corner", "hud_bars", "hud_stamina"].iter().any(|prefix| name.starts_with(*prefix));
    assert!(written.iter().filter(|w| w.0 != "hud_on" && w.0 != "hud_off" && !partial(&w.0)).all(|w| w.1 > 100_000), "{written:?}");
    assert!(written.iter().filter(|w| partial(&w.0)).all(|w| w.1 > if w.0 == "hud_bars_clock_live" { 300 } else { 1000 }), "{written:?}");
}

/// With Quick Cast off by default, a skill key sends the guarded selection unchanged without starting a hold
/// or triggering a press. With Quick Cast on, the same key triggers one press after server confirmation and
/// restores the previous skill on release. Only Display Active Skill Bindings controls the bind bar.
#[test]
fn skill_keys_select_only_by_default_and_cast_with_quick_cast() {
    use crate::presentation::{Action, SkillSide, Snapshot, WeaponSet};
    use std::time::{Duration, Instant};
    let off: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    assert!(!quick_cast::enabled(&off), "Quick Cast Skills defaults to off");
    assert_eq!(skill_keys::binds_shown(&off), super::switch_on(skill_keys::BINDS_ENV), "the bar shows by default (Display Active Skill Bindings default on), Quick Cast off");
    let on: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(store_with(r#"{"format":"d2rvs-options","version":2,"options":{"gameplay.quick_cast":true}}"#)));
    assert_eq!(quick_cast::enabled(&on), super::switch_on(quick_cast::ENV));
    assert_eq!(skill_keys::binds_shown(&on), super::switch_on(skill_keys::BINDS_ENV), "Quick Cast does not change the bar");
    let both_off: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(store_with(r#"{"format":"d2rvs-options","version":2,"options":{"gameplay.quick_cast":true,"gameplay.skill_bindings":false}}"#)));
    assert!(!skill_keys::binds_shown(&both_off), "Display Active Skill Bindings off hides the bar");

    let mut snapshot = Snapshot::default();
    snapshot.hud.right_skill = Some(54); // Teleport on the right button
    let select = Action::SelectSkill { side: SkillSide::Right, skill: 48, source: None, weapon_set: WeaponSet::One, owner: None };
    // Off: the select passes unchanged and nothing casts, also once the server confirms it.
    let mut q = quick_cast::QuickCast::default();
    assert_eq!(quick_cast::on_key(&mut q, false, 0x44, Some(select), &snapshot), Some(select));
    assert!(!q.active(), "no hold without Quick Cast");
    let t0 = Instant::now();
    for (i, hand) in [(Some(54u16), None), (Some(48), None)].into_iter().enumerate() {
        let f = q.frame(|_| hand, true, t0 + Duration::from_millis(30 * i as u64));
        assert_eq!(f, quick_cast::Frame::default(), "no press, hold or restore without Quick Cast");
    }
    q.key(0x44, false);
    assert_eq!(q.frame(|_| (Some(48), None), true, t0 + Duration::from_millis(90)), quick_cast::Frame::default());
    // On: the same key sends the select, presses once after the confirmation and restores Teleport after the release.
    let mut q = quick_cast::QuickCast::default();
    assert_eq!(quick_cast::on_key(&mut q, true, 0x44, Some(select), &snapshot), Some(select));
    assert!(q.active());
    assert_eq!(q.frame(|_| (Some(54), None), true, t0).press, None, "waits for the server");
    let f = q.frame(|_| (Some(48), None), true, t0 + Duration::from_millis(30));
    assert_eq!(f.press, Some(SkillSide::Right), "casts at the cursor once confirmed");
    q.key(0x44, false);
    let f = q.frame(|_| (Some(48), None), true, t0 + Duration::from_millis(60));
    assert_eq!(f.restore.map(|r| r.skill), Some(54), "the right button gets its own skill back");
    assert!(!q.active());
}

/// Exercise all four combinations of Quick Cast Skills and
/// Display Active Skill Bindings. The bar shows iff Display Active Skill Bindings is on, with every bound skill; Quick
/// Cast only decides whether the key casts (a hold starts) or only selects.
#[test]
fn skill_bar_follows_bindings_option_and_quick_cast_only_changes_the_key() {
    use crate::presentation::{Action, SkillHotkey, SkillSide, SkillsView, Snapshot, WeaponSet};
    use d2r_ui::playtest_hud::Icon;
    let mut view = SkillsView::default();
    for (slot, skill) in [(0usize, 36u16), (2, 38), (5, 54)] {
        view.hotkeys[slot] = Some(SkillHotkey { skill, side: SkillSide::Right, source: None });
    }
    let mut snapshot = Snapshot { skills: Some(std::sync::Arc::new(view)), ..Default::default() };
    snapshot.hud.right_skill = Some(54);
    let mut keys: [Option<String>; 16] = Default::default();
    for (i, k) in [(0usize, "D"), (2, "L"), (5, "Q"), (7, "X")] {
        keys[i] = Some(k.to_string());
    }
    let icon_of = |id: u16| Some(Icon { sheet: "Spells/Sorceress/SoSkillicon", frame: u32::from(id - 36) * 2 });
    let select = Action::SelectSkill { side: SkillSide::Right, skill: 36, source: None, weapon_set: WeaponSet::One, owner: None };
    for (qc, sb) in [(false, false), (false, true), (true, false), (true, true)] {
        let doc = format!(r#"{{"format":"d2rvs-options","version":2,"options":{{"gameplay.quick_cast":{qc},"gameplay.skill_bindings":{sb}}}}}"#);
        let st: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(store_with(&doc)));
        let shown = skill_keys::binds_shown(&st);
        assert_eq!(shown, sb && super::switch_on(skill_keys::BINDS_ENV), "quick cast {qc}, bindings {sb}: the bar follows the bindings row");
        let binds = skill_keys::bind_row(shown, &snapshot, icon_of, |_, _| false, &keys);
        if shown {
            let got: Vec<_> = binds.iter().map(|b| (b.hotkey, b.icon.map(|i| i.frame))).collect();
            assert_eq!(got, vec![(Some("D"), Some(0)), (Some("L"), Some(4)), (Some("Q"), Some(36))], "every bound skill with a key, slot order");
        } else {
            assert!(binds.is_empty());
        }
        let enabled = quick_cast::enabled(&st);
        assert_eq!(enabled, qc && super::switch_on(quick_cast::ENV));
        let mut q = quick_cast::QuickCast::default();
        assert_eq!(quick_cast::on_key(&mut q, enabled, 0x44, Some(select), &snapshot), Some(select), "the select goes out either way");
        assert_eq!(q.active(), enabled, "quick cast {qc}, bindings {sb}: only Quick Cast makes the key cast");
    }
}

/// In town a skill without skills.txt `InTown` draws
/// red in the bar and on the HUD buttons; an `InTown` skill, any skill out of town, an unknown skill and a missing
/// table stay untinted. The tint is the measured multiply.
#[test]
fn town_red_marks_skills_without_intown_in_town_only() {
    use crate::presentation::{SkillHotkey, SkillSide, SkillsView, Snapshot};
    use d2r_ui::playtest_hud::{Icon, LowerHud, UNUSABLE_TINT};
    // skills.txt rows 0-3: Attack (InTown 0), Kick (InTown 0), Throw (InTown 0), Unsummon (InTown 1).
    let table = skill_use_table(&[(0, "1\t\t\t\t\t0\t0\t8\t"), (1, "1\t0\t\t\t\t0\t0\t8\t"), (2, "1\t\t\t\t\t0\t0\t8\t"), (3, "1\t1\t\t\t\t0\t0\t8\t")]);
    let in_town = skill_use::Rule::with(Some(&table), true, None, None);
    assert!(in_town.unusable(0, None), "Attack in town");
    assert!(!in_town.unusable(3, None), "an InTown skill");
    assert!(!skill_use::Rule::with(Some(&table), false, None, None).unusable(0, None), "out of town");
    assert!(!in_town.unusable(99, None), "no row: the server decides");
    assert!(!skill_use::Rule::with(None, true, None, None).unusable(0, None), "no table: the server decides");
    for (level, town) in [(Some(1u16), true), (Some(40), true), (Some(75), true), (Some(103), true), (Some(109), true), (Some(2), false), (None, false)] {
        // For clientsorc bug 2232, the bar and cast gate both read `hero_town` regardless of room level.
        let s = Snapshot { world_level: level, hero_town: town, ..Default::default() };
        assert_eq!(skill_use::in_town(&s), town, "level {level:?}");
        assert!(!skill_use::in_town(&Snapshot { world_level: level, ..Default::default() }), "level {level:?} alone");
    }
    let out = Snapshot { world_level: Some(2), ..Default::default() };
    assert!(!skill_use::Rule::of(&out).unusable(0, None), "out of town Attack stays untinted");

    let mut view = SkillsView::default();
    for (slot, skill) in [(0usize, 0u16), (1, 3), (2, 2)] {
        view.hotkeys[slot] = Some(SkillHotkey { skill, side: SkillSide::Right, source: None });
    }
    let mut snapshot = Snapshot { skills: Some(std::sync::Arc::new(view)), world_level: Some(1), hero_town: true, ..Default::default() };
    snapshot.hud.left_skill = Some(0);
    snapshot.hud.right_skill = Some(3);
    let mut keys: [Option<String>; 16] = Default::default();
    for (i, k) in ["D", "J", "L"].into_iter().enumerate() {
        keys[i] = Some(k.to_string());
    }
    let icon_of = |id: u16| Some(Icon { sheet: "Spells/Sorceress/SoSkillicon", frame: u32::from(id) });
    let rule = skill_use::Rule::with(Some(&table), true, snapshot.skills.as_deref(), None);
    let binds = skill_keys::bind_row(true, &snapshot, icon_of, |id, source| rule.unusable(id, source), &keys);
    assert_eq!(binds.iter().map(|b| b.unusable).collect::<Vec<_>>(), vec![true, false, true], "Attack and Throw red, Unsummon not");
    let mut lower = LowerHud::default();
    rule.mark_hud(&mut lower, &snapshot);
    assert!(lower.left_skill.unusable && !lower.right_skill.unusable, "left Attack red, right Unsummon not");
    snapshot.hud.right_skill = Some(2);
    rule.mark_hud(&mut lower, &snapshot);
    assert!(lower.right_skill.unusable, "right Throw red");
    assert_eq!(UNUSABLE_TINT, [0.924, 0.232, 0.232, 1.0], "reference skill bar tint for unusable skills");
}

/// A synthetic skills.txt: rows 0..=max, each `(id, "InGame\tInTown\tpassive\taura\tscroll\tmana\tlvlmana\tmanashift\tstartmana")`,
/// unlisted rows all blank (InGame 0).
fn skill_use_table(rows: &[(u16, &str)]) -> skill_use::UseTable {
    let head = "skill\t*Id\tInGame\tInTown\tpassive\taura\tscroll\tmana\tlvlmana\tmanashift\tstartmana\tminmana";
    let max = rows.iter().map(|r| r.0).max().unwrap_or(0);
    let body: Vec<String> = (0..=max)
        .map(|id| {
            let cells = rows.iter().find(|r| r.0 == id).map_or("\t\t\t\t\t\t\t0\t", |r| r.1);
            format!("s{id}\t{id}\t{cells}\t9")
        })
        .collect();
    skill_use::UseTable::parse(&format!("{head}\n{}\n", body.join("\n"))).expect("table")
}

/// Only confirmed failures tint a skill red. Codes 0 and 6 stay untinted.
/// The cost ignores `minmana` (9 in every fixture row).
#[test]
fn skill_use_follows_the_classic_use_codes() {
    use crate::presentation::{SelectableSkill, SkillsView};
    use skill_use::{UseInputs, UseState};
    // Row 0 own skill: mana 10, lvlmana 2, manashift 8 (whole points). Row 1 InGame 0. Row 2 passive. Row 3 aura.
    // Row 4 scroll. Row 5 startmana 6, mana 1 << 7 (half a point). Row 6 mana 255 at shift 0 (255/256 of a point).
    let table = skill_use_table(&[
        (0, "1\t1\t\t\t\t10\t2\t8\t"),
        (1, "\t1\t\t\t\t0\t0\t8\t"),
        (2, "1\t1\t1\t\t\t0\t0\t8\t"),
        (3, "1\t1\t\t1\t\t5\t1\t8\t"),
        (4, "1\t1\t\t\t1\t0\t0\t8\t"),
        (5, "1\t1\t\t\t\t1\t0\t7\t6"),
        (6, "1\t1\t\t\t\t255\t0\t0\t"),
    ]);
    let row = |id| *table.row(id).expect("row");
    let i = |level: Option<u16>, mana: Option<u32>, item: bool, quantity: Option<u8>| UseInputs { level, mana, item, quantity };
    let full = i(Some(1), Some(1000), false, None);
    assert_eq!(skill_use::use_state(&row(0), &full), UseState::Usable);
    assert_eq!(skill_use::use_state(&row(1), &full), UseState::Disabled, "3: InGame clear");
    assert_eq!(skill_use::use_state(&row(1), &i(Some(0), None, false, None)), UseState::Disabled, "3 before 7");
    assert_eq!(skill_use::use_state(&row(0), &i(Some(0), Some(1000), false, None)), UseState::NoLevel, "7: level 0");
    assert_eq!(skill_use::use_state(&row(3), &i(Some(0), None, false, None)), UseState::NoLevel, "7 before 6");
    assert_eq!(skill_use::use_state(&row(3), &i(Some(5), Some(0), false, None)), UseState::Aura, "6 before the mana test");
    assert_eq!(skill_use::use_state(&row(2), &full), UseState::Passive, "5");
    assert_eq!(skill_use::use_state(&row(4), &i(None, None, false, Some(0))), UseState::NoQuantity, "2: no uses left");
    assert_eq!(skill_use::use_state(&row(4), &i(None, None, false, Some(3))), UseState::Usable);
    assert_eq!(skill_use::use_state(&row(4), &i(None, None, false, None)), UseState::Usable, "uses not confirmed");
    // 1: cost (lvlmana * (level - 1) + mana) << manashift; level 1 -> 10 points, level 6 -> 20 points.
    assert_eq!(skill_use::use_state(&row(0), &i(Some(1), Some(10), false, None)), UseState::Usable, "10 of 10");
    assert_eq!(skill_use::use_state(&row(0), &i(Some(1), Some(9), false, None)), UseState::NoMana, "9 of 10");
    assert_eq!(skill_use::use_state(&row(0), &i(Some(6), Some(19), false, None)), UseState::NoMana, "19 of 20");
    assert_eq!(skill_use::use_state(&row(0), &i(Some(6), Some(20), false, None)), UseState::Usable);
    assert_eq!(skill_use::use_state(&row(0), &i(None, Some(0), false, None)), UseState::Usable, "level not confirmed");
    assert_eq!(skill_use::use_state(&row(0), &i(Some(1), None, false, None)), UseState::Usable, "mana not confirmed");
    // A whole-point HUD mana of 0 may hide up to 255/256 of a point: a 255/256 cost is not surely short at 0 points.
    assert_eq!(skill_use::use_state(&row(6), &i(Some(1), Some(0), false, None)), UseState::Usable, "the HUD rounds down");
    // Item skills: charges, not mana.
    assert_eq!(skill_use::use_state(&row(0), &i(Some(3), Some(0), true, Some(2))), UseState::Usable, "charges left, no mana");
    assert_eq!(skill_use::use_state(&row(0), &i(Some(3), Some(1000), true, Some(0))), UseState::NoMana, "1: no charges");
    // startmana: 6 points before the half-point cost.
    assert_eq!(skill_use::use_state(&row(5), &i(Some(1), Some(5), false, None)), UseState::NoMana, "startmana 6 at 5");
    assert_eq!(skill_use::use_state(&row(5), &i(Some(1), Some(6), false, None)), UseState::Usable, "startmana 6 at 6");
    for (state, red) in [(UseState::Usable, false), (UseState::Aura, false), (UseState::NoMana, true), (UseState::NoQuantity, true), (UseState::Disabled, true), (UseState::Passive, true), (UseState::NoLevel, true)] {
        assert_eq!(state.red(), red, "{state:?}");
    }

    // The frame rule reads the confirmed ranks, uses and charges of the exact owner.
    let view = SkillsView {
        effective_ranks: vec![(0, 6), (3, 0)],
        selectable: vec![
            SelectableSkill { id: 0, quantity: None, source: None, charge_rank: None },
            SelectableSkill { id: 0, quantity: Some(0), source: Some(0x77), charge_rank: Some(4) },
            SelectableSkill { id: 4, quantity: Some(0), source: None, charge_rank: None },
        ],
        ..Default::default()
    };
    let rule = skill_use::Rule::with(Some(&table), false, Some(&view), Some(15));
    assert_eq!(rule.inputs(0, None), i(Some(6), Some(15), false, None));
    assert_eq!(rule.inputs(0, Some(0x77)), i(Some(4), Some(15), true, Some(0)));
    assert!(rule.unusable(0, None), "own rank 6: 20 points, 15 left");
    assert!(rule.unusable(0, Some(0x77)), "the item's charges are out");
    assert!(rule.unusable(3, None), "aura at rank 0: code 7");
    assert!(rule.unusable(4, None), "scroll out of uses");
    // In the case, a scroll skill without any 0x22 (never held a tome) is red once the list is confirmed.
    let no_tome = SkillsView { effective_ranks: vec![(4, 1)], ..Default::default() };
    assert_eq!(skill_use::Rule::with(Some(&table), false, Some(&no_tome), Some(15)).inputs(4, None).quantity, Some(0));
    assert!(skill_use::Rule::with(Some(&table), false, Some(&no_tome), Some(15)).unusable(4, None), "no tome: red");
    assert!(!skill_use::Rule::with(Some(&table), false, None, Some(15)).unusable(4, None), "no list yet: not red");
    let tome = SkillsView { selectable: vec![SelectableSkill { id: 4, quantity: Some(3), source: None, charge_rank: None }], ..Default::default() };
    assert!(!skill_use::Rule::with(Some(&table), false, Some(&tome), Some(15)).unusable(4, None), "3 charges");
    assert!(rule.unusable(2, None) && rule.unusable(1, None), "passive, not in game");
    assert!(!skill_use::Rule::with(Some(&table), false, Some(&view), Some(25)).unusable(0, None), "25 points pay 20");
    let aura = SkillsView { effective_ranks: vec![(3, 2)], ..Default::default() };
    assert!(!skill_use::Rule::with(Some(&table), false, Some(&aura), Some(0)).unusable(3, None), "6: an aura is never red");
    // The town rule adds red to a usable skill only.
    let town = skill_use_table(&[(0, "1\t\t\t\t\t0\t0\t8\t")]);
    assert!(skill_use::Rule::with(Some(&town), true, None, Some(50)).unusable(0, None));
    assert!(!skill_use::Rule::with(Some(&town), false, None, Some(50)).unusable(0, None));
}

/// Round 3 (1): Quick Cast waits for the server's select, presses once, holds while the key is down and restores the
/// earlier skill after the release; a second key keeps the first restore; an unconfirmed select casts nothing.
#[test]
fn quick_cast_waits_for_the_server_then_casts_holds_and_restores() {
    use crate::presentation::SkillSide::{Left, Right};
    use quick_cast::{QuickCast, Select, CONFIRM_TIMEOUT};
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let nova = Select { side: Right, skill: 48, source: None };
    let mut q = QuickCast::default();
    // The right hand holds Teleport (54); the key asks for Nova (48).
    assert_eq!(q.press(0x31, nova, (Some(54), None), t0), Some(nova), "the select goes out");
    let mut hand = (Some(54u16), None);
    let f = q.frame(|_| hand, true, t0);
    assert_eq!(f.press, None, "no press before the server confirms");
    hand = (Some(48), None); // the server confirms the select (0x23)
    let f = q.frame(|_| hand, true, t0 + Duration::from_millis(30));
    assert_eq!(f.press, Some(Right), "one press once confirmed");
    assert!(f.held_right && f.restore.is_none());
    let f = q.frame(|_| hand, true, t0 + Duration::from_millis(60));
    assert_eq!((f.press, f.held_right), (None, true), "held, no second press");
    q.key(0x32, false);
    assert!(q.frame(|_| hand, true, t0 + Duration::from_millis(70)).held_right, "another key's release changes nothing");
    q.key(0x31, false);
    let f = q.frame(|_| hand, true, t0 + Duration::from_millis(90));
    assert_eq!(f.restore, Some(Select { side: Right, skill: 54, source: None }), "Teleport comes back");
    assert!(!q.active());

    // The hand already holds the skill: no select, a press at once, no restore needed.
    let mut q = QuickCast::default();
    assert_eq!(q.press(0x31, nova, (Some(48), None), t0), None);
    assert_eq!(q.frame(|_| (Some(48), None), true, t0).press, Some(Right));
    q.key(0x31, false);
    assert_eq!(q.frame(|_| (Some(48), None), true, t0).restore, None);

    // A second key while the first is held keeps the first restore.
    let mut q = QuickCast::default();
    q.press(0x31, nova, (Some(54), None), t0);
    let frost = Select { side: Right, skill: 40, source: None };
    assert_eq!(q.press(0x32, frost, (Some(48), None), t0), Some(frost));
    assert_eq!(q.frame(|_| (Some(40), None), true, t0).press, Some(Right));
    q.key(0x32, false);
    assert_eq!(q.frame(|_| (Some(40), None), true, t0).restore.map(|s| s.skill), Some(54));

    // The server never confirms: nothing is cast; after the timeout the hold ends.
    let mut q = QuickCast::default();
    q.press(0x31, nova, (Some(54), None), t0);
    q.key(0x31, false);
    assert_eq!(q.frame(|_| (Some(54), None), true, t0), Default::default(), "waits for the confirmation after the release");
    let f = q.frame(|_| (Some(54), None), true, t0 + CONFIRM_TIMEOUT);
    assert_eq!((f.press, f.restore), (None, None), "the hand still holds Teleport: nothing to restore");
    assert!(!q.active());

    // The gate closes (a panel or the menu takes the input): the hold ends and restores.
    let mut q = QuickCast::default();
    let charge = Select { side: Left, skill: 107, source: Some(9) };
    q.press(0x33, charge, (Some(0), None), t0);
    let f = q.frame(|_| (Some(107), Some(9)), false, t0);
    assert_eq!((f.press, f.restore), (None, Some(Select { side: Left, skill: 0, source: None })));
}

/// sorc-skills2 (CL1.skill-45): an ordinary left-hand Ice Blast (45) hotkey selects for the left hand, waits for the
/// server, presses the left button once, holds while the key is down and restores the earlier left skill (Attack 0);
/// the right hand is never touched.
#[test]
fn quick_cast_left_ice_blast_restores_the_left_skill() {
    use crate::presentation::SkillSide::{Left, Right};
    use quick_cast::{QuickCast, Select};
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let ice_blast = Select { side: Left, skill: 45, source: None };
    let mut q = QuickCast::default();
    assert_eq!(q.press(0x45, ice_blast, (Some(0), None), t0), Some(ice_blast), "the left select goes out");
    let mut left: quick_cast::HandSkill = (Some(0), None);
    let right: quick_cast::HandSkill = (Some(54), None);
    let hand = |side: crate::presentation::SkillSide, left: quick_cast::HandSkill| if side == Left { left } else { right };
    let f = q.frame(|s| hand(s, left), true, t0);
    assert_eq!(f.press, None, "no press before the server confirms the left skill");
    left = (Some(45), None);
    let f = q.frame(|s| hand(s, left), true, t0 + Duration::from_millis(30));
    assert_eq!(f.press, Some(Left), "one left press once confirmed");
    assert!(f.held_left && !f.held_right && f.restore.is_none());
    assert_eq!(q.frame(|s| hand(s, left), true, t0 + Duration::from_millis(60)).press, None, "no second press");
    q.key(0x45, false);
    let f = q.frame(|s| hand(s, left), true, t0 + Duration::from_millis(90));
    assert_eq!(f.restore, Some(Select { side: Left, skill: 0, source: None }), "Attack comes back to the left hand");
    assert!(f.restore.is_some_and(|r| r.side != Right) && !q.active());
}

#[test]
fn quick_cast_fast_tap_separates_press_and_restore() {
    use crate::presentation::SkillSide::Right;
    use quick_cast::{QuickCast, Select};
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let nova = Select { side: Right, skill: 48, source: None };
    let mut q = QuickCast::default();
    // Right hand holds Teleport (54); user taps the Nova hotkey and releases it BEFORE server 0x23 arrives.
    assert_eq!(q.press(0x44, nova, (Some(54), None), t0), Some(nova));
    q.key(0x44, false);
    assert_eq!(q.frame(|_| (Some(54), None), true, t0 + Duration::from_millis(16)), Default::default());
    // Frame N: server confirms Nova (48) -> press fires WITHOUT restoring on the same frame.
    let f1 = q.frame(|_| (Some(48), None), true, t0 + Duration::from_millis(32));
    assert_eq!(f1.press, Some(Right), "cast fires on confirmation frame");
    assert_eq!(f1.restore, None, "restore waits one frame so PointerCast and SelectSkill never race");
    assert!(q.active(), "hold stays alive one frame to emit restore");
    // Frame N+1: restore goes out cleanly and the hold finishes.
    let f2 = q.frame(|_| (Some(48), None), true, t0 + Duration::from_millis(48));
    assert_eq!(f2.press, None);
    assert_eq!(f2.restore, Some(Select { side: Right, skill: 54, source: None }));
    assert!(!q.active());
}

/// Skills 1-8 default to F1-F8, Belt 1-4 default to 1-4, Show Belt defaults to `` ` ``, and Skills 9-16 stay unbound.
/// The client stores editable bindings in its own Controls document. A custom binding replaces its row. Check the skill
/// and belt commands and the Quick Cast and Display Active Skill Bindings options.
#[test]
fn skill_keys_use_function_keys_and_the_belt_keeps_the_digits() {
    use d2r_ui::bindings::game_keys::{GameCommand as G, GameKeys};
    use d2r_ui::bindings::Bindings;
    let k = |vk: u16| Some(Input::Key(vk));
    let row = |id: &str| COMMANDS.iter().position(|c| c.id == id).unwrap();
    let defaults = skill_keys::client_defaults();
    assert_eq!(skill_keys::SKILL_KEYS, [0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77]);
    assert_eq!(skill_keys::BELT_SHOW_KEY, 0xC0);
    assert_eq!(skill_keys::BELT_KEYS, [0x31, 0x32, 0x33, 0x34]);
    for (n, vk) in skill_keys::SKILL_KEYS.iter().enumerate() {
        assert_eq!(defaults.slots[row(&format!("skill{}", n + 1))], [k(*vk), None]);
    }
    for n in 9..=16u8 {
        assert_eq!(defaults.slots[row(&format!("skill{n}"))], [None, None]);
    }
    assert_eq!(defaults.slots[row("belt_show")], [k(skill_keys::BELT_SHOW_KEY), None]);
    for (c, vk) in skill_keys::BELT_KEYS.iter().enumerate() {
        assert_eq!(defaults.slots[row(&format!("belt{}", c + 1))], [k(*vk), None]);
    }
    assert_eq!(defaults.slots[row("zoom")], [k(0x46), None], "the installed Zoom key");
    assert_eq!(defaults.slots[row("weapons")], [k(0x57), None], "the installed Swap Weapons key");
    assert_eq!(defaults.slots[row("record")], [k(0x4B), None]);
    let every: Vec<_> = defaults.slots.iter().flatten().flatten().copied().collect();
    for input in &every {
        assert_eq!(every.iter().filter(|i| *i == input).count(), 1, "{input:?} has one row in the client's defaults");
    }
    assert_eq!(Bindings::default().slots[row("skill1")], [k(0x31), None], "the viewer keeps its digits");

    {
        let keys = skill_keys::client_keys(GameKeys::defaults(), &defaults);
        for n in 1..=8u8 {
            assert_eq!(keys.inputs(G::Skill(n)), [k(0x6F + u16::from(n)), None], "Skill {n}: F{n}");
        }
        assert_eq!(keys.inputs(G::Skill(9)), [None, None]);
        assert_eq!(keys.inputs(G::BeltShow), [k(0xC0), None], "Show Belt keeps backquote");
        for c in 1..=4u8 {
            assert_eq!(keys.inputs(G::Belt(c)), [k(0x30 + u16::from(c)), None], "Belt {c} keeps its digit");
        }
        assert_eq!(keys.inputs(G::Zoom), [k(0x46), None], "the key file's zoom stays");
        assert_eq!(keys.command_of(Input::Key(0x31), &[G::Belt(1), G::Skill(1)]), Some(G::Belt(1)));
        assert_eq!(keys.command_of(Input::Key(0x70), &[G::Belt(1), G::Skill(1)]), Some(G::Skill(1)));
        assert_eq!(keys.label(G::Skill(1), &|_| None).as_deref(), Some("F1"), "the label names F1");
    }

    // The viewer's rows in the client differ from the client's defaults: Skill 1-8 on digits, belt rows unbound.
    let keys = skill_keys::client_keys(GameKeys::defaults(), &Bindings::default());
    assert_eq!(keys.inputs(G::Skill(1)), [k(0x31), None]);
    assert_eq!(keys.inputs(G::Belt(1)), [None, None]);

    // The user's own Controls keys: Skill 1 on 1 only (the untouched belt gives it up), Skill 9 on Z.
    let mut b = defaults.clone();
    b.slots[row("skill1")] = [k(0x31), None];
    b.slots[row("skill9")] = [k(0x5A), None];
    let keys = skill_keys::client_keys(GameKeys::defaults(), &b);
    assert_eq!(keys.inputs(G::Skill(1)), [k(0x31), None]);
    assert_eq!(keys.inputs(G::Skill(2)), [k(0x71), None]);
    assert_eq!(keys.inputs(G::Skill(9)), [k(0x5A), None]);
    assert_eq!(keys.inputs(G::Belt(1)), [None, None], "the digit 1 is a skill key now");
    assert!(keys.notes.iter().any(|n| n.contains("Belt 1 gave")), "{:?}", keys.notes);

    // The client's Controls document: missing = the client's defaults; a saved file over the client's defaults.
    let mut opts = d2r_ui::options::Options::in_memory();
    opts.set_host(support::CLIENT);
    assert_eq!(opts.bindings(), &defaults);
    let text = Bindings { slots: b.slots.clone() }.to_text();
    assert_eq!(Bindings::from_text_over(&text, skill_keys::client_defaults()), b);
    let partial = r#"{"version":1,"bindings":{"skill1":["key:0x31",null]}}"#;
    let over = Bindings::from_text_over(partial, skill_keys::client_defaults());
    assert_eq!(over.slots[row("skill1")], [k(0x31), None]);
    assert_eq!(over.slots[row("skill2")], [k(0x71), None], "a missing row takes the client's default");
    assert_eq!(over.slots[row("belt1")], [None, None], "legacy skill1=1 yields belt1");
    assert_eq!(support::CLIENT.keys.map(|k| k.doc), Some("keybindings-client.json"));

    // A Controls Apply is seen once.
    let mut seen = None;
    assert!(!skill_keys::bindings_changed(&mut seen, &Bindings::default()), "the first look is the start");
    assert!(!skill_keys::bindings_changed(&mut seen, &Bindings::default()));
    assert!(skill_keys::bindings_changed(&mut seen, &b));
    assert!(!skill_keys::bindings_changed(&mut seen, &b));

    for id in ["skill1", "skill8", "skill16", "weapons", "belt_show", "belt1", "belt2", "belt3", "belt4"] {
        assert_eq!(support::command(id), Support::Applies, "{id}");
    }
    for id in ["gameplay.quick_cast", "gameplay.skill_bindings"] {
        assert_eq!(support::option(id), Support::Applies, "{id}");
    }
}

#[test]
fn belt_controls_live_override_round_trip_and_ctrl_menu_input() {
    use d2r_ui::bindings::game_keys::{GameCommand as G, GameKeys};
    let row = |id: &str| COMMANDS.iter().position(|c| c.id == id).unwrap();
    let belt_show = row("belt_show");
    let belt1 = row("belt1");
    let belt4 = row("belt4");

    assert_eq!(support::command("belt_show"), Support::Applies);
    assert_eq!(support::command("belt1"), Support::Applies);

    let mut opts = d2r_ui::options::Options::in_memory();
    opts.set_host(support::CLIENT);
    opts.begin_edit();
    opts.start_capture(belt_show, 0);
    opts.capture_key(Input::Key(0x59));
    opts.start_capture(belt1, 0);
    opts.capture_key(Input::Key(0x51));
    opts.start_capture(belt4, 0);
    opts.capture_key(Input::Key(0x45));
    opts.apply();
    opts.reload();

    let keys = skill_keys::client_keys(GameKeys::defaults(), opts.bindings());
    assert_eq!(keys.inputs(G::BeltShow), [Some(Input::Key(0x59)), None]);
    assert_eq!(keys.inputs(G::Belt(1)), [Some(Input::Key(0x51)), None]);
    assert_eq!(keys.inputs(G::Belt(2)), [Some(Input::Key(0x32)), None]);
    assert_eq!(keys.inputs(G::Belt(3)), [Some(Input::Key(0x33)), None]);
    assert_eq!(keys.inputs(G::Belt(4)), [Some(Input::Key(0x45)), None]);
    assert_eq!(keys.command_of(Input::Key(0x31), &[G::Belt(1)]), None);
    assert_eq!(keys.command_of(Input::Key(0x51), &[G::Belt(1)]), Some(G::Belt(1)));
    assert_eq!(keys.command_of(Input::Key(0xC0), &[G::BeltShow]), None);
    assert_eq!(keys.command_of(Input::Key(0x59), &[G::BeltShow]), Some(G::BeltShow));

    let mut b = skill_keys::client_defaults();
    b.assign(row("zoom"), 0, Input::CtrlKey(0x46));
    assert_eq!(menu::viewer_input_with_mods(0x46, false, true), Input::CtrlKey(0x46));
    assert_eq!(menu::viewer_input_with_mods(0x46, true, false), Input::ShiftKey(0x46));
    assert_eq!(menu::viewer_input_with_mods(0x11, false, true), Input::Key(0x11));
    assert!(menu::command_key(&b, "zoom", menu::viewer_input_with_mods(0x46, false, true)));
    assert!(!menu::command_key(&b, "zoom", menu::viewer_input_with_mods(0x46, false, false)));
}

/// Round 3 (1): the bind row lists the server's hotkey slots that carry a skill with an icon and a key, in slot
/// order, with the item quantity; nothing while hidden.
#[test]
fn bind_row_lists_the_bound_slots_in_slot_order() {
    use crate::presentation::{SelectableSkill, SkillHotkey, SkillSide, SkillsView, Snapshot};
    use d2r_ui::playtest_hud::Icon;
    let mut view = SkillsView::default();
    view.hotkeys[0] = Some(SkillHotkey { skill: 54, side: SkillSide::Right, source: None });
    view.hotkeys[2] = Some(SkillHotkey { skill: 220, side: SkillSide::Right, source: Some(7) });
    view.hotkeys[3] = Some(SkillHotkey { skill: 48, side: SkillSide::Right, source: None }); // no key for slot 4
    view.hotkeys[5] = Some(SkillHotkey { skill: 999, side: SkillSide::Left, source: None }); // no icon
    view.selectable.push(SelectableSkill { id: 220, quantity: Some(12), source: Some(7), charge_rank: None });
    let snapshot = Snapshot { skills: Some(std::sync::Arc::new(view)), ..Default::default() };
    let mut keys: [Option<String>; 16] = Default::default();
    for (i, k) in [(0, "1"), (2, "3"), (5, "6")] {
        keys[i] = Some(k.to_string());
    }
    let icon_of = |id: u16| (id != 999).then_some(Icon { sheet: "Spells/Sorceress/SoSkillicon", frame: u32::from(id % 30) });
    let row = skill_keys::bind_row(true, &snapshot, icon_of, |_, _| false, &keys);
    assert_eq!(row.iter().map(|s| s.hotkey).collect::<Vec<_>>(), [Some("1"), Some("3")]);
    assert_eq!(row[1].quantity, Some(12));
    assert!(skill_keys::bind_row(false, &snapshot, icon_of, |_, _| false, &keys).is_empty());
}

/// Round 3 (2): the recorder takes the Controls row `record` (K), not while typing; the HUD key row names the bound
/// key; the record rows apply in the world host build (the viewer's recorder) and say why not elsewhere.
#[test]
fn recorder_takes_the_record_row_and_names_its_key() {
    use d2r_ui::bindings::Bindings;
    let b = Bindings::default();
    assert!(recorder::is_record_key(&b, 0x4B), "K");
    assert!(!recorder::is_record_key(&b, 0x78), "F9 is the viewer's alias only");
    let mut r = recorder::Rec::default();
    assert_eq!(r.key(&b, 0x4B, false), recorder::available(), "taken when this build records");
    assert!(!r.key(&b, 0x4B, true), "typing: the key goes to the text box");
    assert!(!r.key(&b, 0x4C, false));
    assert!(!r.recording() && r.hud_line().is_none());
    let hint = recorder::hud_hint(&b, &|_| None);
    assert_eq!(hint.as_deref(), recorder::available().then_some("{K} REC"));
    let want = if cfg!(feature = "map-record") { Support::Applies } else { Support::NotYet("this build has no world host (feature world)") };
    assert_eq!(support::command("record"), want);
    for id in ["record.encoder", "record.codec", "record.quality", "record.audio", "record:status", "binding:record"] {
        assert_eq!(support::option(id), want, "{id}");
    }
    assert!(recorder::out_dir().is_absolute() || std::env::var_os(recorder::DIR_ENV).is_some());
    // a BGRA window records through the conversion pass; sRGB or other layouts are refused
    use wgpu::TextureFormat as F;
    assert!([F::Rgba8Unorm, F::Rgba16Float, F::Bgra8Unorm].into_iter().all(recorder::recordable));
    assert!(![F::Bgra8UnormSrgb, F::Rgba8UnormSrgb, F::Rgb10a2Unorm].into_iter().any(recorder::recordable));
    let src = include_str!("recorder.rs");
    assert!(src.contains("if swap.format() == wgpu::TextureFormat::Bgra8Unorm { bgra.get_or_insert_with("), "the capture takes the RGBA copy");
    assert!(src.contains("l.bgra = None;"), "freed when the recording ends");
}

/// Round 3 (3): the start-up movie rows. The intro row starts logoanim with its sound; off (the row) gives nothing;
/// the loading row needs the world host build and is off with `off`; a skip ends the realm window's movie at once.
#[test]
fn intro_rows_open_the_installed_logo_movies() {
    use d2r_ui::options::store::viewer::ids;
    let shared = |doc: &str| -> store::Shared { std::sync::Arc::new(std::sync::RwLock::new(store_with(doc))) };
    let on = shared(r#"{"format":"d2rvs-options","version":2,"options":{}}"#);
    let off = shared(r#"{"format":"d2rvs-options","version":2,"options":{"viewer.intro_video":false,"viewer.loading_screen":"off"}}"#);
    assert!(intro::intro_on(&on), "the intro row is on by default");
    assert!(!intro::intro_on(&off));
    assert_eq!(intro::loading_on(&on), cfg!(feature = "world"));
    assert!(!intro::loading_on(&off));
    assert!(!intro::start_intro(&off).active());
    assert_eq!(intro::LOGO_ANIM, ("data/hd/global/video/logoanim.webm", "data/hd/local/video/logoanim.flac"));
    assert_eq!(intro::LOGO_LOOP, "data/hd/global/video/logoloop.webm");
    assert_eq!(support::option(ids::INTRO_VIDEO), Support::Applies);
    let want = if cfg!(feature = "world") { Support::Applies } else { Support::NotYet("this build has no world host (feature world)") };
    assert_eq!(support::option(ids::LOADING_SCREEN), want);
}

/// Round 3 (4): the automap keys and rows. Tab (the game key AutoMap) and M toggle, Shift+M cycles the layout and
/// writes the Automap Size row; the rows are read as the map takes them; the verdicts follow the world host build.
#[test]
fn automap_keys_and_rows_follow_the_bindings_and_the_store() {
    use automap::{map_key, next_size, MapKey, Rows};
    use d2r_ui::bindings::Bindings;
    let b = Bindings::default();
    let tab = [Some(Input::Key(0x09)), None];
    assert_eq!(map_key(&b, tab, Input::Key(0x4D)), Some(MapKey::Toggle), "M");
    assert_eq!(map_key(&b, tab, Input::ShiftKey(0x4D)), Some(MapKey::Layout), "Shift+M");
    assert_eq!(map_key(&b, tab, Input::Key(0x09)), Some(MapKey::Toggle), "Tab, the game key");
    assert_eq!(map_key(&b, [None, None], Input::Key(0x09)), None);
    assert_eq!(map_key(&b, tab, Input::Key(0x4E)), None);
    assert_eq!((next_size("center"), next_size("left"), next_size("right")), ("left", "right", "center"));
    let shared: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(store_with(r#"{"format":"d2rvs-options","version":2,"options":{"gameplay.automap_auto_open":"open","gameplay.automap_opacity":85}}"#)));
    let rows = Rows::of(&shared.read().unwrap());
    assert_eq!(rows, Rows { size: "center".into(), opacity: 85, fade: "no".into(), center: true, auto_open: true, show_party: true, show_names: true });
    let mut map = automap::Automap::default();
    assert_eq!(map.key(Some(MapKey::Layout), &shared), automap::available());
    if automap::available() {
        assert_eq!(Rows::of(&shared.read().unwrap()).size, "left", "Shift+M writes the row");
    }
    assert!(!map.key(None, &shared) && !map.visible());
    let want = if cfg!(feature = "world") { Support::Applies } else { Support::NotYet("this build has no world host (feature world)") };
    for id in ["automap", "automap_layout"] {
        assert_eq!(support::command(id), want, "{id}");
    }
    for id in ["gameplay.automap_size", "gameplay.automap_opacity", "gameplay.automap_fade", "gameplay.automap_center_when_cleared", "gameplay.automap_auto_open", "gameplay.automap_show_party", "gameplay.automap_show_names"] {
        assert_eq!(support::option(id), want, "{id}");
    }
}

/// Write HD map art and layout CASC paths to `UI_CASC_LIST=<file>`.
#[test]
#[ignore = "writes the installed CASC list to UI_CASC_LIST=<file>"]
fn casc_lists_the_installed_automap_assets() {
    let out = std::env::var_os("UI_CASC_LIST").expect("UI_CASC_LIST=<file>");
    let mut casc = d2r_assets::casc::CascSource::locate().expect("installed CASC storage");
    let mut names: Vec<String> = casc
        .list()
        .expect("CASC catalogue")
        .into_iter()
        .map(|e| e.path)
        .filter(|p| {
            let l = p.to_ascii_lowercase();
            l.contains("automap") || l.contains("minimap") || l.contains("maxi") || (l.contains("monastry") && !l.ends_with(".dt1"))
        })
        .collect();
    names.sort();
    names.dedup();
    eprintln!("casc_lists_the_installed_automap_assets: {} paths", names.len());
    std::fs::write(&out, names.join("\n")).expect("write the list");
    assert!(names.iter().any(|n| n.ends_with("automap/units.sprite")), "the installed units.sprite is listed");
    // The chain's text files beside the list (read from a local scratch folder only; game data, not committed).
    let dir = std::path::Path::new(&out).with_extension("files");
    std::fs::create_dir_all(&dir).expect("extract folder");
    for name in [
        "data/global/dataguide/files/automap.html",
        "data/global/dataguide/data/files/automap.js",
        "data/global/ui/layouts/automaphd.json",
        "data/global/ui/layouts/automap.json",
        "data/hd/env/preset/act1/monastry/facade1.json",
    ] {
        match casc.read_raw(name) {
            Ok(bytes) => std::fs::write(dir.join(name.replace('/', "_")), bytes).expect("write"),
            Err(e) => eprintln!("casc_lists_the_installed_automap_assets: {name}: {e}"),
        }
    }
}

/// Exercise the play window's GPU frame sequence (`on_device`, then `hud_pass` with the loading
/// movie) on one Dx12 device, then on a second instance's device as after `Gfx::with_world`, without the release
/// (the epoch alone) and with it (adopt_host's order): no validation error on either device, the pass remade on the
/// second device's epoch, the movie still playing.
///
/// Run the world GPU batch with `host-test` options `--env UI_GPU_DUMP=<dir>`,
/// `--env D2R_CLIENT_INTRO=1` and `--env D2R_CLIENT_LOADSCREEN=0`. The default `fit` row
/// otherwise shows the HD panel, so `hud_pass` stops the loop before it can create a pass.
#[test]
#[ignore = "needs Dx12, installed logoloop, UI_GPU_DUMP and D2R_CLIENT_LOADSCREEN=0"]
fn ui_gpu_dump_movie_device_move() {
    use d2r_ui::assets::GameReader;
    use d2r_ui::overlay::Overlay;
    std::env::var_os("UI_GPU_DUMP").expect("UI_GPU_DUMP=<dir> for the GPU batch");
    let settings: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    assert!(intro::loading_on(&settings), "the loading movie row needs world and D2R_CLIENT_INTRO=1");
    assert!(!intro::corner_on(&settings), "the corner logo replaces the loading movie");
    #[cfg(feature = "world")]
    assert!(!crate::loadscreen::on(&settings), "the HD panel replaces the loading movie. Run host-test with --env D2R_CLIENT_LOADSCREEN=0");
    let reader = GameReader::new().expect("installed game files (D2R_GAME_FILES)");
    let o = Overlay::new(Box::new(reader), Some(settings)).expect("overlay");
    let device = || {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("Dx12 adapter");
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("ui movie move"), ..Default::default() })).expect("Dx12 device")
    };
    let snapshot = crate::presentation::Snapshot::default();
    let (w, h) = (320u32, 180u32);
    let frames = |win: &mut Window, device: &wgpu::Device, queue: &wgpu::Queue, epoch: u64| -> Vec<String> {
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ui movie move"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut errors = Vec::new();
        for _ in 0..30 {
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            win.hud.on_device(epoch);
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("ui movie move") });
            super::hud_pass(win, &o, &snapshot, device, queue, &mut encoder, &view, wgpu::TextureFormat::Rgba8Unorm, [w, h], false);
            queue.submit([encoder.finish()]).expect("GPU test submission failed");
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            errors.extend(pollster::block_on(scope.pop()).into_iter().map(|e| e.to_string()));
            std::thread::sleep(std::time::Duration::from_millis(33));
        }
        errors
    };
    for release in [false, true] {
        let ((a, qa), (b, qb)) = (device(), device());
        let (ea, eb) = (hud::next_device_epoch(), hud::next_device_epoch());
        // The realm window's epoch: its renderer's, one per window device. The window drops its renderer before it
        // makes the next one (realm `stage_tick`: `drop(g)` before `Gfx::with_stage`), as here. wgpu's equality of
        // two instances' devices is logged: ui's shared texture cache (`TexCache::of_device`) finds its device by it.
        eprintln!("ui_gpu_dump_movie_device_move: devices of two instances compare equal: {}", a == b);
        let ra = d2r_ui::gpu::Renderer::new(&a, &qa, wgpu::TextureFormat::Rgba8Unorm).device_epoch();
        let rb = d2r_ui::gpu::Renderer::new(&b, &qb, wgpu::TextureFormat::Rgba8Unorm).device_epoch();
        assert!(ra != 0 && rb != 0 && ra != rb, "renderer epochs {ra} {rb}");
        let mut win = Window::default();
        let first = frames(&mut win, &a, &qa, ea);
        assert!(first.is_empty(), "first device: {first:?}");
        assert_eq!(win.loading.pass_epoch(), Some(ea));
        assert!(win.loading.active(), "the loading movie plays (installed logoloop)");
        if release {
            win.hud.release_device_pass();
            win.release_gpu();
            assert_eq!(win.loading.pass_epoch(), None);
        }
        let second = frames(&mut win, &b, &qb, eb);
        eprintln!("ui_gpu_dump_movie_device_move: release {release}: device A {ea} clean, device B {eb}: {} validation errors {second:?}, pass epoch {:?}, playing {}", second.len(), win.loading.pass_epoch(), win.loading.active());
        assert!(second.is_empty(), "second device: {second:?}");
        assert_eq!(win.loading.pass_epoch(), Some(eb), "the pass was made again on the second device");
        assert!(win.loading.active());
        drop(win);
        drop((qa, a));
    }
    eprintln!("ui_gpu_dump_movie_device_move: OK");
}

/// Exercise two Dx12 instances whose devices compare equal (device).
/// - ui: a renderer with each window device epoch, both alive, each draws the installed pet portraits (sheet
///   textures in the shared cache) twice without a validation error or a panic.
/// - automap: the Blood Moor map on device A, revealed by a walk through its first rooms, parked (`release_gpu`), device A
///   dropped, then updated on device B: the same rooms revealed, drawn on B without a validation error.
#[test]
#[ignore = "needs a Dx12 adapter and the installed game (GPU run)"]
fn ui_gpu_dump_device_keep() {
    let Some(dir) = std::env::var_os("UI_GPU_DUMP").map(std::path::PathBuf::from) else {
        eprintln!("ui_gpu_dump_device_keep: UI_GPU_DUMP not set, skipped");
        return;
    };
    use d2r_ui::assets::GameReader;
    use d2r_ui::overlay::Overlay;
    let _ = d2r_assets::gamefiles::init_from_env();
    let reader = GameReader::new().expect("installed game files (D2R_GAME_FILES)");
    let settings: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut o = Overlay::new(Box::new(reader), Some(settings)).expect("overlay");
    let device = || {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("Dx12 adapter");
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("ui device keep"), ..Default::default() })).expect("Dx12 device")
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let (w, h) = (1920u32, 1080u32);
    let back: Vec<u8> = std::iter::repeat_n([40u8, 40, 40, 255], (w * h) as usize).flatten().collect();
    let inked = |rgba: &[u8]| rgba.chunks(4).filter(|p| p[..3] != [40, 40, 40]).count();
    std::fs::create_dir_all(&dir).expect("dump dir");

    // ui: two epoch-keyed renderers alive at once on the devices of two instances.
    let ((a, qa), (b, qb)) = (device(), device());
    eprintln!("ui_gpu_dump_device_keep: devices of two instances compare equal: {}", a == b);
    let (ea, eb) = (hud::next_device_epoch(), hud::next_device_epoch());
    let mut ra = d2r_ui::gpu::Renderer::with_epoch(&a, &qa, format, ea);
    let mut rb = d2r_ui::gpu::Renderer::with_epoch(&b, &qb, format, eb);
    assert_eq!((ra.device_epoch(), rb.device_epoch()), (ea, eb));
    let types = pets::PetTypes::installed().expect("installed pettype.txt");
    let set = pets::portraits(types, &pets::ref_pets(1), 1, |_| None);
    let portraits = pets::Pets::default();
    let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
    for round in 0..2 {
        for (name, dev, q, r) in [("a", &a, &qa, &mut ra), ("b", &b, &qb, &mut rb)] {
            let out = o.custom(&input, w, h, |u| {
                let _ = portraits.draw(u, &set, 0);
            });
            let scope = dev.push_error_scope(wgpu::ErrorFilter::Validation);
            let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(dev, q, &back, w, h, |enc, view| r.encode(dev, q, enc, view, &out.list, o.glyphs(), w, h)).expect("composite");
            let errors: Vec<String> = pollster::block_on(scope.pop()).into_iter().map(|e| e.to_string()).collect();
            eprintln!("ui_gpu_dump_device_keep: renderer {name} (epoch {}) round {round}: {} pixels inked, validation errors {errors:?}", r.device_epoch(), inked(&rgba));
            assert!(errors.is_empty() && inked(&rgba) > 1000, "renderer {name} round {round}");
            if round == 1 {
                std::fs::write(dir.join(format!("ui_device_keep_ui_{name}_{w}x{h}.rgba")), &rgba).expect("write dump");
            }
        }
    }
    drop((ra, rb));
    drop((qa, a, qb, b));

    // automap: the reveal moves with the map from device A to device B.
    #[cfg(feature = "world")]
    {
        use d2r_map::generation::automap::{AutomapGrid, AutomapTables};
        use d2r_map::generation::seed_pairing::UserSeed;
        use d2r_map::generation::seed_world::{PlanOptions, SeedGenerator};
        let root = std::env::var("D2R_ROOT").map(std::path::PathBuf::from).expect("D2R_ROOT (generator data)");
        let mut src = d2r_map::generation::assembly::Roots::layout(&root).expect("generator roots");
        let mut read = |p: &str| d2r_assets::source::AssetSource::read(&mut src, p).map(|b| b.bytes().to_vec()).map_err(|e| e.to_string());
        let tables = AutomapTables::load(&mut read).expect("automap tables");
        let mut g = SeedGenerator::open(&root).expect("seed generator");
        // Blood Moor (level 2): the towns draw their pictures and reveal no rooms (first launch: 0 rooms on A).
        let sp = g.level_plan(UserSeed::CommandLine(3101), 0, 2, &PlanOptions::default()).expect("Blood Moor plan");
        let map = AutomapGrid::build(&tables, &sp.plan, &[], &mut read).expect("Blood Moor automap");
        let rooms = map.rooms.len();
        let walk: Vec<[f32; 3]> = map.rooms.iter().take(4).map(|r| [(r.rect[0] as f32 + r.rect[2] as f32 / 2.) * 10., 0., (r.rect[1] as f32 + r.rect[3] as f32 / 2.) * 10.]).collect();
        let last = *walk.last().expect("rooms");
        let ((dev_a, q_a), (dev_b, q_b)) = (device(), device());
        let mut am = automap::am::Automap::from_map(&dev_a, &q_a, format, map, &root.join(".local/extracted"), automap::am::Layout::Center).expect("Blood Moor overlay");
        for p in &walk {
            am.update(&dev_a, &q_a, *p);
        }
        let on_a = am.revealed_rooms();
        let rgba_a = am.composite_rgba(&dev_a, &q_a, &back, w, h).expect("composite on A");
        am.release_gpu();
        assert_eq!(am.revealed_rooms(), 0, "no GPU map while parked");
        drop((q_a, dev_a));
        let scope = dev_b.push_error_scope(wgpu::ErrorFilter::Validation);
        am.update(&dev_b, &q_b, last);
        let on_b = am.revealed_rooms();
        let rgba_b = am.composite_rgba(&dev_b, &q_b, &back, w, h).expect("composite on B");
        let errors: Vec<String> = pollster::block_on(scope.pop()).into_iter().map(|e| e.to_string()).collect();
        let differ = rgba_a.chunks(4).zip(rgba_b.chunks(4)).filter(|(x, y)| x != y).count();
        eprintln!("ui_gpu_dump_device_keep: automap Blood Moor: {rooms} rooms, walk {walk:?},, {on_a} revealed on A ({} px), {on_b} on B after the move ({} px, {differ} pixels differ), validation errors {errors:?}", inked(&rgba_a), inked(&rgba_b));
        std::fs::write(dir.join(format!("ui_device_keep_automap_a_{w}x{h}.rgba")), &rgba_a).expect("write dump");
        std::fs::write(dir.join(format!("ui_device_keep_automap_b_{w}x{h}.rgba")), &rgba_b).expect("write dump");
        assert!(on_a > 0 && on_b == on_a, "the reveal moved with the map ({on_a} -> {on_b})");
        assert!(errors.is_empty() && inked(&rgba_b) > 1000);
        assert!(differ * 1000 < (w * h) as usize, "the same picture on the new device ({differ} pixels differ)");
    }
    eprintln!("ui_gpu_dump_device_keep: OK");
}

/// The viewer's automap behaves as before the device-move hook. Only the client calls
/// `Automap::release_gpu`; no file of map-viewer does, so in the viewer `parked` stays `None`,
/// `moved` stays false, and `finish` takes its former arms (the park block runs only on a parked map, the moved
/// arm only after a release). Every changed viewer line is a marked clientui HOOK.
#[test]
fn viewer_automap_unchanged_without_the_device_release() {
    // The automap is the client's copy of the viewer's. With a d2r-es checkout next to this one, the viewer's own
    // sources are checked as well.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../d2r-es/crates/d2r-es-viewer/src");
    let mut callers = Vec::new();
    let mut stack = if dir.is_dir() { vec![dir.clone()] } else { Vec::new() };
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("viewer sources").flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") && p.file_name().is_some_and(|n| n != "automap.rs") {
                if std::fs::read_to_string(&p).is_ok_and(|s| s.contains("release_gpu") || s.contains("parked")) {
                    callers.push(p);
                }
            }
        }
    }
    assert!(callers.is_empty(), "the viewer never parks its automap: {callers:?}");
    let am = include_str!("automap_draw.rs");
    // The only writers of the two hook fields: the inits, the release and the takes in `finish`.
    assert_eq!(am.matches("parked: None,").count(), 2, "new and from_map");
    assert_eq!(am.matches("moved: false,").count(), 2, "new and from_map");
    assert_eq!(am.matches("self.parked = Some(").count(), 1, "only release_gpu parks");
    assert_eq!(am.matches("self.moved = true").count(), 1, "only release_gpu marks a moved build");
    assert!(am.contains("if let Some((map, reveal)) = self.parked.take() {"), "the park block runs only on a parked map");
    assert!(am.contains("Built::Ready(r) if moved => "), "the moved arm runs only after a release");
    let finish = am.find("fn finish(").expect("finish");
    let former = am[finish..].find("Built::Ready(r) => Ok(r),").expect("the former ready arm kept");
    assert!(am[finish..].find("Built::Ready(r) if moved").unwrap() < former, "the moved arm first, the former arm unchanged");
}


// A process-wide table read before the game files are open is not frozen empty (`once_ready`).
#[test]
fn once_ready_keeps_nothing_before_the_game_files_open() {
    let cell = std::sync::OnceLock::new();
    let mut builds = 0;
    assert_eq!(once_ready(&cell, None::<u8>, |r| { builds += 1; r }), None, "not ready: nothing kept");
    assert!(cell.get().is_none());
    assert_eq!(once_ready(&cell, Some(3u8), |r| { builds += 1; r }), Some(&3), "ready: read and kept");
    assert_eq!(once_ready(&cell, Some(9u8), |r| { builds += 1; r }), Some(&3), "kept: not read again");
    assert_eq!(once_ready(&cell, None::<u8>, |r| { builds += 1; r }), Some(&3));
    assert_eq!(builds, 1);
    for (file, src) in [("pets.rs", include_str!("pets.rs")), ("skill_use.rs", include_str!("skill_use.rs"))] {
        assert!(!src.contains(".get_or_init(|| {\n            let files = d2r_assets::gamefiles::active()?;")
            && !src.contains(".get_or_init(|| {\r\n            let files = d2r_assets::gamefiles::active()?;"), "{file}: no cache of an inactive read");
        assert!(src.contains("super::once_ready(&"), "{file}");
    }
}

/// Named to run first among the `ui::` tests (libtest runs them by name): the pet names drawn before any test
/// opened the game files, then again after (int: [None, "Spirit", "Vine", "Bear"] when the order was the other way).
#[test]
fn aa_pet_names_drawn_before_the_game_files_open_come_back_after() {
    let strings = std::collections::HashMap::new();
    if d2r_assets::gamefiles::active().is_none() {
        assert!(pets::PetTypes::installed().is_none(), "no game files yet");
        assert_eq!(pets::name_of(&strings, "UIFenirsui"), None, "no game files yet");
    } else {
        eprintln!("aa_pet_names: the game files were already open (another module's test ran first)");
    }
    d2r_assets::gamefiles::require();
    assert!(pets::PetTypes::installed().is_some(), "pettype.txt read once the game files are open");
    assert_eq!(pets::name_of(&strings, "UIFenirsui").as_deref(), Some("Dire Wolf"), "monsters.json read once the game files are open");
}

// Select Previous / Next Skill (`skill_cycle`).

#[test]
fn vram_value_and_skill_option_rows_are_listed_in_client() {
    use d2r_ui::assets::GameReader;
    use d2r_ui::options::{VramBar, SETTINGS};
    use d2r_ui::overlay::{Overlay, Screen};
    assert_eq!(support::option("video:vram"), support::option("vram"), "VRAM valueOf id matches support table");
    let reader = GameReader::new().expect("the installed game files");
    let settings: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut o = Overlay::new(Box::new(reader), Some(settings)).expect("overlay");
    menu::configure_realm(&mut o);
    o.options.show_panel(SETTINGS);
    o.open(Screen::Options);
    let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
    // Video tab (tab 1): VRAM Usage row carries vram_note instead of "no client reader"
    o.options.tab = 1;
    o.options.vram = Some(VramBar { used: 4 << 30, total: 16 << 30, budget: 15 << 30 });
    o.frame(&input, 1920, 1080);
    let vram_row = o.options.listed.iter().find(|(n, _)| n == "Row VRAMUsage").expect("Row VRAMUsage listed");
    assert!(
        vram_row.1.as_deref().is_some_and(|n| !n.contains("no client reader")),
        "Row VRAMUsage must not show 'no client reader': {vram_row:?}"
    );
    // Gameplay tab (tab 2): OP5 Quick Cast Skills & Display Active Skill Bindings are both listed
    o.options.tab = 2;
    o.frame(&input, 1920, 1080);
    let names: Vec<&str> = o.options.listed.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.contains(&"Row KeyboardQuickCastEnabled"), "Quick Cast missing: {names:?}");
    assert!(names.contains(&"Row DisplayActiveSkillBindings"), "Display Active Skill Bindings missing: {names:?}");
    assert!(names.contains(&"Row AutomapSize"), "AutomapSize missing: {names:?}");
    assert!(names.contains(&"Row AutomapFade"), "AutomapFade missing: {names:?}");
    assert!(names.contains(&"Row CenterWhenCleared"), "CenterWhenCleared missing: {names:?}");
}

#[test]
fn anisotropic_filtering_and_vfx_lighting_rows_match_installed_layout_and_client_support() {
    use d2r_ui::assets::{Assets, Files, GameReader};
    use d2r_ui::options::{store::video::ids, SETTINGS};
    use d2r_ui::overlay::{Overlay, Screen};

    assert_eq!(support::option(ids::TEXTURE_ANISOTROPY), Support::NextStart);
    assert_eq!(
        support::option(ids::VFX_LIGHTING_QUALITY),
        if cfg!(feature = "world") { Support::Applies } else { Support::NotYet("this build has no world host (feature world)") }
    );

    let doc = r#"{"format":"d2rvs-options","version":2,"options":{"video.texture_anisotropy":"4x","video.vfx_lighting_quality":"medium"}}"#;
    let s = store_with(doc);
    let exported = boot::exports_of(&s, |_| false);
    assert!(exported.contains(&("D2R_TEXTURE_ANISOTROPY", "2".to_string())), "{exported:?}");
    assert!(exported.contains(&("D2R_VFX_LIGHTING_QUALITY", "medium".to_string())), "{exported:?}");
    let kept = boot::exports_of(&s, |k| k == "D2R_TEXTURE_ANISOTROPY");
    assert!(kept.iter().all(|(k, _)| *k != "D2R_TEXTURE_ANISOTROPY"));

    let reader = GameReader::new().expect("the installed game files");
    let text = String::from_utf8_lossy(
        &reader.read("data/global/ui/layouts/videooptionspanelhd.json").expect("installed video layout"),
    )
    .to_string();
    let game = d2r_ui::jsonc::parse(&text).expect("installed video layout parses");
    let own = d2r_ui::jsonc::parse(LAYOUTS[1]).expect("own video layout parses");
    let norm_states = |v: &serde_json::Value| -> Vec<String> {
        v["fields"]["states"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().trim_start_matches('@').to_string())
            .collect()
    };

    for (widget, id) in [
        ("TextureAnisotropy", ids::TEXTURE_ANISOTROPY),
        ("VfxLightingQuality", ids::VFX_LIGHTING_QUALITY),
    ] {
        let g = d2r_ui::jsonc::find(&game, widget).expect("installed widget");
        let o = d2r_ui::jsonc::find(&own, widget).expect("own widget");
        assert_eq!(g["type"], "CarouselWidget");
        assert_eq!(o["type"], g["type"]);
        assert_eq!(o["fields"]["optionId"], id);
        assert_eq!(norm_states(o), norm_states(g), "{widget} states must match installed layout");
    }

    let assets = Assets::load(Box::new(reader)).expect("installed UI assets");
    let video = assets.layout(d2r_ui::options::VIDEO);
    let aniso_text = d2r_ui::jsonc::find(&video, "TextureAnisotropyText").expect("anisotropy label");
    assert_eq!(assets.text(aniso_text["fields"]["text"].as_str().unwrap()), "Anisotropic Filtering");
    let vfx_light_text = d2r_ui::jsonc::find(&video, "VfxLightingQualityText").expect("vfx lighting label");
    assert_eq!(assets.text(vfx_light_text["fields"]["text"].as_str().unwrap()), "VFX Lighting Quality");

    let mut overlay = Overlay::from_assets(assets, None).expect("overlay");
    menu::configure_realm(&mut overlay);
    overlay.options.show_panel(SETTINGS);
    overlay.open(Screen::Options);
    overlay.options.tab = 1;
    let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
    overlay.frame(&input, 1920, 1080);
    let aniso_row = overlay.options.listed.iter().find(|(n, _)| n == "Row TextureAnisotropy").expect("Row TextureAnisotropy listed");
    assert_eq!(aniso_row.1.as_deref(), Some("applies at the next start of the client"));
    let vfx_light_row = overlay.options.listed.iter().find(|(n, _)| n == "Row VfxLightingQuality").expect("Row VfxLightingQuality listed");
    if cfg!(feature = "world") {
        assert_eq!(vfx_light_row.1.as_deref(), None);
    } else {
        assert!(vfx_light_row.1.as_deref().is_some_and(|n| n.contains("no world host")));
    }
}

mod hud_stamina;
mod hud_ui;

#[cfg(feature = "world")]
mod ambient_pcm;
