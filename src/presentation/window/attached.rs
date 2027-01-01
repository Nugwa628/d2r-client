//! Gameplay on the existing realm window. The realm owns event-loop policy and
//! releases its surface and stage before handing the window to this controller.

use super::{App, Gfx, WindowStop, world_host};
use crate::presentation::{Config, PresentationError, Presenter, Wake};
use crate::realm_link::GameLink;
use crate::realm_ui::checked_handoff::SurfaceOwner;
use crate::realm_ui::game_lease::{self, CheckedPresenter, DrainEvidence, GameLease, GameSurface, ReleasedGameSurface, SurfaceReplacement};
use crate::realm_ui::window_session::SessionId;
use crate::realm_ui::preview_act::ConfirmedAct;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::window::{Fullscreen, Window, WindowId};

const DRAIN_POLL: Duration = Duration::from_millis(16);

#[derive(Debug)]
pub(crate) enum RenderStop {
    SaveAndExit,
    NativeClose,
    NetworkEnded(Option<String>),
    RendererFailed(String),
}

#[derive(Debug)]
pub(crate) enum RenderEvent {
    FirstWorldPresented,
    StopRequested(RenderStop),
    Drained,
    DrainFailed(String),
}

#[derive(Debug)]
pub(crate) struct RenderNotice<G> {
    pub generation: G,
    pub event: RenderEvent,
}

struct WindowChrome {
    fullscreen: Option<Fullscreen>,
    resizable: bool,
}

impl WindowChrome {
    fn restore(self, window: &Window) {
        window.set_fullscreen(self.fullscreen);
        window.set_resizable(self.resizable);
        window.set_cursor_visible(true);
    }

    /// Restores resizability and cursor while keeping any Display Mode change the user made in-game.
    fn restore_preserving_display_mode(self, window: &Window) {
        let live_fs = crate::ui::live::start_fullscreen_for(Some(window));
        if window.fullscreen().is_some() != live_fs.is_some() {
            window.set_fullscreen(live_fs);
        }
        window.set_resizable(self.resizable);
        window.set_cursor_visible(true);
    }
}

pub(crate) struct AttachedGame<G> {
    generation: G,
    window: Arc<Window>,
    app: Option<App>,
    chrome: Option<WindowChrome>,
    drain: Option<world_host::WorldClose>,
    evidence: Result<Option<DrainEvidence>, String>,
    checked_close: Option<(CheckedPresenter, ReleasedGameSurface)>,
    surface_replacements: Vec<SurfaceReplacement>,
    notices: Vec<RenderNotice<G>>,
    first_sent: bool,
    native_close_sent: bool,
    confirmed_preview_act: Option<ConfirmedAct>,
}

impl AttachedGame<SessionId> {
    pub(crate) fn attach_leased(
        presenter: Presenter, config: Config, link: GameLink, window: Arc<Window>,
        proxy: EventLoopProxy<Wake>, generation: SessionId, lease: GameLease,
        natural_entry_release: Option<fn(u64) -> bool>,
    ) -> Result<Self, PresentationError> {
        if !lease.matches(window.id(), generation) {
            return Err(PresentationError("gameplay attachment belongs to another window or session".into()));
        }
        Self::attach_on(presenter, config, link, window, proxy, generation, Some(lease), natural_entry_release)
    }

    pub(crate) fn current_surface(&self) -> Option<GameSurface> {
        let app = self.app.as_ref()?;
        let gfx = app.gfx.as_ref()?;
        app.game_lease.as_ref()?.surface_key(gfx.window.id(), gfx.device_epoch).ok()
    }

    pub(crate) fn take_surface_replacements(&mut self) -> Vec<SurfaceReplacement> {
        if let Some(app) = self.app.as_mut() {
            self.surface_replacements.append(&mut app.surface_replacements);
        }
        std::mem::take(&mut self.surface_replacements)
    }

    pub(crate) fn take_checked_close(&mut self) -> Option<(CheckedPresenter, ReleasedGameSurface)> {
        self.checked_close.take()
    }
}

impl<G: Copy + Eq> AttachedGame<G> {
    pub(crate) fn set_entry_timing(&mut self, generation: G, timing: crate::realm_ui::entry_timing::Attached) {
        if generation == self.generation && let Some(app) = self.app.as_mut() && app.entry_timing.is_none() {
            app.entry_timing = Some((self.window.id(), timing));
        }
    }

    /// The pointer's place at the handoff from the realm screens.
    pub(crate) fn place_cursor(&mut self, cursor: [f32; 2]) {
        if let Some(ui) = self.app.as_mut().and_then(|app| app.ui.as_mut()) {
            ui.cursor = cursor;
        }
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    pub(crate) fn attach(
        presenter: Presenter,
        config: Config,
        link: GameLink,
        window: Arc<Window>,
        proxy: EventLoopProxy<Wake>,
        generation: G,
    ) -> Result<Self, PresentationError> {
        Self::attach_on(presenter, config, link, window, proxy, generation, None, None)
    }

    fn attach_on(
        presenter: Presenter, config: Config, link: GameLink, window: Arc<Window>,
        proxy: EventLoopProxy<Wake>, generation: G, lease: Option<GameLease>,
        natural_entry_release: Option<fn(u64) -> bool>,
    ) -> Result<Self, PresentationError> {
        let Presenter { shared, actions } = presenter;
        if shared.ended() {
            let reason = shared.end_reason().unwrap_or_else(|| "the game ended before attachment".into());
            shared.close();
            return Err(PresentationError(reason));
        }
        if !world_host::attached_scene_idle() {
            shared.close();
            return Err(PresentationError("the prior render plan is still open".into()));
        }
        let mut app = App::new(shared, actions, config);
        let (quiet, receiver) = mpsc::channel();
        drop(receiver);
        app.loading_actions = Some(crate::presentation::ActionSender(quiet));
        app.game_lease = lease;
        app.natural_entry_release = natural_entry_release;
        crate::loadscreen::reset_attachment();
        if let Err(error) = app.create_ui(App::settings(), Some(link)) {
            app.shared.close();
            return Err(error);
        }

        let chrome = WindowChrome { fullscreen: window.fullscreen(), resizable: window.is_resizable() };
        window.set_fullscreen(crate::ui::live::start_fullscreen_for(Some(&window)));
        window.set_cursor_visible(true);
        let gfx = if let Some(lease) = app.game_lease.as_ref() {
            Gfx::new_leased(window.clone(), lease)
        } else {
            Gfx::new(window.clone())
        };
        match gfx {
            Ok(gfx) => app.gfx = Some(gfx),
            Err(error) => {
                app.shared.close();
                chrome.restore(&window);
                return Err(error);
            }
        }
        app.refresh_frame_period();
        app.shared.attach(proxy);
        app.read_snapshot();
        app.redraw();
        Ok(Self {
            generation, window, app: Some(app), chrome: Some(chrome), drain: None,
            evidence: Ok(None), checked_close: None, surface_replacements: Vec::new(),
            notices: Vec::new(), first_sent: false, native_close_sent: false, confirmed_preview_act: None,
        })
    }

    fn emit(&mut self, event: RenderEvent) {
        self.notices.push(RenderNotice { generation: self.generation, event });
    }

    pub(crate) fn take_notices(&mut self) -> Vec<RenderNotice<G>> {
        std::mem::take(&mut self.notices)
    }

    /// A Wake is only a pulse. Read this presenter's generation-local mailbox.
    pub(crate) fn wake(&mut self) {
        let Some(app) = self.app.as_mut() else { return };
        if app.shared.ended() {
            let reason = app.shared.end_reason();
            self.stop_with_notice(RenderStop::NetworkEnded(reason));
        } else if let Some(lease) = &app.game_lease
            && let Err(error) = lease.gpu().check_health()
        {
            // Events and minimized waits both pass through wake before retrying.
            self.stop_with_notice(RenderStop::RendererFailed(error));
        } else {
            app.read_snapshot();
        }
    }

    pub(crate) fn window_event(&mut self, id: WindowId, event: WindowEvent) {
        if id != self.window.id() {
            return;
        }
        if matches!(&event, WindowEvent::CloseRequested) {
            native_close_ends_process();
            if !self.native_close_sent {
                self.native_close_sent = true;
                self.stop_with_notice(RenderStop::NativeClose);
            }
            return;
        }
        self.wake();
        let Some(app) = self.app.as_mut() else { return };
        if !app.input_ready() && !loading_event(&event) {
            if let Some(ui) = app.ui.as_mut() {
                crate::display::track_cursor(&mut ui.cursor, &event);
            }
            if let Some(ui) = app.ui.as_ref().filter(|ui| ui.trace_presses) {
                match &event {
                    WindowEvent::MouseInput { state, button, .. } => {
                        ui.trace_input("window-input-rejected", format_args!("reason=attached-loading button={button:?} state={state:?}"));
                    }
                    WindowEvent::KeyboardInput { event, is_synthetic, .. } if !event.repeat
                        && super::key_vk(event).is_some_and(|vk| super::press_trace::force_binding(&ui.keys, vk)) => {
                        ui.trace_input("force-key-rejected", format_args!("reason=attached-loading state={:?} synthetic={is_synthetic}", event.state));
                    }
                    _ => {}
                }
            }
            return;
        }
        app.dispatch_window_event(event);
        let did_present = app.first_world_presented;
        let stop = match app.stop_intent.take() {
            Some(WindowStop::SaveAndExit) => Some(RenderStop::SaveAndExit),
            Some(WindowStop::Failed) => Some(RenderStop::RendererFailed(
                app.error.take().map_or_else(|| "gameplay presentation failed".into(), |error| error.0),
            )),
            _ => None,
        };
        if did_present && !self.first_sent {
            self.first_sent = true;
            self.emit(RenderEvent::FirstWorldPresented);
        }
        if let Some(stop) = stop {
            self.stop_with_notice(stop);
        }
    }

    pub(crate) fn request_stop(&mut self, generation: G) {
        if generation == self.generation {
            self.begin_stop();
        }
    }

    fn stop_with_notice(&mut self, reason: RenderStop) {
        self.emit(RenderEvent::StopRequested(reason));
        self.begin_stop();
    }

    /// Merge this deadline with the realm's own polling deadline.
    pub(crate) fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant> {
        self.wake();
        if self.drain.as_ref().is_some_and(world_host::WorldClose::is_finished) {
            let result = self.drain.take().expect("checked above").join();
            let projected = game_lease::project_joined(result, std::mem::replace(&mut self.evidence, Ok(None)));
            let notice = match projected {
                Ok(receipt) => {
                    self.checked_close = receipt;
                    RenderEvent::Drained
                }
                Err(error) => RenderEvent::DrainFailed(error),
            };
            self.emit(notice);
        }
        if self.drain.is_some() {
            return Some(Instant::now() + DRAIN_POLL);
        }
        self.app.as_mut()?.presentation_deadline(event_loop)
    }
}

impl<G> AttachedGame<G> {
    pub(crate) fn confirmed_preview_act(&self) -> Option<ConfirmedAct> {
        self.confirmed_preview_act
    }

    fn begin_stop(&mut self) {
        if let Some(mut app) = self.app.take() {
            // No frame reads the mailbox after this point. Prefer a pending server
            // snapshot over the one already consumed by gameplay presentation.
            let identity = app.shared.take_latest().and_then(|snapshot| snapshot.world_identity)
                .or_else(|| app.ui.as_ref().and_then(|ui| ui.snapshot.world_identity));
            self.confirmed_preview_act = identity.and_then(|world| ConfirmedAct::from_world_index(world.act));
            self.surface_replacements.append(&mut app.surface_replacements);
            let (drain, evidence) = release_play_renderer(app);
            self.drain = Some(drain);
            self.evidence = evidence;
            if let Some(chrome) = self.chrome.take() {
                chrome.restore_preserving_display_mode(&self.window);
            }
        }
    }
}

impl<G> Drop for AttachedGame<G> {
    fn drop(&mut self) {
        // The normal owner polls to completion. A terminal drop must still reap the job.
        self.begin_stop();
        if let Some(drain) = self.drain.take()
            && let Err(error) = drain.join()
        {
            eprintln!("d2r-client presentation: attached renderer teardown: {error}");
        }
    }
}

/// PERF.initial-load-shutdown: a native close of the gameplay window ends the process, so the renderer drain stops
/// waiting for a world open that is still loading (`world_host::leave_open_to_exit`).
pub(crate) fn native_close_ends_process() {
    world_host::leave_open_to_exit();
}

fn loading_event(event: &WindowEvent) -> bool {
    matches!(event, WindowEvent::RedrawRequested | WindowEvent::Resized(_)
        | WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. }
        | WindowEvent::Occluded(_) | WindowEvent::Focused(_))
}

fn release_play_renderer(mut app: App) -> (world_host::WorldClose, Result<Option<DrainEvidence>, String>) {
    // The existing network loop observes this stop. It owns Leave and network join.
    app.shared.close();
    if let Some(feed) = &app.config.world_casts {
        feed.set_ready(false);
        feed.publish_fire_bolt_hold(None);
        if super::rejoin_reset_on() {
            feed.publish_left_ground_hold(None);
        }
    }
    #[cfg(feature = "world")]
    if super::rejoin_reset_on() {
        d2r_render::shapeshift::set_player_states(&[]);
        d2r_render::world_host::client::meditation::set_confirmed(std::iter::empty());
        d2r_render::world_host::client::confirmed_auras::set_confirmed(std::iter::empty());
        d2r_render::map_particles::aura_turn::set_aura_states(std::iter::empty()); // aura-turn 1212
    }
    app.release_ui_gpu();
    drop(app.ui.take());
    crate::loadscreen::reset_attachment();
    let game = app.game_lease.take();
    let (world, evidence) = if let Some(Gfx { window, surface, device, queue, renderer, world, device_epoch, .. }) = app.gfx.take() {
        d2r_ui::gpu::retire_device(&device);
        let window_id = window.id();
        let surface_owner = (renderer, surface, queue, device, window);
        let evidence = if let Some(lease) = game {
            (|| {
                let key = lease.surface_key(window_id, device_epoch)?;
                let released = SurfaceOwner::new(surface_owner, key).release();
                let scope = world.closing_scope().ok_or("no current world owner to certify presenter close")?;
                Ok(Some((lease, scope, key, released)))
            })()
        } else {
            drop(surface_owner);
            Ok(None)
        };
        (world, evidence)
    } else {
        let evidence = if game.is_some() { Err("no owned game surface to release".into()) } else { Ok(None) };
        (world_host::WorldSlot::None, evidence)
    };
    drop(app);
    (world.drain_attachment(), evidence)
}

#[cfg(test)]
mod tests {
    use super::loading_event;
    use crate::display::track_cursor;
    use winit::event::{DeviceId, WindowEvent};

    #[test]
    fn a_mouse_that_rests_since_the_loading_screen_has_a_place() {
        let mut cursor = [-1., -1.];
        let position = winit::dpi::PhysicalPosition::new(773., 411.);
        let moved = WindowEvent::CursorMoved { device_id: DeviceId::dummy(), position };
        assert!(!loading_event(&moved), "the loading world itself still gets no input");
        track_cursor(&mut cursor, &moved);
        assert_eq!(cursor, [773., 411.]);
        track_cursor(&mut cursor, &WindowEvent::Focused(true));
        assert_eq!(cursor, [773., 411.]);
        track_cursor(&mut cursor, &WindowEvent::CursorLeft { device_id: DeviceId::dummy() });
        assert_eq!(cursor, [-1., -1.]);
    }

    #[test]
    fn loading_event_forwards_focus_gain_and_loss() {
        assert!(loading_event(&WindowEvent::Focused(false)));
        assert!(loading_event(&WindowEvent::Focused(true)));
        assert!(loading_event(&WindowEvent::Occluded(true)));
        assert!(loading_event(&WindowEvent::Occluded(false)));
        assert!(loading_event(&WindowEvent::RedrawRequested));
        assert!(!loading_event(&WindowEvent::CloseRequested));
    }
}
