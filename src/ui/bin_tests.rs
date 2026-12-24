//! crates/client-split: the source-rule tests of `ui::tests` that read bin files
//! (play.rs, realm_ui.rs, presentation/window*.rs), moved unchanged from src/ui/tests.rs.
//! They compile with the bin's tests at the same module path (main.rs `mod ui`), so the d2r_client_core
//! test target does not depend on, and rebuild after, every edit of those bin files.
use d2r_ui::bindings::Input;
use d2r_ui::options::store::{self, MemBackend, Store};
use d2r_ui::options::Support;

use super::*;

/// The loading movie, the automap and the recorder follow the window device as the HUD
/// pass does; every device hand-over releases them first (live run wp6: a pass of the previous wgpu instance named
/// '906 depth' and the terrain prepass, then a missing bind group layout at the Dark Wood reopen).
#[test]
fn device_window_objects_follow_the_window_device() {
    let mut w = Window::default();
    let (a, b) = (hud::next_device_epoch(), hud::next_device_epoch());
    w.on_device(a);
    assert_eq!(w.device, a);
    w.on_device(a);
    assert_eq!(w.device, a, "the same device keeps its objects");
    w.on_device(b);
    assert_eq!(w.device, b);
    w.release_gpu();
    assert_eq!(w.device, 0);
    let window = include_str!("../presentation/window.rs");
    let host = include_str!("../presentation/window/world_host.rs");
    let told = window.find("ui.ui.on_device(g.device_epoch)").expect("the window tells its device");
    let pass = window.find("crate::ui::hud_pass(").expect("the HUD pass (movie, automap)");
    let rec = window.find("ui.ui.rec.frame(").expect("the recorder");
    assert!(told < pass && told < rec, "the device first, then the passes");
    assert_eq!(host.matches("ui.ui.release_gpu();").count(), 2, "adopt_host and reopen_world");
    for f in ["fn adopt_host", "fn reopen_world"] {
        let at = host.find(f).expect(f);
        let rel = host[at..].find("ui.ui.release_gpu();").expect("release");
        let gone = host[at..].find("self.gfx = None;").or_else(|| host[at..].find("drop((renderer, surface, queue, device));")).expect("device goes");
        assert!(rel < gone, "{f}: released before the window's device goes");
    }
    // The shared UI texture caches (d2r_ui perfb) of a device the window gives up are retired before the
    // next device exists: before the world open thread starts, and in the reopen before the window's new device.
    let spawn = host.find("worker_stack::builder(\"world open\")").expect("open thread");
    let retire = "d2r_ui::gpu::retire_device(";
    assert!(host[..spawn].rfind(retire).is_some_and(|r| r > host.find("fn attach_world").unwrap()), "retired before the open thread");
    let reopen = host.find("fn reopen_world").unwrap();
    let r = host[reopen..].find(retire).expect("retired in the reopen");
    assert!(r < host[reopen..].find("Gfx::new(window)").unwrap() && r < host[reopen..].find("drop((renderer, surface, queue, device));").unwrap());
}

/// The movie pass belongs to the device epoch in which it was created. The window releases it with the HUD
/// pass whenever it releases a device. The play window gives the loading movie its `Gfx::device_epoch`
/// through the HUD state. The realm window supplies its renderer's epoch.
#[test]
fn movie_pass_follows_the_window_device() {
    use wgpu::TextureFormat::{Bgra8Unorm, Rgba8Unorm};
    assert!(!intro::pass_fits(None, Rgba8Unorm, 3), "no pass yet");
    assert!(intro::pass_fits(Some((Rgba8Unorm, 3)), Rgba8Unorm, 3), "same device and format: kept");
    assert!(!intro::pass_fits(Some((Rgba8Unorm, 3)), Rgba8Unorm, 4), "another window device: made again");
    assert!(!intro::pass_fits(Some((Rgba8Unorm, 3)), Bgra8Unorm, 3), "another format: made again");
    assert!(!intro::pass_fits(Some((Rgba8Unorm, 0)), Rgba8Unorm, 1), "a pass from before the first epoch");
    let mut w = Window::default();
    assert_eq!(w.hud.device(), 0);
    w.hud.on_device(7);
    assert_eq!(w.hud.device(), 7, "the loading movie reads the window's epoch from the HUD state");
    w.release_gpu();
    assert_eq!(w.loading.pass_epoch(), None);

    let window = include_str!("../presentation/window.rs");
    let host = include_str!("../presentation/window/world_host.rs");
    let realm = include_str!("../realm_ui.rs");
    let ui = include_str!("../ui.rs");
    let release = "ui.ui.release_gpu()";
    assert_eq!(host.matches(release).count(), 2, "adopt_host and reopen_world");
    assert_eq!(window.matches(release).count(), 1, "exiting");
    for src in [window, host] {
        for (at, _) in src.match_indices(release) {
            let hud = src[..at].rfind("ui.ui.hud.release_device_pass()").expect("beside the HUD release");
            let between = &src[hud..at];
            assert!(!between.contains("self.gfx = None") && !between.contains("drop((") && between.lines().count() <= 2, "right after the HUD's release: {between:?}");
        }
    }
    assert!(ui.contains("format, w.hud.device(), size, (world_drawn && !covered) || corner || panel);"), "the loading movie takes the window's epoch"); // Corner and the loading panel stop it
    assert!(realm.contains("g.config.format, g.renderer.device_epoch())"), "the realm movie takes its renderer's epoch");
}

/// Top-left summon portraits follow the classic `pets` rules. A synthetic table checks pettype row order,
/// class icons, counted summons without a bar, the newest pet's life, 100% before any 0x7F and name overrides.
/// Then check the installed pettype.txt, layout and strings against the reference set, plus the window and
/// play hooks.
#[test]
fn pet_portraits_follow_the_pettype_rows() {
    use d2_gs::hirelings::PetEntry;
    use pets::{PetPortrait, PetTypes};
    let header = "pet type\tgroup\tpool\tbasemax\twarp\trange\tpartysend\tunsummon\tautomap\tname\tdrawhp\ticontype\tbaseicon\tmclass1\tmicon1\toverridename1\tmclass2\tmicon2\toverridename2\tmclass3\tmicon3\toverridename3\tmclass4\tmicon4\toverridename4";
    let row = |kind: &str, name: &str, drawhp: &str, icontype: &str, base: &str, classes: &str| {
        format!("{kind}\t\t\t\t\t\t1\t\t\t{name}\t{drawhp}\t{icontype}\t{base}\t{classes}")
    };
    let text = [
        header.to_string(),
        row("none", "", "", "", "", ""),                                       // 0
        row("golem", "StrUI0", "1", "1", "earth", "290\tblood\t\t291\tiron\t"), // 1: one portrait, bar
        row("skeleton", "StrUI1", "1", "2", "skel", ""),                       // 2: counted, bar at 1
        row("raven", "strUI5", "", "2", "raven", ""),                          // 3: counted, never a bar
        row("hireable", "", "1", "", "rogue", ""),                             // 4: not a summon
        row("demon", "Demon", "1", "3", "bind", "743\t\tTainted\t744\tdef\tWarDefiler"), // 5: generic, names
    ]
    .join("\r\n");
    let types = PetTypes::parse(&text).expect("synthetic pettype");
    assert_eq!(types.rows.len(), 6);
    let pet = |pet: u32, owner: u32, pet_type: u8, class: u16| PetEntry { pet, owner, pet_type, monster_class: class, name: None };
    let me = 1;
    // Cast order demon, ravens, skeleton, golem; another player's golem; the hireling.
    let pets = [
        pet(50, me, 5, 743),
        pet(40, me, 3, 1),
        pet(41, me, 3, 1),
        pet(30, me, 2, 7),
        pet(20, 2, 1, 291),
        pet(10, me, 1, 290),
        pet(60, me, 4, 338),
    ];
    let life = |p: u32| match p {
        10 => Some(40),
        30 => Some(0),
        _ => None,
    };
    let got = pets::portraits(&types, &pets, me, life);
    let want = |t: u8, icon: &str, key: &str, count: Option<u32>, life: Option<u16>| PetPortrait { pet_type: t, icon: icon.into(), name_key: key.into(), count, life_percent: life, poisoned: false };
    assert_eq!(
        got,
        vec![
            want(1, "blood", "StrUI0", None, Some(40)),   // row order first; class 290 -> micon1; the 0x7F percentage
            want(2, "skel", "StrUI1", Some(1), None),     // one skeleton with drawhp, but at 0 %: no bar
            want(3, "raven", "strUI5", Some(2), None),    // counted, drawhp empty: no bar
            want(5, "bind", "Tainted", None, Some(100)),  // empty micon -> baseicon; overridename1; 100 % before 0x7F
        ]
    );
    // A single counted summon with drawhp at full life keeps its bar; the newest pet names the icon.
    let pets = [pet(30, me, 2, 7), pet(10, me, 1, 290), pet(11, me, 1, 291)];
    let got = pets::portraits(&types, &pets, me, |_| None);
    assert_eq!(got[0], want(1, "iron", "StrUI0", None, Some(100)), "the newest golem (class 291) gives the icon");
    assert_eq!(got[1], want(2, "skel", "StrUI1", Some(1), Some(100)));
    assert!(pets::portraits(&types, &pets, 99, |_| None).is_empty(), "only the local player's pets");
    assert!(PetTypes::parse("type\r\n").is_err());

    // Hooks: the window draws them beside the hireling frame into the pointer's UI rects; play publishes them in the
    // change key.
    let window = include_str!("../presentation/window.rs");
    assert!(window.contains("party_frame.into_iter().chain(pets.0.draw(u, &pets.1, summons_from))"));
    let play = include_str!("../play.rs");
    assert!(play.contains("crate::ui::pets::inputs(&world.pets, world.player_id)") && play.contains("(pets.clone(), allies.clone())),"));

    // The installed table, layout and strings against the refs.
    use d2r_ui::assets::{Files, GameReader};
    d2r_assets::gamefiles::require(); // the name tables read through the active game files
    let reader = GameReader::new().expect("the installed game files");
    let text = String::from_utf8_lossy(&reader.read(pets::PETTYPE_TXT).expect("installed pettype.txt")).to_string();
    let types = PetTypes::parse(&text).expect("installed pettype.txt parses");
    let kinds: Vec<&str> = types.rows.iter().map(|r| r.kind.as_str()).collect();
    assert_eq!(&kinds[12..16], ["fenris", "totem", "vine", "grizzly"]);
    let got = pets::portraits(&types, &pets::ref_pets(1), 1, |_| None);
    let shown: Vec<_> = got.iter().map(|p| (p.pet_type, p.icon.as_str(), p.name_key.as_str(), p.count, p.life_percent)).collect();
    println!("pet portraits: ref set {shown:?}");
    assert_eq!(
        shown,
        [
            (12, "wolf", "UIFenirsui", Some(3), None),
            (13, "heartofwolverine", "strUI14", None, Some(100)),
            (14, "vines", "strUI13", None, Some(100)),
            (15, "bear", "strUI7", None, Some(100)),
        ]
    );
    let settings: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let o = d2r_ui::overlay::Overlay::new(Box::new(reader), Some(settings)).expect("overlay");
    let names: Vec<_> = got.iter().map(|p| pets::name_of(&o.assets.strings, &p.name_key)).collect();
    assert_eq!(o.assets.strings.get("UIFenirsui"), None, "Dire Wolf is in monsters.json, which Assets does not read");
    assert_eq!(names, ["Dire Wolf", "Spirit", "Vine", "Bear"].map(|s| Some(s.to_string())));
    let l = pets::PetLayout::load(&o.assets).expect("installed layout");
    println!("pet portraits: origin {:?} step {:?} counter {:?}", l.origin, l.step, l.counter.as_ref().map(|c| (c.0, c.1.size, c.1.face)));
    assert_eq!((l.origin, l.step, l.entry(3)), ([46., 60.], [175., 0.], [571., 60.]));
    let (at, style) = l.counter.expect("Template/Counter");
    assert_eq!((at, style.size), ([12., 70.], 26.));
}

/// Both windows key the shared UI texture cache by device epoch. Releasing the automap
/// keeps the map and its revealed area by default.
#[test]
fn ui_caches_and_automap_follow_the_window_device() {
    let window = include_str!("../presentation/window.rs");
    let host = include_str!("../presentation/window/world_host.rs");
    let realm = include_str!("../realm_ui.rs");
    let with = "d2r_ui::gpu::Renderer::with_epoch(&device, &queue, config.format, ";
    assert_eq!(window.matches(&format!("{with}device_epoch)")).count(), 1, "Gfx::new");
    assert_eq!(host.matches(&format!("{with}device_epoch)")).count(), 1, "Gfx::with_world");
    assert_eq!(realm.matches(&format!("{with}crate::ui::hud::next_device_epoch())")).count(), 2, "realm Gfx::new and with_stage");
    for src in [window, host, realm] {
        assert!(!src.contains("d2r_ui::gpu::Renderer::new(&device, &queue, config.format)"), "no window renderer without its epoch");
    }
    let gpu = include_str!("../../../d2r-engine/crates/d2r-ui/src/gpu.rs");
    assert!(gpu.contains("c.device == *device && (epoch == 0 || c.epoch == epoch)"));
    let automap = include_str!("automap.rs");
    assert!(automap.contains("l.map.release_gpu();") && super::switch_on(automap::KEEP_ENV));
}

/// Use the opaque party bar colour over black unless the layout supplies a colour.
/// `D2R_CLIENT_BAR_MEASURED=0` restores the sprite bar. Only the local player’s pets
/// and hireling appear alongside other party members.
#[test]
fn party_frame_bar_is_measured_and_only_own_pets_are_drawn() {
    use d2r_ui::hireables_panel::{BarColors, HireablesLayout, MEASURED_BAR_RGBA};
    use d2_gs::hirelings::PetEntry;
    assert_eq!(MEASURED_BAR_RGBA.map(|c| (c * 255.).round() as u8), [19, 93, 5, 255]);
    let tree = |health: &str| {
        let text = format!(
            r#"{{"type":"HireablesPanel","name":"HireablesPanel","fields":{{"rect":{{"x":46,"y":266}},"nextIconOffset":{{"y":204}},"baseTransparency":0.65}},
               "children":[{{"type":"AbstractImageWidget","name":"Template","children":[{{"type":"HealthBarWidget","name":"Health","fields":{{{health}}}}}]}}]}}"#
        );
        d2r_ui::jsonc::parse(&text).expect("synthetic layout")
    };
    let profile = d2r_ui::jsonc::Profile::default();
    let installed = HireablesLayout::from_tree(&tree(r#""rect":{"y":-19,"width":120,"height":18},"transparency":0.95,"backgroundTransparency":0.95"#), &profile).expect("layout");
    assert_eq!(installed.bar_colors(), None, "the installed entry names no colour");
    assert_eq!(installed.bar_colors_measured(true), Some(BarColors { fill: MEASURED_BAR_RGBA, background: [0., 0., 0., 0.95] }));
    assert_eq!(installed.bar_colors_measured(false), None, "off: the healthbar sprite");
    let coloured = HireablesLayout::from_tree(
        &tree(r#""rect":{"y":-19,"width":120,"height":18},"normalColor":{"r":0.31,"g":0,"b":0},"transparency":0.75,"backgroundTransparency":0.75,"criticalHealthPercent":0,"warningHealthPercent":0"#),
        &profile,
    )
    .expect("layout");
    assert_eq!(coloured.bar_colors_measured(true), coloured.bar_colors(), "a layout colour wins");
    assert!(include_str!("pets.rs").contains(".bar_colors_for_life(Some(percent)) {"), "the summon bars draw the life colour");
    let panel = include_str!("../../../d2r-engine/crates/d2r-ui/src/hireables_panel.rs");
    assert!(panel.contains("self.draw_with(ui, layout, layout.bar_colors_for_life(self.life_percent))"), "the hireling bar draws the life colour");

    // Only the local player's pets: another owner's summons and hireling give no portrait.
    let header = "pet type	group	pool	basemax	warp	range	partysend	unsummon	automap	name	drawhp	icontype	baseicon";
    let text = [header, "none											0	", "single						1			StrUI0	1	1	golemicon", "counted						1			StrUI1	1	2	skeletonicon"].join("
");
    let types = pets::PetTypes::parse(&text).expect("synthetic pettype");
    let pet = |pet: u32, owner: u32, pet_type: u8, monster_class: u16| PetEntry { pet, owner, pet_type, monster_class, name: None };
    let others = [pet(1, 2, 1, 10), pet(2, 2, 2, 20), pet(3, 3, 2, 20)];
    assert!(pets::portraits(&types, &others, 1, |_| Some(50)).is_empty(), "other players' pets are not drawn");
    let mixed = [pet(1, 2, 2, 20), pet(4, 1, 2, 20), pet(5, 2, 2, 20)];
    let got = pets::portraits(&types, &mixed, 1, |_| None);
    assert_eq!(got.iter().map(|p| (p.pet_type, p.count)).collect::<Vec<_>>(), [(2, Some(1))], "the own summon counted alone");
    let play = include_str!("../play.rs");
    assert!(play.contains("crate::ui::pets::inputs(&world.pets, world.player_id)"), "the local player's id filters the pets");
}

/// Check roster order, class icons and 0x7F life for other members of the local party.
/// No bar appears before a percentage arrives. Check the 0xFFFF cap and hireling tooltip
/// text, key, timer and window integration.
#[test]
fn ally_entries_follow_the_roster_and_the_hireling_tip_its_timer() {
    use crate::ui::allies::{self, AllyEntry, AllyLife};
    use d2_gs::hirelings::PetPacket;
    use d2_gs::party_roster::{decode, Decoded, PartyRoster, RosterPacket, NO_PARTY, SRV_PARTY_ASSIGN, SRV_PLAYER_JOIN};
    let packet = |bytes: &[u8]| match decode(bytes) {
        Decoded::Frame(Some(p), n) if n == bytes.len() => p,
        other => panic!("{other:?}"),
    };
    let join = |player: u32, class: u8, name: &str, party: u16| -> RosterPacket {
        let mut p = vec![SRV_PLAYER_JOIN, 0, 0];
        p.extend_from_slice(&player.to_le_bytes());
        p.push(class);
        let mut n = [0u8; 16];
        n[..name.len()].copy_from_slice(name.as_bytes());
        p.extend_from_slice(&n);
        for v in [10u16, party, 0, 0, 0] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p.extend_from_slice(&[0, 0]);
        let len = p.len() as u16;
        p[1..3].copy_from_slice(&len.to_le_bytes());
        packet(&p)
    };
    let life = |is_player: u8, percent: u16, unit: u32| {
        let mut f = vec![0x7F, is_player];
        f.extend_from_slice(&percent.to_le_bytes());
        f.extend_from_slice(&unit.to_le_bytes());
        f.extend_from_slice(&2u16.to_le_bytes());
        PetPacket::parse(&f).expect("0x7F")
    };
    let mut r = PartyRoster::new();
    for p in [join(2, 3, "Paly", 4), join(3, 1, "Sorc", NO_PARTY), join(1, 6, "Me", 4), join(4, 5, "Dru", 4), join(5, 9, "Odd", 4)] {
        r.apply(&p);
    }
    assert!(allies::entries(&r, None, |_| None).is_empty(), "no local player");
    let mut l = AllyLife::default();
    for f in [life(1, 75, 2), life(0, 30, 4), life(1, 0xFFFF, 1), life(1, 0, 4)] {
        l.apply(&f);
    }
    assert_eq!((l.percent(2), l.percent(4), l.percent(1)), (Some(75), Some(0), Some(0xFFFF)), "players only; a pet's 0x7F is not a player's");
    let e = allies::entries(&r, Some(1), |p| l.percent(p));
    let icon = |s: &str| s.to_string();
    assert_eq!(
        e,
        vec![
            AllyEntry { player: 2, icon: icon("paladinicon"), name: "Paly".into(), life_percent: Some(75), poisoned: false },
            AllyEntry { player: 4, icon: icon("druidicon"), name: "Dru".into(), life_percent: None, poisoned: false },
        ],
        "same party, not the local player, roster order, 0 % draws no bar, class 9 has no icon"
    );
    // No party: nobody. Leaving the party (0x8D 0xFFFF for the local player) empties the list.
    let mut assign = vec![SRV_PARTY_ASSIGN];
    assign.extend_from_slice(&1u32.to_le_bytes());
    assign.extend_from_slice(&NO_PARTY.to_le_bytes());
    r.apply(&packet(&assign));
    assert!(allies::entries(&r, Some(1), |_| Some(100)).is_empty(), "the local player has no party");
    // The classic table: 0 Amazon .. 6 Assassin in the roster's class order; 7 the installed eighth icon (HYPOTHESIS).
    assert_eq!(
        (0..9).map(allies::class_icon).collect::<Vec<_>>(),
        [Some("amazonicon"), Some("sorceressicon"), Some("necromancericon"), Some("paladinicon"), Some("barbarianicon"), Some("druidicon"), Some("assassinicon"), Some("warlockicon"), None]
    );
    // Every class icon is installed (the same folder as the hireling icons).
    {
        d2r_assets::gamefiles::require();
        let reader = d2r_ui::assets::GameReader::new().expect("the installed game files");
        let assets = d2r_ui::assets::Assets::load(Box::new(reader)).expect("installed assets");
        for i in allies::CLASS_ICONS {
            let s = assets.sheet(&d2r_ui::hireables_panel::icon_sheet(i)).unwrap_or_else(|| panic!("{i} not installed"));
            assert_eq!([s.frame_w, s.h], [120, 120], "{i}");
        }
        let strings = |k: &str| crate::ui::pets::name_of(&assets.strings, k);
        let text = allies::tip_text(&strings, "O").expect("hireiconinfo1 / 2 installed");
        assert_eq!(text, "Right Click to Open Inventory (O)\nDrop Potion on Portrait to Heal");
        assert_eq!(allies::key_label([Some(d2r_ui::bindings::Input::Key(0x4F)), None], &strings), "O");
        let layout = allies::AllyLayout::load(&assets).expect("ally layout");
        assert_eq!(layout.tooltip_offset, [160., 115.]);
        assert_eq!(layout.frame.tooltip_delay_ms, Some(700.));
        assert!(layout.name_style.is_some_and(|s| s.color != layout.frame.name.as_ref().unwrap().style.color), "gold, not the hireling's light grey");
    }
    // The timer: none before 700 ms, shown from 700 ms, reset on leaving.
    let t0 = std::time::Instant::now();
    let ms = |m: u64| t0 + std::time::Duration::from_millis(m);
    let (since, show) = allies::hover_step(None, true, t0, 700.);
    assert_eq!((since, show), (Some(t0), false));
    assert_eq!(allies::hover_step(since, true, ms(699), 700.), (Some(t0), false));
    assert_eq!(allies::hover_step(since, true, ms(700), 700.), (Some(t0), true));
    assert_eq!(allies::hover_step(since, false, ms(900), 700.), (None, false), "leaving resets");
    assert_eq!(allies::hover_step(None, true, ms(950), 700.), (Some(ms(950)), false), "a new hover starts again");
    // Wiring: the world keeps the players' 0x7F, the play loop publishes, the window draws the hireling on the top
    // row, its summons after it and the players below, then the tooltip after the occlusion with the panels above.
    let world = include_str!("../world.rs");
    assert!(world.contains("self.ally_life.apply(packet);"));
    let play = include_str!("../play.rs");
    assert!(play.contains("crate::ui::allies::inputs(&world.party, world.player_id, &world.ally_life)"));
    let window = include_str!("../presentation/window.rs");
    let h = window.find("hireling.draw_party(u, hireling_view.as_deref())").expect("hireling drawn");
    let p = window.find("pets.0.draw(u, &pets.1, summons_from)").expect("summons after it");
    let a = window.find("allies.0.draw(u, &allies.1).0").expect("players drawn");
    let o = window.find("let occlusion = occlusion::Occlusion {").expect("occlusion");
    let t = window.find("allies.0.hireling_tip(u, hireling_portrait, allies.2, &covered,").expect("tooltip");
    assert!(h < p && p < a && a < o && o < t);
}

/// A portrait click offers the held item. A right press after 700 ms opens the hireling panel.
#[test]
fn hireling_portrait_presses_give_the_hand_item_and_open_the_panel() {
    use crate::ui::allies::{press_frame, press_rule, PortraitPress::*};
    let t0 = std::time::Instant::now();
    let ms = |m: u64| t0 + std::time::Duration::from_millis(m);
    // press_rule(since, now, left, right, hand, expansion, panel_open)
    assert_eq!(press_rule(t0, ms(0), true, false, true, true, false), Some(Give), "a left press with the hand's item, at once");
    assert_eq!(press_rule(t0, ms(0), true, false, true, true, true), Some(Give), "also with the panel open");
    assert_eq!(press_rule(t0, ms(0), true, false, false, true, false), None, "an empty hand gives nothing");
    assert_eq!(press_rule(t0, ms(5000), true, true, true, false, false), None, "a Classic game: nothing (the server drops a 0x61 sender)");
    assert_eq!(press_rule(t0, ms(699), false, true, false, true, false), None, "a right press before 700 ms");
    assert_eq!(press_rule(t0, ms(700), false, true, false, true, false), Some(OpenInventory));
    assert_eq!(press_rule(t0, ms(700), false, true, true, true, false), Some(OpenInventory), "with an item in the hand as well");
    assert_eq!(press_rule(t0, ms(900), false, true, false, true, true), None, "the panel is open already");
    assert_eq!(press_rule(t0, ms(900), false, false, false, true, false), None, "no press");
    // The timer: it starts on entering, keeps while over, resets on leaving; a right press restarts it.
    assert_eq!(press_frame(None, true, t0, false, false, false, true, false), (Some(t0), None));
    assert_eq!(press_frame(Some(t0), true, ms(300), false, true, false, true, false), (Some(ms(300)), None), "too early: restarted");
    assert_eq!(press_frame(Some(ms(300)), true, ms(900), false, true, false, true, false), (Some(ms(900)), None), "600 ms since the restart");
    assert_eq!(press_frame(Some(ms(900)), true, ms(1600), false, true, false, true, false), (Some(ms(1600)), Some(OpenInventory)));
    assert_eq!(press_frame(Some(t0), false, ms(2000), true, true, true, true, false), (None, None), "off the icon: nothing, the timer resets");
    assert_eq!(press_frame(None, true, ms(2100), true, false, true, true, false), (Some(ms(2100)), Some(Give)), "a left press on entering");
    // Wiring: beside the tooltip with the same panels above, the modal, the right press, the server's cursor item, the
    // confirmed Expansion flag and the panel; then the slot click's guarded 0x61 0 and the Mercenary Screen toggle.
    let window = include_str!("../presentation/window.rs");
    assert!(window.contains("ui.keys.by_id(crate::ui::allies::HIRELING_COMMAND), ui.snapshot.expansion == Some(true));"));
    let tip = window.find("allies.0.hireling_tip(u, hireling_portrait,").expect("tooltip");
    let press = window.find("portrait_press = allies.0.portrait_press(u, hireling_portrait, &covered, belt_in.blocked, belt_in.secondary_pressed, belt_in.cursor_item.is_some(), allies.3, hireling.is_open(), std::time::Instant::now());").expect("presses");
    assert!(tip < press);
    let act = window.find("match portrait_press {").expect("acted on");
    assert!(press < act);
    assert!(window[act..].starts_with("match portrait_press {\n            Some(crate::ui::allies::PortraitPress::Give) => sent.push(Action::Wire(crate::wire::commands::WireCommand::MercSlot { body_loc: 0, item_id: None })),\n            Some(crate::ui::allies::PortraitPress::OpenInventory) => ui.toggle_hireling(),")
        || window[act..].starts_with("match portrait_press {\r\n            Some(crate::ui::allies::PortraitPress::Give) => sent.push(Action::Wire(crate::wire::commands::WireCommand::MercSlot { body_loc: 0, item_id: None })),\r\n            Some(crate::ui::allies::PortraitPress::OpenInventory) => ui.toggle_hireling(),"));
    // The slot click's rule gives 0x61 0 for the server's cursor item and refuses while trading.
    use crate::wire::commands::{merc_slot, Refusal};
    assert_eq!(merc_slot(true, false, 0, None), Ok(0));
    assert_eq!(merc_slot(true, true, 0, None), Err(Refusal::Trading));
    assert_eq!(merc_slot(false, false, 0, None), Err(Refusal::Local), "the hand emptied before the send: nothing");
    // The party frame keeps the press from the world (no drop of a refused item, no cast).
    assert!(window.contains("let covered_belt: Vec<_> = covered.iter().copied().chain(party_frame).collect();"));
    assert!(window.contains("covered: covered_belt,"));
}

#[test]
fn skill_cycle_steps_through_the_right_hand_slots() {
    use super::skill_cycle::{key_steps, pick, wheel_steps, Cycle};
    use crate::presentation::{Action, SelectableSkill, SkillHotkey, SkillSide, SkillsView, Snapshot, WeaponSet};
    use d2r_ui::bindings::game_keys::{GameCommand, GameKeys};
    use d2r_ui::bindings::Input;
    let r = |skill| Some(SkillHotkey { skill, side: SkillSide::Right, source: None });
    let l = |skill| Some(SkillHotkey { skill, side: SkillSide::Left, source: None });
    let mut h = [None; 16];
    (h[1], h[3], h[5], h[9], h[14]) = (r(36), l(37), r(38), r(39), r(40));
    let all = |_: &SkillHotkey| true;
    assert_eq!(pick(&h, all, Some(1), 1), Some(5), "the left-hand slot 3 is skipped");
    assert_eq!(pick(&h, all, Some(14), 1), Some(1), "wraps past slot 15");
    assert_eq!(pick(&h, all, Some(1), -1), Some(14), "wraps below slot 0");
    assert_eq!(pick(&h, all, Some(3), 1), Some(5), "from a left-hand activation");
    assert_eq!((pick(&h, all, None, 1), pick(&h, all, None, -1)), (Some(1), Some(14)), "before slot 0");
    assert_eq!(pick(&h, all, Some(1), 2), Some(9), "two notches");
    assert_eq!(pick(&h, all, Some(1), 9), Some(1), "more steps than slots: the last found");
    assert_eq!(pick(&h, |x| x.skill != 38, Some(1), 1), Some(9), "an unusable skill is skipped");
    assert_eq!(pick(&h, all, Some(1), 0), None);
    let mut one = [None; 16];
    one[4] = r(36);
    assert_eq!(pick(&one, all, Some(4), 1), Some(4), "the only slot again after a full turn");
    assert_eq!(pick(&[None; 16], all, Some(4), 1), None);

    let mut keys = GameKeys::defaults();
    assert_eq!((wheel_steps(&keys, 1), wheel_steps(&keys, -2)), (-1, 2), "installed defaults: up = Previous, down = Next");
    assert_eq!(key_steps(&keys, Input::Key(0x4B)), 0);
    keys.set_inputs(GameCommand::SkillNext, [Some(Input::Key(0x4B)), None]);
    assert_eq!((key_steps(&keys, Input::Key(0x4B)), wheel_steps(&keys, -1)), (1, 0), "rebound to a key: the wheel down is free");

    let view = SkillsView {
        hotkeys: h,
        selectable: [36, 38, 39, 40].map(|id| SelectableSkill { id, quantity: None, source: None, charge_rank: None }).to_vec(),
        ..Default::default()
    };
    let mut snap = Snapshot { weapon_set: Some(WeaponSet::One), skills: Some(std::sync::Arc::new(view)), ..Default::default() };
    snap.hud.right_skill = Some(39);
    let skill_of = |a: Option<Action>| match a {
        Some(Action::SelectSkill { side: SkillSide::Right, skill, source: None, weapon_set: WeaponSet::One, .. }) => Some(skill),
        other => panic!("{other:?}"),
    };
    let mut c = Cycle::default();
    assert_eq!(skill_of(c.select(&snap, false, 1)), Some(40), "first use: after the slot of the current right skill (9)");
    assert_eq!(skill_of(c.select(&snap, false, 1)), Some(36), "then from its own last slot");
    c.activated(Some(3));
    assert_eq!(skill_of(c.select(&snap, false, -1)), Some(36), "a Skill n key's slot (3, left hand) is the start");
    assert!(c.select(&snap, true, 1).is_none(), "an open hand picker");
    snap.hud.life = Some(0);
    assert!(c.select(&snap, false, 1).is_none(), "dead");

    let window = include_str!("../presentation/window.rs");
    assert!(window.contains("let steps = crate::ui::skill_cycle::wheel_steps(&ui.keys, notches);"), "the wheel");
    assert!(window.contains("notches != 0 && ui.overlay.screen == Screen::Closed && !ui.chat_box.is_open()"), "only while the menu and chat are closed");
    assert!(window.contains("let steps = crate::ui::skill_cycle::key_steps(&ui.keys, KeyInput::Key(vk));"), "a bound key");
    assert!(window.contains("if matches!(sel, Some(Action::SelectSkill { .. })) { ui.ui.cycle.activated(command.hotkey_slot()) }"), "Skill n keys set the start");
    assert_eq!(support::command("skill_prev"), Support::Applies);
}

#[test]
fn bestiary_search_and_realm_options_key_routing() {
    let window = include_str!("../presentation/window.rs");
    assert!(
        window.contains("ui.overlay.screen == Screen::Bestiary")
            && window.contains("ui.overlay.bestiary.search_owns_keys()")
            && window.contains("ui.chat_box.is_open() || ui.overlay.options.capturing() || bestiary_search"),
        "Bestiary search must suppress the record key K and accept key repeats"
    );
    let realm = include_str!("../realm_ui.rs");
    assert!(
        realm.contains("crate::ui::menu::key(&mut self.overlay, &event)"),
        "realm_ui must forward keys to open Options/Controls overlay"
    );
    // Also verify Overlay::key forwards VK_K into Bestiary search instead of dropping it
    use d2r_ui::assets::GameReader;
    use d2r_ui::overlay::{Overlay, Screen};
    let reader = GameReader::new().expect("the installed game files");
    let settings: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut o = Overlay::new(Box::new(reader), Some(settings)).expect("overlay");
    menu::configure_realm(&mut o);
    menu::open_options(&mut o);
    o.options.start_capture(0, 1);
    assert!(menu::key_vk(&mut o, b'K' as usize));
    assert!(!o.options.capturing(), "Controls capture in realm Options receives key via menu::key_vk");
    assert_eq!(o.options.edit.get(0, 1), Some(Input::Key(b'K' as u16)));
    // Bestiary open/close round-trip returns to Pause -> Closed cleanly
    o.open(Screen::Bestiary);
    assert_eq!(o.screen, Screen::Bestiary);
    let input = d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() };
    let menu = o.frame(&input, 1920, 1080);
    let orig_quads = o.bestiary.cinematic_viewport().map(|v| v.quads_from).expect("Bestiary cinematic viewport");
    assert!(orig_quads > 0 && orig_quads <= menu.list.quads.len(), "quads_from starts after canvas fill: {orig_quads}");
    o.bestiary.offset_quads_from(500);
    assert_eq!(
        o.bestiary.cinematic_viewport().map(|v| v.quads_from),
        Some(orig_quads + 500),
        "offset_quads_from must shift quads_from past prepended HUD quads"
    );
    assert!(
        window.contains("ui.overlay.bestiary.offset_quads_from(menu_quad_base)"),
        "window.rs must shift Bestiary quads_from before extending out.list.quads"
    );
    assert!(
        realm.contains("prepare_classic_itemstatcost()"),
        "realm_ui::run must prepare classic 1.14d itemstatcost columns"
    );
    assert!(menu::key_vk(&mut o, d2r_ui::overlay::VK_ESCAPE));
    assert_eq!(o.screen, Screen::Pause);
    assert!(menu::key_vk(&mut o, d2r_ui::overlay::VK_ESCAPE));
    assert_eq!(o.screen, Screen::Closed);
}

#[test]
fn gamble_refresh_and_identify_cursor_ux_wiring() {
    let play = include_str!("../play.rs");
    assert!(
        play.contains("fn request_gamble_refresh")
            && play.contains("fn complete_gamble_refresh")
            && play.contains("D2R_GAMBLE_REFRESH"),
        "play.rs must wire 1.14d Gamble Refresh (0x30 -> 0x13 -> 0x27 -> 0x2F + 0x38 Gamble)"
    );
    let window = include_str!("../presentation/window.rs");
    assert!(
        window.contains("fn draw_special_cursor")
            && window.contains("D2R_IDENTIFY_UX")
            && window.contains("Action::CancelItemTargeting")
            && window.contains("ui.stash.hovered_item()")
            && window.contains("ui.cube.hovered_item()"),
        "window.rs must render Repair/Identify HD cursor, target Stash/Cube items, and cancel on Right-Click"
    );
}

/// The portrait row has only an HD layout: the Legacy view draws it at the same place and size.
#[test]
fn legacy_portraits_take_the_hd_places() {
    use d2r_ui::{assets::UiMode, draw::Rect, overlay::Overlay, ui::Input};
    let reader = d2r_ui::assets::GameReader::new().expect("installed game files (D2R_GAME_FILES)");
    let settings: store::Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut overlay = Overlay::new(Box::new(reader), Some(settings)).expect("overlay");
    let icon = allies::ref_allies()[0].icon.clone();
    let pet = pets::PetPortrait { pet_type: 1, icon, name_key: "strUI14".into(), life_percent: Some(100), poisoned: false, count: Some(3) };
    let mut rows = |mode: UiMode| {
        let mut out = (Vec::new(), Vec::new());
        overlay.custom(&Input::default(), 1920, 1080, |u| {
            u.set_mode(mode);
            out = (pets::Pets::default().draw(u, std::slice::from_ref(&pet), 1), allies::Allies::default().draw(u, &allies::ref_allies()).0);
            assert_eq!(u.mode, mode, "the view's own mode is back");
        });
        out
    };
    let hd = rows(UiMode::Hd);
    assert!(hd.0.len() >= 3 && !hd.1.is_empty(), "portrait, bar and texts: {hd:?}");
    assert_eq!(rows(UiMode::classic(Rect::new(0., 0., 1920., 1080.), [1066., 600.])), hd);
}
