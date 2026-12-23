//! Connected text HUD, hotkey, Esc menu, Bestiary and options window.
//!
//! - **Shared code.** The text HUD is the viewer's (`d2r_ui::text_hud`, moved there from the viewer unchanged); the
//!   menu, the options window, its JSON store (`~/.d2r-client/options.json`, versioned, the Reload button) and the
//!   Bestiary page are the viewer's `d2r_ui::overlay` screens. The client gives the options window a host profile
//!   ([`support::CLIENT`]): every row the viewer lists stays listed, a row the client cannot apply yet says so.
//! - **Connected play is not frozen.** The menu draws over the live game; the server keeps running the world.
//! - **Esc.** The open panels close first (the window's existing order), then Esc opens the menu ([`menu`]).
//! - **Save and Exit** closes the window; the session then sends the game exit (`Command::Leave`) as on a window
//!   close (`play::on_action`, `Action::Closed`).
//! - **Bestiary.** The page is drawn by `d2r_ui::bestiary`; its catalogue is prepared by the client's
//!   `bestiary` module through the d2r-modules init graph ([`boot`]). The page's 3D render view is not drawn yet.
//! - **Off switches** (all on by default): [`HUD_ENV`], [`PAUSE_ENV`], [`OPTIONS_ENV`], [`BESTIARY_ENV`],
//!   [`EXPORTS_ENV`], [`SOUND_ENV`], [`live::LIVE_ENV`]; `0`, `off`, `false` or `no` turns one off.
//! - **Live options** ([`live`], [`audio`]): the Video rows the world host reads every frame, VSync, Display Mode, the
//!   Framerate Cap, the VRAM bar, Camera Shake, Show Clock, the Zoom command, every sound row the client mixer has.
pub mod audio;
pub mod automap;
pub mod automap_labels; // NPC names and stash label over the automap
#[cfg(feature = "world")]
pub mod automap_overlay_draw;
#[cfg(feature = "world")]
pub mod automap_wasm_bridge;
pub mod belt_tip;
pub mod boot;
pub mod char_bindings; // OP5.character-bindings persisted hotkeys & hands
pub mod corner_logo; // the Loading Screen row's corner
pub mod cursor; // the HD hand cursor
pub mod gamepad;
pub mod hud;
pub mod intro;
pub mod live;
pub mod menu;
pub mod mod_hud_bridge;
pub mod mod_keys;
pub mod mod_panel_bridge;
pub mod pets;
pub mod allies; // the party's other players and the hireling tooltip
pub mod quick_cast;
pub mod recorder;
pub mod bounded_loader;
pub mod ref_panel_host;
pub mod script;
pub mod skill_cycle;
pub mod skill_keys;
pub mod skill_use;
pub mod support;
#[cfg(all(test, windows))]
#[cfg(test)]
mod tests;

/// The text HUD and its key (`viewer.hud`, H).
pub const HUD_ENV: &str = "D2R_CLIENT_HUD";
/// The Esc pause menu (off: Esc opens the options window as before).
pub const PAUSE_ENV: &str = "D2R_CLIENT_PAUSE";
/// Every options page (off: the NPC Speech row only, as before).
pub const OPTIONS_ENV: &str = "D2R_CLIENT_OPTIONS";
/// The Bestiary row and its catalogue module (also `D2R_MODULE_BESTIARY=0`).
pub const BESTIARY_ENV: &str = "D2R_CLIENT_BESTIARY";
/// The stored Video values exported for the world host at the client start.
pub const EXPORTS_ENV: &str = "D2R_CLIENT_OPTION_EXPORTS";
/// The Sound and Music sliders on the client mixer.
pub const SOUND_ENV: &str = "D2R_CLIENT_SOUND";

/// Whether the switch `var` is on (unset = on).
/// A process-wide value read from the game files, kept only once `ready` is there (the active game files): a caller
/// before `gamefiles::init` gets None and the next one reads again, instead of a value frozen empty for the rest of the
/// process (int: a ui test drawing the pets before any test opened the game files lost `UIFenirsui` "Dire Wolf",
/// which only `monsters.json` holds).
pub fn once_ready<T, R>(cell: &std::sync::OnceLock<T>, ready: Option<R>, build: impl FnOnce(R) -> T) -> Option<&T> {
    if let Some(v) = cell.get() {
        return Some(v);
    }
    let ready = ready?;
    Some(cell.get_or_init(|| build(ready)))
}

pub fn switch_on(var: &str) -> bool {
    switch_value(std::env::var(var).ok().as_deref())
}

pub(crate) fn switch_value(v: Option<&str>) -> bool {
    !matches!(v.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// The window's per-session state of this lane (`presentation::window::UiState`, clientui HOOK field).
#[derive(Default)]
pub struct Window {
    pub hud: hud::HudState,
    /// the options applied while the client runs ([`live`])
    pub live: live::Live,
    /// Quick Cast ([`quick_cast`])
    pub quick: quick_cast::QuickCast,
    /// the Controls bindings the window's keys were built from ([`skill_keys::bindings_changed`])
    pub keys_seen: Option<Vec<[Option<d2r_ui::bindings::Input>; 2]>>,
    /// the recorder ([`recorder`])
    pub rec: recorder::Rec,
    /// the loading movie ([`intro`])
    pub loading: intro::Movie,
    /// the automap ([`automap`])
    pub automap: automap::Automap,
    /// The window device ([`hud::next_device_epoch`]) the loading movie, the
    /// automap and the recorder made their GPU objects on.
    pub device: u64,
    /// the summon portraits ([`pets`])
    pub pets: pets::Pets,
    /// the party's other players and the hireling tooltip ([`allies`])
    pub allies: allies::Allies,
    /// Select Previous / Next Skill ([`skill_cycle`])
    pub cycle: skill_cycle::Cycle,
    /// the HD hand cursor ([`cursor`])
    pub cursor: cursor::HandCursor,
    /// the Loading Screen row's corner logo ([`corner_logo`])
    pub corner: corner_logo::CornerLogo,
    /// the skills prepared last ([`Prepared`])
    #[cfg(feature = "world")]
    pub prepared: Prepared,
}

/// What the effects prepared ahead were chosen from: the engine's epoch, both hands, the skills.
#[cfg(feature = "world")]
#[derive(Default)]
pub struct Prepared(Option<(u64, [Option<u16>; 2], Option<std::sync::Arc<crate::presentation::SkillsView>>)>);

#[cfg(feature = "world")]
impl Prepared {
    /// Whether the hero's skills are to be prepared (again): another world, or other skills.
    fn due(&mut self, epoch: u64, snapshot: &crate::presentation::Snapshot) -> bool {
        let hands = [snapshot.hud.right_skill, snapshot.hud.left_skill];
        let same = self.0.as_ref().is_some_and(|(e, h, s)| {
            *e == epoch && *h == hands && match (s, &snapshot.skills) {
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                (a, b) => a.is_none() && b.is_none(),
            }
        });
        if !same {
            self.0 = Some((epoch, hands, snapshot.skills.clone()));
        }
        !same
    }
}

impl Window {
    /// Opening a world or reopening a level changes the wgpu instance. Object ids are local to
    /// each instance, so discard the old GPU objects when the device epoch changes, as in
    /// [`hud::HudState::on_device`]. Reusing them can address a different resource or a missing
    /// bind group layout. `D2R_CLIENT_DEVICE=0` disables the reset for comparisons.
    pub fn on_device(&mut self, epoch: u64) {
        if hud::pass_stale(self.device, epoch) && device_on() {
            self.release_gpu();
        }
        self.device = epoch;
    }

    /// The window lets go of its device (world adopt, level reopen).
    pub fn release_gpu(&mut self) {
        // The loading movie's pass always goes.
        self.loading.release_device_pass();
        self.corner.release_gpu(); // the corner logo's renderer, by the loading movie's rule
        if !device_on() {
            return;
        }
        self.loading.release_gpu();
        self.automap.release_gpu();
        self.rec.release_gpu();
        self.device = 0;
    }

    pub fn set_automap_view(&mut self, mode: d2r_ui::assets::UiMode, open_left: bool, open_right: bool) {
        self.automap.set_ui_mode(mode, open_left, open_right);
    }
}

/// Pass the connected hero's class to the effect stream and decide whether to keep the
/// loading screen stays up (d2r-render `castspawn::wait`; off with `D2R_CAST_SPAWN=0`). Safety: after
/// [`SPAWN_LIMIT_S`] s the screen ends anyway (one line). One line when the wait starts and ends.
pub fn spawn_wait(class: Option<u8>) -> bool {
    #[cfg(feature = "world")]
    {
        use d2r_render::map_particles::castspawn as s;
        use std::sync::atomic::{AtomicBool, Ordering};
        static WAITING: AtomicBool = AtomicBool::new(false);
        s::world_drawn(); // the timing line's "world drawn" (first call per world)
        if class.is_some() {
            s::set_hero_class(class);
        }
        let why = s::wait();
        let over = !s::travelling() && s::armed_s().is_some_and(|t| t > SPAWN_LIMIT_S);
        let wait = spawn_waiting();
        after_screen(wait);
        if WAITING.swap(wait, Ordering::Relaxed) != wait {
            match (&why, over) {
                (Some(w), false) => eprintln!("d2r-client spawn: the loading screen stays up: {w}"),
                (Some(w), true) => eprintln!("d2r-client spawn: the loading screen ends after {SPAWN_LIMIT_S} s although {w}"),
                (None, _) => eprintln!("d2r-client spawn: the loading screen ends: the hero's skill effects are built, the hero is placed and the ground is resident"),
            }
        }
        wait
    }
    #[cfg(not(feature = "world"))]
    {
        let _ = class;
        false
    }
}
/// For [`AFTER_S`] s after the loading
/// screen ends, every frame interval over 50 ms is logged with whether a script frame dump (a GPU read-back that stalls
/// its frame, `frame_dump`) ran in it, then one summary line. Diagnostics only.
#[cfg(feature = "world")]
fn after_screen(waiting: bool) {
    use std::sync::Mutex;
    use std::time::Instant;
    struct After {
        ended: Instant,
        last: Instant,
        dumps: u32,
        frames: u32,
        slow: u32,
        slow_dumps: u32,
        worst: f64,
    }
    static AFTER: Mutex<Option<After>> = Mutex::new(None);
    static WAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let was = WAS.swap(waiting, std::sync::atomic::Ordering::Relaxed);
    let Ok(mut a) = AFTER.lock() else { return };
    let now = Instant::now();
    let dumps = DUMPS.load(std::sync::atomic::Ordering::Relaxed);
    if was && !waiting {
        *a = Some(After { ended: now, last: now, dumps, frames: 0, slow: 0, slow_dumps: 0, worst: 0.0 });
        return;
    }
    let Some(s) = a.as_mut() else { return };
    let ms = now.duration_since(s.last).as_secs_f64() * 1e3;
    let dumped = dumps != s.dumps;
    s.frames += 1;
    if ms > 50.0 {
        s.slow += 1;
        s.slow_dumps += u32::from(dumped);
        if !dumped {
            s.worst = s.worst.max(ms);
        }
        eprintln!("d2r-client spawn after the screen: frame interval {ms:.0} ms at +{:.2} s{}", now.duration_since(s.ended).as_secs_f64(), if dumped { " (a script frame dump ran in it)" } else { "" });
    }
    (s.last, s.dumps) = (now, dumps);
    let t = now.duration_since(s.ended).as_secs_f64();
    if t >= AFTER_S {
        eprintln!("d2r-client spawn after the screen: {} frames in {t:.1} s ({:.1} FPS), {} over 50 ms ({} with a script frame dump), worst without a dump {:.0} ms", s.frames, f64::from(s.frames) / t, s.slow, s.slow_dumps, s.worst);
        *a = None;
    }
}
#[cfg(not(feature = "world"))]
fn after_screen(_waiting: bool) {}
/// The seconds [`after_screen`] watches.
pub const AFTER_S: f64 = 10.0;
/// Script frame dumps written (`frame_dump::finish`), for [`after_screen`].
pub static DUMPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// AUTHORED safety limit of the spawn wait.
pub const SPAWN_LIMIT_S: f64 = 90.0;

/// Whether the loading screen waits for the hero's skill effects (no log, no class).
pub fn spawn_waiting() -> bool {
    #[cfg(feature = "world")]
    {
        use d2r_render::map_particles::castspawn as s;
        s::wait().is_some() && (s::travelling() || !s::armed_s().is_some_and(|t| t > SPAWN_LIMIT_S)) // travel: its own limit
    }
    #[cfg(not(feature = "world"))]
    false
}

/// Off with `D2R_CLIENT_DEVICE=0`.
pub fn device_on() -> bool {
    switch_on("D2R_CLIENT_DEVICE")
}

/// The hero's usable skills, the likely next casts first: both hands, the hotkeys, then the rest.
#[cfg(feature = "world")]
fn own_skills(snapshot: &crate::presentation::Snapshot) -> Vec<u32> {
    let mut out: Vec<u32> = [snapshot.hud.right_skill, snapshot.hud.left_skill].into_iter().flatten().map(u32::from).collect();
    if let Some(skills) = snapshot.skills.as_deref() {
        let rest = skills.hotkeys.iter().flatten().map(|h| h.skill).chain(skills.selectable.iter().map(|s| s.id)).map(u32::from);
        for id in rest {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// The window's frame, before its UI pass (`presentation::window::App::draw`, clientui HOOK): the Text Overlay row
/// and the HUD key, the Sound / Music sliders on the mixer, the HUD rows and their pass. The pass draws beneath the
/// UI list (the game HUD, the menu, the options window, the Bestiary page), as the viewer draws its HUD beneath its
/// open panel; the window marks the CPU time end (`hud.timing.end`) after the UI pass.
#[allow(clippy::too_many_arguments)]
pub fn hud_pass(
    w: &mut Window,
    overlay: &d2r_ui::overlay::Overlay,
    snapshot: &crate::presentation::Snapshot,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    format: wgpu::TextureFormat,
    size: [u32; 2],
    world_drawn: bool,
) {
    w.hud.sync(&overlay.options.store);
    w.live.store_rows(&overlay.options.store);
    let (sound, music, _) = overlay.audio_state();
    audio::apply(sound, music, &overlay.options.store);
    // The loading screen stays until the hero's own and the shared skill effects are
    // built (d2r-render `castspawn`); the world draws beneath it.
    // The hero's class reaches the effect stream before the world's first frame.
    #[cfg(feature = "world")]
    if snapshot.hud.class.is_some() {
        d2r_render::map_particles::castspawn::set_hero_class(snapshot.hud.class);
    }
    let covered = world_drawn && spawn_wait(snapshot.hud.class);
    // The game's loading panel replaces the movie (`crate::loadscreen`).
    #[cfg(feature = "world")]
    let panel = crate::loadscreen::on(&overlay.options.store);
    #[cfg(not(feature = "world"))]
    let panel = false;
    // the Loading Screen row's `corner` draws the logo group instead of the loop ([`corner_logo`]).
    // `fit` shows clientload's loading panel; `corner` the logo instead (`loadscreen::on` is false then).
    let loading = !(world_drawn && !covered);
    #[cfg(feature = "world")]
    if !loading && !d2r_render::map_particles::castspawn::legacy_2d() && w.prepared.due(d2r_render::map_particles::cast::prewarm_epoch(), snapshot) {
        d2r_render::map_particles::cast::prewarm_skills(&own_skills(snapshot));
    }
    let corner = loading && !panel && intro::loading_on(&overlay.options.store) && intro::corner_on(&overlay.options.store);
    intro::loading_frame(&mut w.loading, &overlay.options.store, device, queue, encoder, target, format, w.hud.device(), size, (world_drawn && !covered) || corner || panel); // = !loading || corner || panel (int: the parenthesised form the clientui tests read)
    if corner {
        w.corner.encode(overlay, device, queue, encoder, target, format, w.hud.device(), size);
    } else {
        w.corner.hide();
    }
    w.automap.frame(&overlay.options.store, snapshot, device, queue, encoder, target, format, size, world_drawn);
    if w.hud.visible && switch_on(HUD_ENV) {
        let strings = |k: &str| overlay.assets.strings.get(k).cloned();
        let key = hud::hud_key_text(overlay.options.bindings(), &strings);
        let facts = hud::Facts { no_vsync: w.live.vsync_off(), ..hud::Facts::of(snapshot, size, world_drawn) };
        let mut lines = hud::lines(&w.hud.timing, &facts, &key);
        if let (Some(hint), Some(row)) = (recorder::hud_hint(overlay.options.bindings(), &strings), lines.last_mut()) {
            row.push_str(&format!("  {hint}"));
        }
        lines.extend(w.rec.hud_line());
        w.hud.encode(device, queue, encoder, target, format, &lines);
    } else if let Some(line) = w.rec.hud_line().filter(|_| !w.rec.recording()) {
        // a recorder notice (a refused key, the file being written) also with the HUD hidden
        w.hud.encode(device, queue, encoder, target, format, &[line]);
    }
}

#[cfg(all(test, feature = "world"))]
mod own_skill_tests {
    use crate::presentation::{SelectableSkill, SkillHotkey, SkillSide, SkillsView, Snapshot};

    #[test]
    fn hands_and_hotkeys_come_first_and_only_once() {
        let mut s = Snapshot::default();
        (s.hud.left_skill, s.hud.right_skill) = (Some(0), Some(47));
        let mut view = SkillsView::default();
        view.hotkeys[3] = Some(SkillHotkey { skill: 56, side: SkillSide::Right, source: None });
        view.hotkeys[5] = Some(SkillHotkey { skill: 47, side: SkillSide::Right, source: None });
        view.selectable = [36, 56, 0].map(|id| SelectableSkill { id, quantity: None, source: None, charge_rank: None }).to_vec();
        s.skills = Some(std::sync::Arc::new(view));
        assert_eq!(super::own_skills(&s), [47, 0, 56, 36]);
    }

    #[test]
    fn skills_are_prepared_once_per_world_and_change() {
        let mut s = Snapshot { skills: Some(std::sync::Arc::new(SkillsView::default())), ..Default::default() };
        let mut p = super::Prepared::default();
        assert!(p.due(1, &s) && !p.due(1, &s));
        assert!(p.due(2, &s) && !p.due(2, &s), "another world");
        s.hud.right_skill = Some(47);
        assert!(p.due(2, &s) && !p.due(2, &s), "another skill in hand");
        s.skills = Some(std::sync::Arc::new(SkillsView::default()));
        assert!(p.due(2, &s) && !p.due(2, &s), "other skills");
    }
}
