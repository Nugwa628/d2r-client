//! The headless live check of the menu (`D2R_CLIENT_UI_SCRIPT=menu`, `attach` mode). It joins the game,
//! waits for the world, then drives the window's real overlay (installed files, the client host profile, the module
//! root) with the window's key routing ([`super::menu`]) while it keeps reading the server:
//!
//! 1. HUD key twice (hidden, shown), 2. Esc opens the menu, Esc closes it, 3. Esc opens it again, the Options row
//!    opens the options window, every page is drawn, Esc returns to the menu, 4. the Bestiary row opens the page and
//!    waits for the module's catalogue, Esc returns, 5. round 3: the client's skill keys over the installed key
//!    file (letters, the belt keeps 1-4) and the belt tooltips of the confirmed belt, 6. the Save and Exit row: the overlay asks to quit, the session
//!    sends the game exit (`Command::Leave`, as the window close does) and waits for the server to close.
//!
//! Output lines start with `UI`; the last one is `UI CLOSED ...`. The options store is in memory only: the
//! user's options file is not written.
use std::io;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use d2r_ui::assets::GameReader;
use d2r_ui::bindings::Input as Bind;
use d2r_ui::options::store::{MemBackend, Store};
use d2r_ui::overlay::{Overlay, Screen, VK_ESCAPE};
use d2r_ui::ui::Input;
use d2_gs::d2gs::{Command, Session, WorldEvent};

use super::{menu, Window};
use crate::world::ClientWorld;

const W: u32 = 1920;
const H: u32 = 1080;

struct Run {
    session: Session,
    world: ClientWorld,
    frame: Vec<u8>,
    closed: Option<String>,
    t0: Instant,
}

impl Run {
    /// Reads the server for `d` (the session stays alive while the menu is driven).
    fn pump(&mut self, d: Duration) -> Result<(), Box<dyn std::error::Error>> {
        let until = Instant::now() + d;
        while Instant::now() < until && self.closed.is_none() {
            match self.session.next_world_frame(&mut self.frame) {
                Ok(Some(event)) => self.world.apply(&event),
                Ok(None) => self.closed = Some("by the server".into()),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(e) => self.closed = Some(format!("read error {e}")),
            }
        }
        Ok(())
    }
    fn ms(&self) -> u128 {
        self.t0.elapsed().as_millis()
    }
}

fn frame(o: &mut Overlay, run: &mut Run, label: &str) -> Result<usize, Box<dyn std::error::Error>> {
    let out = o.frame(&Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() }, W, H);
    menu::after_frame(o);
    println!("UI {} {label} screen={:?} quads={}", run.ms(), o.screen, out.list.quads.len());
    run.pump(Duration::from_millis(40))?;
    Ok(out.list.quads.len())
}

pub fn run(session: Session, world: ClientWorld, plan: &str) -> Result<(), Box<dyn std::error::Error>> {
    session.set_read_timeout(Duration::from_millis(30))?;
    let mut run = Run { session, world, frame: Vec::new(), closed: None, t0: Instant::now() };
    println!("UI plan {plan}");
    // 1. the world
    let entry = Instant::now();
    loop {
        match run.session.next_world_frame(&mut run.frame) {
            Ok(Some(event)) => {
                run.world.apply(&event);
                if matches!(event, WorldEvent::LoadComplete) {
                    println!("UI {} LOADED", run.ms());
                    break;
                }
            }
            Ok(None) => return Err("D2GS closed before world entry".into()),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
        if entry.elapsed() > Duration::from_secs(30) {
            return Err("no world entry in 30 s".into());
        }
    }
    run.pump(Duration::from_millis(500))?;
    // 2. the window's overlay
    let reader = GameReader::new().map_err(|e| format!("installed game files: {e}"))?;
    let settings = Arc::new(RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut o = Overlay::new(Box::new(reader), Some(settings)).map_err(|e| format!("overlay: {e}"))?;
    menu::configure(&mut o);
    let mut w = Window::default();
    let mut verdicts: Vec<(String, bool)> = Vec::new();
    let mut check = |name: &str, ok: bool| {
        println!("UI CHECK {name} {}", if ok { "ok" } else { "FAILED" });
        verdicts.push((name.into(), ok));
    };
    // HUD key twice
    let was = w.hud.visible;
    let toggled = menu::viewer_key(&mut w, &o, 0x48, false, [None, None]);
    let hidden = w.hud.visible != was;
    menu::viewer_key(&mut w, &o, 0x48, false, [None, None]);
    check("hud_key", toggled && hidden && w.hud.visible == was);
    let shift_h = menu::viewer_key(&mut w, &o, 0x48, true, [None, None]);
    check("shift_h_is_not_hud", !shift_h && o.options.bindings().get(super::hud::hud_command(), 0) == Some(Bind::Key(0x48)));
    // Esc opens, Esc closes
    menu::open_from_hud(&mut o);
    let q = frame(&mut o, &mut run, "esc")?;
    check("esc_opens_menu", o.screen == Screen::Pause && q > 0);
    menu::key_vk(&mut o, VK_ESCAPE);
    frame(&mut o, &mut run, "esc again")?;
    check("esc_closes_menu", o.screen == Screen::Closed);
    // Options, every page
    menu::open_from_hud(&mut o);
    frame(&mut o, &mut run, "menu")?;
    menu::choose(&mut o, "PanelManager:OpenPanel:SettingsPanel")?;
    frame(&mut o, &mut run, "options row")?;
    let opened = o.screen == Screen::Options;
    let tabs = d2r_ui::options::tab_count(&o.assets);
    let mut drawn = 0;
    for t in 0..tabs {
        o.options.tab = t;
        if frame(&mut o, &mut run, &format!("options tab {t}"))? > 0 {
            drawn += 1;
        }
    }
    check("options_pages", opened && tabs > 0 && drawn == tabs);
    menu::key_vk(&mut o, VK_ESCAPE);
    frame(&mut o, &mut run, "options esc")?;
    check("options_esc_returns_to_menu", o.screen == Screen::Pause);
    // Bestiary
    let row = menu::presses_to(&mut o, d2r_ui::bestiary::OPEN_MESSAGE).is_some();
    if row {
        menu::choose(&mut o, d2r_ui::bestiary::OPEN_MESSAGE)?;
        frame(&mut o, &mut run, "bestiary row")?;
        let opened = o.screen == Screen::Bestiary;
        // AUTHORED wait: the catalogue took 13.9 s on an idle host and over 30 s while the host ran many builds
        // , so the check waits up to 90 s and prints the time.
        let waited = Instant::now();
        let until = waited + Duration::from_secs(90);
        while !o.bestiary.loaded() && Instant::now() < until {
            frame(&mut o, &mut run, "bestiary loading")?;
            run.pump(Duration::from_millis(200))?;
        }
        println!("UI bestiary catalogue after {} ms on the page", waited.elapsed().as_millis());
        check("bestiary_opens_with_module_catalogue", opened && o.bestiary.loaded());
        menu::key_vk(&mut o, VK_ESCAPE);
        frame(&mut o, &mut run, "bestiary esc")?;
        check("bestiary_esc_returns_to_menu", o.screen == Screen::Pause);
    } else {
        check("bestiary_row_listed", false);
    }
    for line in menu::module_report() {
        println!("UI {line}");
    }
    // the client's skill keys over the installed key file (letters, the belt keeps 1-4), and the belt
    // tooltips built from the same confirmed belt as the belt items.
    {
        use d2r_ui::bindings::game_keys::{self as gk, GameCommand as G, GameKeys};
        let file = gk::default_saved_games_dir().map(|d| GameKeys::load(&d, None)).unwrap_or_default();
        let keys = super::skill_keys::client_keys(file, o.options.bindings());
        let letters = (1..=8u8).all(|n| keys.inputs(G::Skill(n))[0] == Some(Bind::Key(super::skill_keys::SKILL_KEYS[usize::from(n - 1)])));
        let belt = (1..=4u8).all(|c| keys.inputs(G::Belt(c))[0] == Some(Bind::Key(0x30 + u16::from(c))));
        println!("UI keys skill1 {:?} belt1 {:?}", keys.inputs(G::Skill(1)), keys.inputs(G::Belt(1)));
        check("skill_keys_letters_belt_digits", letters && belt);
        let view = run.world.items.belt_view();
        println!("UI belt items {} tips {}", view.items.len(), view.tips.len());
        check(
            "belt_tips_follow_the_confirmed_belt",
            view.items.len() == view.tips.len() && view.items.iter().all(|i| view.tips.iter().any(|t| t.id == i.id)),
        );
    }
    // Save and Exit
    menu::choose(&mut o, "PausePanelMessage:ExitGame")?;
    frame(&mut o, &mut run, "save and exit row")?;
    let quit = menu::exit_requested(&o);
    check("save_and_exit_requests_quit", quit);
    check("session_alive_until_exit", run.closed.is_none());
    if quit {
        run.session.send(Command::Leave)?;
        println!("UI {} sent the game exit", run.ms());
        let pumped = run.pump(Duration::from_secs(5));
        crate::realm_proof::finish_quic_leave(&mut run.session);
        pumped?;
    }
    let failed = verdicts.iter().filter(|v| !v.1).count();
    println!("UI CLOSED {} checks {} failed {failed} ({})", run.ms(), verdicts.len(), run.closed.as_deref().unwrap_or("left, no server close within 5 s"));
    if failed > 0 {
        return Err(format!("{failed} UI checks failed").into());
    }
    Ok(())
}
