//! One gameplay controller on the realm window. Only this adapter sees both generations.
use super::{App, Gfx, JoinedGame, Screen};
use super::native_lifecycle::{Game as WitnessGame, Request, Trace};
use super::return_fence::GameKey;
use super::checked_handoff::{self, Handoff, SurfaceKey, SurfaceOwner};
use super::game_lease::{self, GameLease, ReleasedGameSurface};
use super::worker::CommittedReturn;
use crate::play::{CheckedNetworkEvent, CheckedNetworkStartError, NetworkReceipt};

type NetworkOwner = (WindowId, GameKey);
type CheckedFlow = Handoff<WindowId, SessionId, GameKey>;

struct Checked {
    flow: CheckedFlow,
    initial_surface: game_lease::GameSurface,
    realm_surface: Option<ReleasedGameSurface>,
}

impl checked_handoff::RealmReturned<GameKey> for CommittedReturn {
    fn worker(&self) -> GameKey {
        let (generation, destination) = self.key();
        GameKey { generation, destination }
    }
}

use super::window_session::{Completion, Effects, Event, Origin, Phase, SessionId, WindowSession};
use crate::play::{AttachedNetwork, AttachedNetworkEvent, AttachedNetworkOutcome, AttachedNetworkPhase};
use crate::presentation::{AttachedGame, Config, Presenter, RenderEvent, RenderStop, Wake};
use crate::presentation::PresenterWindow as _; // crates/client-split: Presenter::attach (bin side)
use crate::realm_link::{GameLink, RealmLink};
use std::sync::Arc;
use std::task::Poll;
use std::time::Instant;
use serde_json::{Value, json};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

pub(super) struct Embedded {
    session: WindowSession<Arc<Window>>,
    proxy: EventLoopProxy<Wake>,
    active: Option<Active>,
    network: AttachedNetwork<SessionId>,
    checked_network: AttachedNetwork<SessionId, NetworkOwner>,
    returning_flow: Option<CheckedFlow>,
    returning: Option<(SessionId, GameKey, bool)>,
    rearm_on_sign_in: bool,
    fatal: Option<String>,
    quit: bool,
}

struct Active {
    exit: GameExit,
    id: SessionId,
    key: GameKey,
    link: RealmLink,
    game_link: Option<GameLink>,
    start: Option<(Presenter, Config)>,
    presenter: Option<AttachedGame<SessionId>>,
    stage_detached: bool,
    realm_surface_released: bool,
    presenter_drained: bool,
    confirmed_preview_act: Option<super::preview_act::ConfirmedAct>,
    attach_attempted: bool,
    timing: Option<super::entry_timing::Accepted>,
    checked: Option<Checked>,
    /// The joined character's expansion flag (roster row), for the 0xB4 refusal text.
    expansion: bool,
    /// The realm game rides a QUIC join target (never single player, LAN or a TCP/IP game).
    is_quic: bool,
}

// Only a generation that accepted LogonConfirmed and FirstWorldPresented can
// be Playing. The network can publish EOF before its wake reaches the window.
#[derive(Default)]
struct GameExit {
    mailbox: std::sync::Weak<crate::presentation::Shared>,
    requested_in_play: bool,
    ended: bool,
}

impl GameExit {
    fn request(&mut self, phase: Phase) {
        self.requested_in_play |= phase == Phase::Playing;
    }

    // Native CloseRequested bypasses AttachedGame::window_event and its wake
    // check. Sample before requesting stop, while a live presenter still owns
    // the mailbox. Save and Exit has already closed it by the time we get notice.
    fn request_native_close(&mut self, phase: Phase) {
        if self.mailbox.upgrade().is_some_and(|shared| !shared.ended()) {
            self.request(phase);
        }
    }

    fn finish(&mut self, outcome: &AttachedNetworkOutcome) {
        self.ended = matches!(outcome, AttachedNetworkOutcome::Ended { sent_leave: true });
    }

    fn eligible(&self) -> bool {
        self.requested_in_play && self.ended
    }
}

/// A realm-route D2GS 0xB4 refusal before GameFlags as a notice in the classic
/// game text of its code. An open (TCP/IP) game presents it from its save sink (`worker_tcpip::notices`); other
/// realm logon failures fall through to `quic_logon_notice` and `realm_logon_error_notice`.
pub(super) fn logon_refusal(tcpip: bool, error: &std::io::Error, expansion: bool) -> Option<String> {
    if tcpip {
        return None;
    }
    if crate::wire::mod_protocol::is_mod_reject_error(error) {
        return Some(error.to_string());
    }
    let code = crate::open_game::refusal_code(error)?;
    Some(super::refusals::system_error(code, expansion, &error.to_string()))
}

pub(super) fn realm_logon_error_notice(error: &std::io::Error) -> String {
    use std::io::ErrorKind;

    let lower = error.to_string().to_ascii_lowercase();
    if matches!(error.kind(), ErrorKind::InvalidData | ErrorKind::Other | ErrorKind::PermissionDenied) {
        if ["certificate", "fingerprint", "x509", "cryptographic handshake"]
            .iter()
            .any(|needle| lower.contains(needle))
        {
            return "Failed to join game: TLS certificate verification failed".to_owned();
        }
        if lower.contains("tls") {
            return "Failed to join game: TLS handshake failed".to_owned();
        }
    }
    match error.kind() {
        ErrorKind::TimedOut => "Failed to join game: connection timed out".to_owned(),
        ErrorKind::ConnectionAborted if lower.contains("timed out") => {
            "Failed to join game: connection timed out".to_owned()
        }
        ErrorKind::ConnectionRefused => "Failed to join game: connection refused".to_owned(),
        ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe => "Failed to join game: connection closed by game server".to_owned(),
        ErrorKind::NotConnected => "Failed to join game: could not reach game server".to_owned(),
        ErrorKind::InvalidData => "Failed to join game: incompatible or invalid server response".to_owned(),
        ErrorKind::PermissionDenied => {
            if error.to_string() == crate::ruleset::ROTW_UNAVAILABLE {
                crate::ruleset::ROTW_UNAVAILABLE.to_owned()
            } else {
                "Failed to join game: connection rejected by game server".to_owned()
            }
        }
        _ => "Failed to join game: unable to connect to game server".to_owned(),
    }
}

/// What a finished game network needs to say why it ended.
pub(super) struct FinishedContext {
    pub tcpip: bool,
    pub quic: bool,
    pub expansion: bool,
    pub requested_in_play: bool,
    pub notice_set: bool,
}

/// The notice of a finished game network, `None` when the game ended as the player asked or a reason is already
/// shown. A realm QUIC game the server ended unasked gets the D8 text; the window still drains and returns to the
/// lobby (or character select) so the player can rejoin at once.
pub(super) fn finished_notice(cx: &FinishedContext, outcome: AttachedNetworkOutcome) -> Option<String> {
    let realm_quic = cx.quic && !cx.tcpip;
    let unprompted = !cx.requested_in_play && !cx.notice_set;
    match outcome {
        AttachedNetworkOutcome::FaultBeforeD2gs => Some("The diagnostic game connection stopped before logon.".into()),
        AttachedNetworkOutcome::Panicked => Some("the gameplay network worker stopped unexpectedly".into()),
        AttachedNetworkOutcome::Failed { phase: AttachedNetworkPhase::Logon, error } => logon_refusal(cx.tcpip, &error, cx.expansion)
            .or_else(|| if realm_quic { super::refusals::quic_logon_notice(&error) } else { None })
            .or_else(|| (!cx.tcpip).then(|| realm_logon_error_notice(&error))),
        AttachedNetworkOutcome::Failed { phase: AttachedNetworkPhase::Session, error }
            if realm_quic && super::refusals::is_transport_loss(&error) =>
        {
            unprompted.then(|| super::refusals::GAME_SERVER_ENDED_NOTICE.to_owned())
        }
        AttachedNetworkOutcome::Failed { error, .. } => Some(error.to_string()),
        AttachedNetworkOutcome::Ended { sent_leave: false } if realm_quic && unprompted => {
            Some(super::refusals::GAME_SERVER_ENDED_NOTICE.to_owned())
        }
        _ => None,
    }
}

/// The end reason of a presenter whose game ended before attachment (`None` inside: no reason), closing its window
/// side as `AttachedGame::attach_on` does; `None` while the game runs.
pub(super) fn ended_before_attach(presenter: &Presenter) -> Option<Option<String>> {
    if !presenter.shared.ended() {
        return None;
    }
    let reason = presenter.shared.end_reason();
    presenter.shared.close();
    Some(reason)
}

fn witness_game(id: SessionId, key: GameKey) -> WitnessGame {
    WitnessGame { session: id, worker: key.generation, route: key.destination }
}

impl Embedded {
    pub(super) fn new(window: Arc<Window>, proxy: EventLoopProxy<Wake>) -> Self {
        Self { session: WindowSession::new(window), proxy, active: None, network: AttachedNetwork::default(), checked_network: AttachedNetwork::default(), returning_flow: None, returning: None, rearm_on_sign_in: false, fatal: None, quit: false }
    }

    pub(super) fn owns(&self, id: WindowId) -> bool {
        self.session.window().id() == id
    }

    pub(super) fn window(&self) -> &Window {
        self.session.window()
    }

    pub(super) fn witness_game_ended(&self, trace: &mut Trace, generation: super::GameGeneration) {
        if let Some((id, key, _)) = self.returning && key.generation == generation {
            trace.mark(self.window(), Some(witness_game(id, key)), "game_ended_sent", json!({}));
        }
    }

    fn mark_active(&self, app: &mut App, kind: &'static str, fields: Value) {
        if let (Some(trace), Some(run)) = (app.witness.as_mut(), self.active.as_ref()) {
            trace.mark(self.window(), Some(witness_game(run.id, run.key)), kind, fields);
        }
    }

    pub(super) fn realm_visible(&self) -> bool {
        self.session.phase() == Phase::Realm
    }

    pub(super) fn quit_ready(&self) -> bool {
        self.quit
    }

    pub(super) fn has_fatal(&self) -> bool {
        self.fatal.is_some()
    }

    pub(super) fn relay(&mut self) -> Option<&mut RealmLink> {
        self.active.as_mut().map(|run| &mut run.link)
    }

    pub(super) fn start(&mut self, app: &mut App, joined: JoinedGame) {
        crate::ui::char_bindings::set_active_scope(&app.server, &app.front.account);
        let key = GameKey::of(&joined);
        let request = match (key.destination, joined.direct_named_join) {
            (super::ReturnTo::Lobby, true) => Request::NamedJoin,
            (super::ReturnTo::Lobby, false) => Request::CreateGame,
            (super::ReturnTo::CharacterSelect, _) => Request::PrivatePlay,
        };
        let origin = match key.destination {
            super::ReturnTo::Lobby => Origin::Lobby,
            super::ReturnTo::CharacterSelect => Origin::PrivatePlay,
        };
        // The 0xB4 refusal text of codes 17 and 18 differs for an expansion character (`system_error_key`).
        let char_index = joined.ticket.character.as_ref()
            .and_then(|(name, _)| app.front.rows.iter().position(|(row, _)| row.name.eq_ignore_ascii_case(name)));
        let expansion = char_index
            .and_then(|i| app.front.rows.get(i))
            .is_none_or(|(row, _)| row.expansion);
        let realm_edition = char_index.and_then(|i| app.front.online_editions.get(i).copied().flatten());
        // The QUIC target of a realm join travels beside the unchanged ticket; local games have none.
        let quic = super::worker::take_quic_target(joined.generation);
        let is_quic = quic.is_some();
        let Ok(start) = self.session.accept(joined.ticket, origin) else {
            // The realm fence prevents another accepted ticket while this window is occupied.
            return;
        };
        let owner = (self.window().id(), key);
        let flow = if let Some(lease) = app.render_lease.as_ref() {
            let result = (|| {
                let gfx = app.gfx.as_ref().ok_or("the current realm surface is missing")?;
                let mut lease = lease.borrow_mut();
                let surface = SurfaceKey {
                    window: gfx.window.id(), owner: lease.realm()?.owner, epoch: gfx.renderer.device_epoch(),
                };
                Handoff::start(&mut lease, checked_handoff::GameKey { window: owner.0, session: start.id, worker: key }, surface)
                    .map(|flow| Checked { flow, initial_surface: surface, realm_surface: None })
            })();
            match result {
                Ok(flow) => Some(flow),
                Err(error) => { app.error = Some(error.into()); self.quit = true; return; }
            }
        } else {
            None
        };
        app.retire_character_audio();
        let game = witness_game(start.id, key);
        let fault = app.witness.as_mut().is_some_and(|trace| trace.ticket(self.window(), game, request, &start.ticket.game_name));
        let (mut link, game_link) = RealmLink::local_pair();
        super::lobby_state::link_started(&mut link, &app.front);
        self.active = Some(Active {
            exit: GameExit::default(),
            id: start.id, key, link, game_link: Some(game_link),
            start: None, presenter: None, stage_detached: false, realm_surface_released: false,
            presenter_drained: false, confirmed_preview_act: None, attach_attempted: false, timing: joined.timing, checked: flow,
            expansion, is_quic,
        });
        // Start D2GS off-thread before making a potentially expensive loading frame.
        let (network_start, absent) = if app.render_lease.is_some() {
            match self.checked_network.start_checked(start.id, owner, start.ticket, quic, realm_edition, self.proxy.clone(), fault) {
                Ok(()) => (Ok(()), None),
                Err(CheckedNetworkStartError::NoWorker { error, receipt }) => (Err(error), Some(receipt)),
                Err(CheckedNetworkStartError::Rejected(error)) => (Err(error), None),
            }
        } else {
            (self.network.start(start.id, start.ticket, quic, realm_edition, self.proxy.clone(), fault), None)
        };
        if network_start.is_ok() && app.witness.is_some() {
            self.mark_active(app, "network_started", json!({}));
        }
        draw_loading(app, game);
        if let Some(gfx) = app.gfx.take() {
            d2r_ui::gpu::retire_device(&gfx.device);
            let run = self.active.as_mut().expect("active handoff");
            if let Some(checked) = run.checked.as_mut() {
                let key = SurfaceKey {
                    window: gfx.window.id(), owner: checked.initial_surface.owner,
                    epoch: gfx.renderer.device_epoch(),
                };
                checked.realm_surface = Some(SurfaceOwner::new(gfx, key).release());
            } else {
                drop(gfx);
            }
            run.realm_surface_released = true;
            if app.witness.is_some() {
                self.mark_active(app, "realm_surface_released", json!({}));
            }
        }
        app.clear_handoff_input();
        if let Err(error) = app.stage.start_detach() {
            self.active.as_mut().expect("active handoff").stage_detached = true;
            self.fail_teardown(app, format!("{error:?}"));
        }
        if let Err(error) = network_start {
            if app.front.screen != Screen::Closed {
                app.front.game_failure_notice(error.to_string());
            }
            if let Some(receipt) = absent {
                self.network_closed(app, receipt);
            } else if app.render_lease.is_some() {
                self.fail_teardown(app, "checked network rejected the game generation".into());
            } else {
                self.event(app, start.id, Event::NetworkDrained);
            }
        }
    }

    pub(super) fn ready(&mut self, app: &mut App, committed: CommittedReturn) {
        let (generation, destination) = committed.key();
        let key = GameKey { generation, destination };
        if let Some((id, waiting, prompt)) = self.returning
            && waiting == key
        {
            if let Some(lease) = app.render_lease.as_ref() {
                let result = self.returning_flow.take().ok_or("missing checked return flow")
                    .and_then(|mut flow| flow.return_to_realm(&mut lease.borrow_mut(), &committed));
                if let Err(error) = result { app.error = Some(error.into()); self.quit = true; return; }
            }
            self.event(app, id, Event::RealmReady);
            if self.realm_visible() {
                let game = witness_game(id, key);
                if let Some(trace) = app.witness.as_mut() {
                    if app.front.witness_roster.take() == Some(key.generation)
                        && key.destination == super::ReturnTo::CharacterSelect
                    {
                        trace.mark(self.window(), Some(game), "private_roster_applied", json!({"looks": true, "characters": true}));
                    }
                    trace.mark(self.window(), Some(game), "game_returned", json!({"batch_committed": true}));
                }
                self.returning = None;
                // The worker has committed this exact return, including TCP/IP save retirement.
                // Never prompt while returning to Character Select or Lobby; only record
                // eligibility so the prompt can appear after the full client closes.
                if prompt && self.fatal.is_none() {
                    app.record_game_completed();
                }
                if self.rearm_stage(app) {
                    if let Some(trace) = app.witness.as_mut() {
                        trace.mark(self.window(), Some(game), "stage_rearmed", json!({}));
                    }
                    self.restore_surface(app, Some(game));
                }
            }
        }
    }

    pub(super) fn recover_closed(&mut self, app: &mut App) {
        let mut recovered = false;
        if self.active.is_none() && self.returning.is_some()
            && let Some(lease) = app.render_lease.as_ref()
        {
            // The realm closed while the game returned (MadWars, z54b: exit 1 here). Both drains
            // are done; the window takes the realm surface back and shows the recovery sign-in with the notice.
            let result = self.returning_flow.take().ok_or("missing checked return flow")
                .and_then(|mut flow| flow.return_to_closed_realm(&mut lease.borrow_mut()).map(|_| ()));
            if let Err(error) = result {
                app.error = Some(format!("realm closed before the checked GameReturned acknowledgement: {error}"));
                self.quit = true;
                return;
            }
            eprintln!("d2r-client realm: the realm closed during the game return; the window shows the sign-in");
            recovered = true;
        }
        // The checked flow is spent once the closed return succeeded: never retry it on a later frame (that read as
        // a fatal "missing checked return flow").
        if self.active.is_none() && (self.session.abandon_return() | recovered) {
            self.returning = None;
            // Keep the stage detached on the recovery sign-in surface. A fresh roster rearms it.
            self.rearm_on_sign_in = true;
            self.restore_surface(app, None);
        }
    }

    pub(super) fn rearm_after_sign_in(&mut self, app: &mut App) {
        if self.rearm_on_sign_in && app.front.screen == Screen::Select && app.front.login.is_none() {
            self.rearm_on_sign_in = false;
            self.rearm_stage(app);
        }
    }

    fn rearm_stage(&mut self, app: &mut App) -> bool {
        if let Err(error) = app.stage.rearm_after_joined_game() {
            app.error = Some(format!("realm stage reentry: {error:?}"));
            self.quit = true;
            return false;
        }
        app.stage_lease_started = false;
        true
    }

    fn restore_surface(&self, app: &mut App, game: Option<WitnessGame>) {
        crate::loadscreen::clear_handoff(&mut app.overlay);
        app.clear_handoff_input();
        if app.gfx.is_none() {
            let window = self.session.window().clone();
            let surface = if app.render_lease.is_some() { app.restore_checked_surface(window) } else { Gfx::new(window) };
            match surface {
                Ok(gfx) => {
                    if let (Some(trace), Some(game)) = (app.witness.as_mut(), game) {
                        trace.mark(&gfx.window, Some(game), "surface_restored", json!({}));
                    }
                    app.gfx = Some(gfx);
                    if app.render_lease.is_some() && let Some(sounds) = app.sounds.as_ref() {
                        sounds.restore_ui_mixer();
                    }
                }
                Err(error) => app.error = Some(error),
            }
        }
        self.session.window().request_redraw();
    }

    fn request_game_exit(&mut self) {
        if let Some(run) = self.active.as_mut() {
            run.exit.request(self.session.phase());
        }
    }

    pub(super) fn window_event(&mut self, app: &mut App, id: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            // PERF.initial-load-shutdown: native close is terminal; a world still loading is left to the process end.
            crate::presentation::native_close_ends_process();
            if let Some(run) = self.active.as_mut() {
                run.exit.request_native_close(self.session.phase());
            }
            let effects = self.session.close_window();
            self.apply(app, effects);
        } else if let Some(host) = self.active.as_mut().and_then(|run| run.presenter.as_mut()) {
            host.window_event(id, event);
            self.notices(app);
        }
    }

    pub(super) fn wake(&mut self, app: &mut App) {
        if let Some(host) = self.active.as_mut().and_then(|run| run.presenter.as_mut()) {
            host.wake();
        }
        self.notices(app);
    }

    pub(super) fn poll(&mut self, app: &mut App, event_loop: &ActiveEventLoop) -> Option<Instant> {
        let id = self.active.as_ref()?.id;
        // Finished is emitted by the network slot only after joining its worker. Read both
        // notices before attempting attach, since both may already be available.
        while let Some(notice) = self.network_notice(app, id) {
            match notice {
                AttachedNetworkEvent::Started { id: started, presenter, config } if started == id => {
                    if self.session.phase() == Phase::Loading {
                        if app.witness.is_some() {
                            self.mark_active(app, "network_ready", json!({"d2gs_logon_confirmed": true}));
                        }
                        self.event(app, id, Event::LogonConfirmed);
                        if app.front.screen == Screen::InGame { app.front.game_connected(); }
                        let run = self.active.as_mut().expect("active handoff");
                        run.exit.mailbox = Arc::downgrade(&presenter.shared);
                        run.start = Some((presenter, config));
                    }
                }
                AttachedNetworkEvent::Finished { id: finished, outcome, d2gs_logon_attempts } if finished == id => {
                    let run = self.active.as_mut().expect("active handoff");
                    run.exit.finish(&outcome);
                    let (expansion, quic, requested_in_play) = (run.expansion, run.is_quic, run.exit.requested_in_play);
                    let witness_outcome = match &outcome {
                        AttachedNetworkOutcome::FaultBeforeD2gs => Some("fault_before_d2gs"),
                        AttachedNetworkOutcome::Ended { .. } => Some("ended"),
                        _ => None,
                    };
                    if let (true, Some(outcome), Some(attempts)) = (app.witness.is_some(), witness_outcome, d2gs_logon_attempts) {
                        self.mark_active(app, "network_drained", json!({"joined": true, "outcome": outcome, "d2gs_logon_attempts": attempts}));
                    }
                    if let AttachedNetworkOutcome::Failed { phase, error } = &outcome {
                        eprintln!("d2r-client realm: attached gameplay {phase:?}: {error}");
                    }
                    let cx = FinishedContext {
                        tcpip: app.front.select.tcpip.is_some(),
                        quic,
                        expansion,
                        requested_in_play,
                        notice_set: app.front.notice.is_some(),
                    };
                    let failure = finished_notice(&cx, outcome);
                    if let Some(error) = failure
                        && app.front.screen != Screen::Closed
                    {
                        app.front.game_failure_notice(super::refusals::localize_text(&app.overlay.assets, &error));
                    }
                    self.event(app, id, Event::NetworkDrained);
                }
                _ => {}
            }
        }
        if self.active.as_ref().is_some_and(|run| !run.stage_detached) {
            match app.stage.poll_detach() {
                Poll::Ready(Ok(())) => {
                    self.active.as_mut().expect("active handoff").stage_detached = true;
                    if let Err(error) = self.stage_closed(app) {
                        self.fail_teardown(app, error);
                    }
                }
                Poll::Ready(Err(error)) => {
                    self.active.as_mut().expect("active handoff").stage_detached = true;
                    self.fail_teardown(app, format!("{error:?}"));
                }
                Poll::Pending => {}
            }
        }
        self.attach(app, id);
        let deadline = self.active.as_mut().and_then(|run| run.presenter.as_mut()?.about_to_wait(event_loop));
        self.notices(app);
        // A failed teardown ends the app (`quit`) and leaves no presenter or drain receipt. Polling again
        // after handing off the fatal error would mistake this for a game that never attached and replace
        // the teardown error with this route's refusal.
        if self.session.phase() == Phase::Draining
            && self.fatal.is_none()
            && !self.quit
            && self.active.as_ref().is_some_and(|run| run.stage_detached && run.presenter.is_none() && !run.presenter_drained)
        {
            let run = self.active.as_mut().expect("active handoff");
            let result = if let Some(checked) = run.checked.as_mut() {
                let lease = app.render_lease.as_ref().expect("checked route has one app device");
                checked.flow.poll_never_attached(&mut lease.borrow_mut())
            } else { Ok(true) };
            match result {
                Ok(true) => {
            if let (Some(run), Some(trace)) = (self.active.as_ref(), app.witness.as_mut()) {
                let game = witness_game(run.id, run.key);
                if !run.attach_attempted && run.realm_surface_released && trace.stage_certified(game)
                    && !d2r_render::world_host::generated::plan_open()
                {
                    trace.mark(self.window(), Some(game), "renderer_drained",
                        json!({"kind": "never_attached", "joined": true, "open_plan": false, "surface_released": true}));
                }
            }
                    self.presenter_drained(app, id);
                }
                Ok(false) => {} // The network slot still owns its cleanup.
                Err(error) => self.fail_teardown(app, error.into()),
            }
        }
        self.exit_if_fatal(app);
        deadline
    }

    fn attach(&mut self, app: &mut App, id: SessionId) {
        if self.session.phase() != Phase::Loading || self.fatal.is_some() {
            return;
        }
        let Some(run) = self.active.as_mut().filter(|run| run.stage_detached) else { return };
        if run.checked.is_some() && !self.checked_network.is_live_checked(id, (self.session.window().id(), run.key)) {
            return;
        }
        let Some((presenter, config)) = run.start.take() else { return };
        // The server can end the game during loading (a 0xB4 after LoadSuccess) before the network's
        // Finished reaches this window. Do not borrow the checked lease for an ended game: a failed attach on the
        // checked route is a teardown failure and quits the client. Present its reason and drain it as never attached.
        if let Some(reason) = ended_before_attach(&presenter) {
            if let Some(reason) = reason
                && app.front.screen != Screen::Closed
            {
                app.front.game_failure_notice(super::refusals::localize_text(&app.overlay.assets, &reason));
            }
            self.event(app, id, Event::PresenterFailed);
            return;
        }
        run.attach_attempted = true;
        let link = run.game_link.take().expect("one gameplay link");
        // The only native window was made by the realm's resumed() callback.
        let window = self.session.window().clone();
        let host = if let Some(checked) = run.checked.as_mut() {
            let lease = app.render_lease.as_ref().expect("checked route has one app device");
            checked.flow.begin_attach(&mut lease.borrow_mut()).map_err(str::to_string)
                .and_then(|borrow| GameLease::new(lease, borrow, checked_handoff::GameKey { window: window.id(), session: id, worker: run.key }))
                .and_then(|game| AttachedGame::attach_leased(presenter, config, link, window, self.proxy.clone(), id, game, Some(d2r_render::map_particles::castspawn::natural_entry_release)).map_err(|error| error.0))
        } else {
            presenter.attach(config, link, window, self.proxy.clone(), id).map_err(|error| error.0)
        };
        match host {
            Ok(mut host) => {
                host.place_cursor(app.input.cursor);
                let surface = if let Some(checked) = run.checked.as_mut() {
                    host.current_surface().ok_or("checked gameplay has no owned surface")
                        .and_then(|surface| checked.flow.presenter_attached(surface))
                } else { Ok(()) };
                if let Err(error) = surface {
                    host.request_stop(id);
                    run.presenter = Some(host);
                    self.fail_teardown(app, error.into());
                    return;
                }
                if let Some(timing) = run.timing.take() {
                    let timing = timing.attached(run.key.generation.witness_value(), id.witness_value());
                    host.set_entry_timing(id, timing);
                }
                if let Some(trace) = app.witness.as_mut() {
                    trace.mark(host.window(), Some(witness_game(id, run.key)), "presenter_attached", json!({}));
                }
                run.presenter = Some(host);
            }
            Err(error) => {
                if app.render_lease.is_some() || d2r_render::world_host::generated::plan_open() {
                    self.fail_teardown(app, error);
                } else {
                    if app.front.screen != Screen::Closed {
                        // a 0xB4 end before attachment arrives as the presenter's end reason
                        app.front.game_failure_notice(super::refusals::localize_text(&app.overlay.assets, &error));
                    }
                    self.event(app, id, Event::PresenterFailed);
                }
            }
        }
    }

    fn notices(&mut self, app: &mut App) {
        if let Some(run) = self.active.as_mut()
            && let (Some(checked), Some(host)) = (run.checked.as_mut(), run.presenter.as_mut())
        {
            for (released, fresh) in host.take_surface_replacements() {
                if let Err(error) = checked.flow.replace_game_surface(released, fresh) {
                    self.fail_teardown(app, error.into());
                    break;
                }
            }
        }
        let notices = self.active.as_mut().and_then(|run| Some(run.presenter.as_mut()?.take_notices())).unwrap_or_default();
        for notice in notices {
            let id = notice.generation;
            if !self.active.as_ref().is_some_and(|run| run.id == id) { continue; }
            match notice.event {
                RenderEvent::FirstWorldPresented => {
                    if app.witness.is_some() {
                        self.mark_presenter(app, "world_presented", json!({"world_ready": true, "present_returned": true}));
                    }
                    self.event(app, id, Event::FirstWorldPresented);
                }
                RenderEvent::StopRequested(RenderStop::SaveAndExit) => {
                    self.request_game_exit();
                    if app.witness.is_some() { self.mark_presenter(app, "save_exit", json!({})); }
                    self.event(app, id, Event::SaveAndExit);
                }
                RenderEvent::StopRequested(RenderStop::NativeClose) => {
                    self.request_game_exit();
                    let effects = self.session.close_window();
                    self.apply(app, effects);
                }
                RenderEvent::StopRequested(RenderStop::NetworkEnded(reason)) => {
                    self.active.as_mut().expect("active handoff").exit = GameExit::default();
                    if let Some(reason) = reason
                        && app.front.screen != Screen::Closed
                    {
                        // a 0xB4 end arrives encoded (`play::server_end_reason`, L3sess)
                        app.front.game_failure_notice(super::refusals::localize_text(&app.overlay.assets, &reason));
                    }
                    // End only after the network owner joins its task.
                    self.event(app, id, Event::PresenterFailed);
                }
                RenderEvent::StopRequested(RenderStop::RendererFailed(error)) => {
                    self.active.as_mut().expect("active handoff").exit = GameExit::default();
                    if app.front.screen != Screen::Closed {
                        app.front.game_failure_notice(error);
                    }
                    self.event(app, id, Event::PresenterFailed);
                }
                RenderEvent::Drained => {
                    if let Err(error) = self.checked_presenter_close(app) {
                        self.active.as_mut().expect("checked generation").presenter = None;
                        self.fail_teardown(app, error);
                        continue;
                    }
                    if app.witness.is_some() && !d2r_render::world_host::generated::plan_open() {
                        self.mark_presenter(app, "renderer_drained",
                            json!({"kind": "attached", "joined": true, "open_plan": false, "surface_released": true}));
                    }
                    let run = self.active.as_mut().expect("checked generation");
                    run.confirmed_preview_act = run.presenter.take().and_then(|host| host.confirmed_preview_act());
                    self.presenter_drained(app, id);
                }
                RenderEvent::DrainFailed(error) => {
                    self.active.as_mut().expect("checked generation").presenter = None;
                    self.fail_teardown(app, error);
                }
            }
        }
    }

    fn stage_closed(&mut self, app: &mut App) -> Result<(), String> {
        let run = self.active.as_mut().expect("active handoff");
        let Some(checked) = run.checked.as_mut() else { return Ok(()) };
        let lease = app.render_lease.as_ref().expect("checked route has one app device");
        let receipt = app.stage.take_live_close().map_err(|error| format!("{error:?}"))?;
        let released = checked.realm_surface.take().ok_or("missing released realm surface")?;
        checked.flow.stage_closed(&mut lease.borrow_mut(), released, &receipt).map_err(str::to_string)?;
        let game = witness_game(run.id, run.key);
        if let Some(trace) = app.witness.as_mut() {
            trace.certify_stage(self.window(), game, true);
        }
        Ok(())
    }

    fn accept_network(&mut self, receipt: NetworkReceipt<SessionId, NetworkOwner>) -> Result<(), String> {
        let run = self.active.as_mut().ok_or("network returned without an active game")?;
        let checked = run.checked.as_mut().ok_or("missing checked network handoff")?;
        game_lease::accept_network_close(&mut checked.flow, receipt).map_err(str::to_string)
    }

    fn network_closed(&mut self, app: &mut App, receipt: NetworkReceipt<SessionId, NetworkOwner>) {
        let (id, _) = receipt.key();
        match self.accept_network(receipt) {
            Ok(()) => self.event(app, id, Event::NetworkDrained),
            Err(error) => self.fail_teardown(app, error),
        }
    }

    fn network_notice(&mut self, app: &mut App, id: SessionId) -> Option<AttachedNetworkEvent<SessionId>> {
        let run = self.active.as_ref()?;
        if run.checked.is_none() {
            return self.network.poll(id);
        }
        let key = (self.window().id(), run.key);
        match self.checked_network.poll_checked(id, key)? {
            CheckedNetworkEvent::Started { id: started, owner, presenter, config } if started == id && owner == key => {
                Some(AttachedNetworkEvent::Started { id, presenter, config })
            }
            CheckedNetworkEvent::Finished { id: finished, owner, outcome, d2gs_logon_attempts, close }
                if finished == id && owner == key =>
            {
                let result = close.map_err(|reason| format!("network retirement {reason:?}: {outcome:?}"))
                    .and_then(|receipt| self.accept_network(receipt));
                match result {
                    Ok(()) => Some(AttachedNetworkEvent::Finished { id, outcome, d2gs_logon_attempts }),
                    Err(error) => { self.fail_teardown(app, error); None }
                }
            }
            _ => { self.fail_teardown(app, "checked network delivered a foreign owner notice".into()); None }
        }
    }

    fn checked_presenter_close(&mut self, app: &App) -> Result<(), String> {
        let run = self.active.as_mut().expect("checked generation");
        let Some(checked) = run.checked.as_mut() else { return Ok(()) };
        let host = run.presenter.as_mut().ok_or("missing checked presenter")?;
        let (receipt, released) = host.take_checked_close().ok_or("missing joined presenter receipt")?;
        let lease = app.render_lease.as_ref().expect("checked route has one app device");
        checked.flow.presenter_closed(&mut lease.borrow_mut(), released, &receipt).map_err(str::to_string)
    }

    fn mark_presenter(&self, app: &mut App, kind: &'static str, fields: Value) {
        if let (Some(trace), Some(run)) = (app.witness.as_mut(), self.active.as_ref())
            && let Some(host) = run.presenter.as_ref()
        {
            trace.mark(host.window(), Some(witness_game(run.id, run.key)), kind, fields);
        }
    }

    fn presenter_drained(&mut self, app: &mut App, id: SessionId) {
        self.active.as_mut().expect("active handoff").presenter_drained = true;
        self.event(app, id, Event::PresenterDrained);
    }

    fn fail_teardown(&mut self, app: &mut App, error: String) {
        // Do not report a successful render drain or enter a new realm stage after teardown failed.
        self.fatal.get_or_insert(error);
        let effects = self.session.close_window();
        self.apply(app, effects);
    }

    fn exit_if_fatal(&mut self, app: &mut App) {
        if self.fatal.is_some() && !self.network.is_active() && !self.checked_network.is_active() && self.active.as_ref().is_some_and(|run| run.stage_detached && run.presenter.is_none()) {
            // The first teardown error is the cause; a later one does not replace it.
            let fatal = self.fatal.take();
            if app.error.is_none() {
                app.error = fatal;
            }
            self.quit = true;
        }
    }

    fn event(&mut self, app: &mut App, id: SessionId, event: Event) {
        let effects = self.session.event(id, event);
        self.apply(app, effects);
    }

    fn apply(&mut self, app: &mut App, effects: Effects) {
        if let Some(run) = self.active.as_mut() {
            if effects.stop_network == Some(run.id) {
                if run.checked.is_some() {
                    self.checked_network.request_stop_checked(run.id, (self.session.window().id(), run.key));
                } else {
                    self.network.request_stop(run.id);
                }
            }
            if effects.release_presenter == Some(run.id) {
                run.start = None;
                if let Some(host) = run.presenter.as_mut() { host.request_stop(run.id); }
            }
        }
        match effects.complete {
            Some(Completion::Return { id, origin, connected }) => {
                let Some(mut run) = self.active.take().filter(|run| run.id == id) else {
                    app.error = Some("realm game completion generation mismatch".into());
                    return;
                };
                debug_assert!(matches!((origin, run.key.destination),
                    (Origin::Lobby, super::ReturnTo::Lobby) | (Origin::PrivatePlay, super::ReturnTo::CharacterSelect)));
                if let Some(mut checked) = run.checked.take() {
                    let request = checked.flow.take_realm_return_request();
                    if request != Some(checked_handoff::GameKey { window: self.window().id(), session: id, worker: run.key }) {
                        app.error = Some("checked realm return requires both exact drains".into());
                        self.quit = true;
                        return;
                    }
                    self.returning_flow = Some(checked.flow);
                }
                self.returning = Some((id, run.key, connected && run.exit.eligible()));
                if app.front.screen == Screen::Closed {
                    self.recover_closed(app);
                } else {
                    app.front.game_ended_with_preview_act(run.key.generation, connected, run.confirmed_preview_act);
                }
            }
            Some(Completion::Quit) => {
                let prompt = self.active.take().is_some_and(|run| run.exit.eligible())
                    || self.returning.take().is_some_and(|(_, _, prompt)| prompt);
                // Defer the star prompt until after the event loop, window, and worker
                // (including any local TCP/IP host) have completely closed.
                if prompt && self.fatal.is_none() {
                    app.record_game_completed();
                }
                self.quit = true;
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod game_exit_tests {
    use super::*;

    #[test]
    fn native_close_before_the_pending_eof_wake_does_not_count_as_leave() {
        for eof_first in [true, false] {
            let (publisher, presenter, _actions) = crate::presentation::channel();
            let mut exit = GameExit {
                mailbox: Arc::downgrade(&presenter.shared),
                ..Default::default()
            };
            let end = publisher.end_first();
            if !eof_first {
                exit.request_native_close(Phase::Playing);
                presenter.shared.close();
            }
            drop(end);
            assert!(presenter.shared.ended());
            assert!(presenter.shared.end_reason().is_none());
            if eof_first {
                exit.request_native_close(Phase::Playing);
            }
            exit.finish(&AttachedNetworkOutcome::Ended { sent_leave: true });
            assert_eq!(exit.eligible(), !eof_first);
        }
    }

    #[test]
    fn remote_disconnect_racing_save_and_exit_or_native_close_does_not_qualify() {
        for native_close in [false, true] {
            let (_publisher, presenter, _actions) = crate::presentation::channel();
            let mut exit = GameExit {
                mailbox: Arc::downgrade(&presenter.shared),
                ..Default::default()
            };
            if native_close {
                exit.request_native_close(Phase::Playing);
            } else {
                exit.request(Phase::Playing);
            }
            // The network loop hit EOF, 0xB0, or 0x06 before observing local close and wrote no Leave.
            exit.finish(&AttachedNetworkOutcome::Ended { sent_leave: false });
            assert!(!exit.eligible(), "native_close={native_close}");
        }
    }

    #[test]
    fn only_a_presented_game_with_a_clean_exit_qualifies() {
        for origin in [Origin::Lobby, Origin::PrivatePlay] {
            for close in [false, true] {
                let mut host = WindowSession::new(());
                let id = host.accept((), origin).unwrap().id;
                host.event(id, Event::LogonConfirmed);
                let mut loading = GameExit::default();
                loading.request(host.phase());
                loading.finish(&AttachedNetworkOutcome::Ended { sent_leave: true });
                assert!(!loading.eligible());

                host.event(id, Event::FirstWorldPresented);
                let mut exit = GameExit::default();
                exit.request(host.phase());
                let start = if close { host.close_window() } else { host.event(id, Event::SaveAndExit) };
                assert!(start.complete.is_none());
                assert!(!exit.eligible());
                assert!(host.event(id, Event::PresenterDrained).complete.is_none());
                exit.finish(&AttachedNetworkOutcome::Ended { sent_leave: true });
                let done = host.event(id, Event::NetworkDrained).complete;
                if close {
                    assert_eq!(done, Some(Completion::Quit));
                } else {
                    assert_eq!(done, Some(Completion::Return { id, origin, connected: true }));
                }
                assert!(exit.eligible());
            }
        }
    }

    #[test]
    fn launcher_close_disconnect_and_failed_shutdown_do_not_qualify() {
        let mut exit = GameExit::default();
        exit.request(Phase::Realm);
        exit.finish(&AttachedNetworkOutcome::Ended { sent_leave: true });
        assert!(!exit.eligible());
        for outcome in [
            AttachedNetworkOutcome::Ended { sent_leave: false },
            AttachedNetworkOutcome::Panicked,
            AttachedNetworkOutcome::CancelledAfterLogon,
        ] {
            let mut failed = GameExit::default();
            failed.request(Phase::Playing);
            failed.finish(&outcome);
            assert!(!failed.eligible());
        }
    }

    #[test]
    fn return_to_character_select_records_played_game_without_prompting_until_client_exit() {
        let mut client_exit = crate::star_prompt::ClientExitPrompt::default();
        assert!(!client_exit.played_game());

        // Returning to Character Select or Lobby from an in-game match only sets played_game.
        for origin in [Origin::PrivatePlay, Origin::Lobby] {
            let mut host = WindowSession::new(());
            let id = host.accept((), origin).unwrap().id;
            host.event(id, Event::LogonConfirmed);
            host.event(id, Event::FirstWorldPresented);

            let mut exit = GameExit::default();
            exit.request(host.phase());
            assert!(host.event(id, Event::SaveAndExit).complete.is_none());
            assert!(host.event(id, Event::PresenterDrained).complete.is_none());
            exit.finish(&AttachedNetworkOutcome::Ended { sent_leave: true });
            assert_eq!(
                host.event(id, Event::NetworkDrained).complete,
                Some(Completion::Return { id, origin, connected: true }),
            );
            assert!(exit.eligible());

            host.event(id, Event::RealmReady);
            assert_eq!(host.phase(), Phase::Realm);
            client_exit.record_game_completed();
            assert!(client_exit.played_game());
        }

        // Only after the full client exits is the prompt eligible, and only once persisted.
        let mut claimed = false;
        let mut asks = 0usize;
        client_exit.on_client_exit(
            true,
            || !std::mem::replace(&mut claimed, true),
            || {
                asks += 1;
                false
            },
            |_| panic!("refusal must not open browser"),
        );
        assert_eq!(asks, 1);

        let mut next_run = crate::star_prompt::ClientExitPrompt::default();
        next_run.record_game_completed();
        next_run.on_client_exit(
            true,
            || !std::mem::replace(&mut claimed, true),
            || panic!("persisted marker must suppress subsequent runs"),
            |_| panic!("unexpected browser"),
        );
    }

    #[test]
    fn closing_client_from_menus_without_playing_never_prompts() {
        let client_exit = crate::star_prompt::ClientExitPrompt::default();
        assert!(!client_exit.played_game());
        assert!(!client_exit.should_prompt_on_exit(true));
        client_exit.on_client_exit(
            true,
            || panic!("must not claim without a completed game"),
            || panic!("must not ask without a completed game"),
            |_| panic!("must not open browser without a completed game"),
        );
    }
}

fn draw_loading(app: &mut App, game: WitnessGame) {
    use d2r_ui::draw::DrawList;
    let Some(gfx) = app.gfx.as_mut() else { return };
    if !gfx.ready() {
        return;
    }
    // A previous resize can have discarded the swap chain. This last loading
    // image is optional and the realm surface is retired immediately afterwards.
    let (acquired, _) = crate::surface::acquire_named(&gfx.surface, &gfx.device);
    let frame = match acquired {
        wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
        _ => return,
    };
    let view = frame.texture.create_view(&Default::default());
    let mut list = DrawList::new();
    let w = frame.texture.width();
    let h = frame.texture.height();
    crate::loadscreen::reset_attachment();
    crate::loadscreen::cover(&mut app.overlay, &gfx.renderer, &mut list, [w, h], false, &gfx.device, gfx.renderer.device_epoch());
    let mut encoder = gfx.device.create_command_encoder(&Default::default());
    drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("realm handoff loading"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view, depth_slice: None, resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
        })],
        ..Default::default()
    }));
    gfx.renderer.encode(&gfx.device, &gfx.queue, &mut encoder, &view, &list, app.overlay.glyphs(), w, h);
    gfx.queue.submit([encoder.finish()]);
    crate::display::pre_present_notify(&gfx.window, gfx.window_state.has_focus());
    gfx.queue.present(frame);
    if let Some(trace) = app.witness.as_mut() {
        trace.mark(&gfx.window, Some(game), "loading_presented", json!({"present_returned": true}));
    }
}

#[cfg(test)]
mod finished_notice_tests {
    use super::*;
    use crate::realm_proof::TicketJoinError;
    use super::super::refusals::{GAME_SERVER_ENDED_NOTICE, TICKET_REFUSED_NOTICE};
    use std::io::{Error, ErrorKind};

    fn cx(tcpip: bool, quic: bool) -> FinishedContext {
        FinishedContext { tcpip, quic, expansion: true, requested_in_play: false, notice_set: false }
    }

    fn failed(phase: AttachedNetworkPhase, error: Error) -> AttachedNetworkOutcome {
        AttachedNetworkOutcome::Failed { phase, error }
    }

    #[test]
    fn quic_logon_failures_name_the_ticket_the_proof_or_keep_the_0xb4_text() {
        let logon = |error| finished_notice(&cx(false, true), failed(AttachedNetworkPhase::Logon, error));
        assert_eq!(logon(Error::new(ErrorKind::UnexpectedEof, TicketJoinError::Refused)).as_deref(), Some(TICKET_REFUSED_NOTICE));
        assert!(logon(Error::new(ErrorKind::InvalidInput, TicketJoinError::NeedsProof)).unwrap().contains("--no-realm-proof"));
        assert_eq!(logon(Error::new(ErrorKind::PermissionDenied, "identity refused")).as_deref(), Some("identity refused"));
        // the 0xB4 refusal and the mod rejection keep their texts
        let refused = Error::new(ErrorKind::ConnectionRefused, "D2GS refused the join with code 43 (x) while waiting for GameFlags");
        let expected = super::super::refusals::system_error(43, true, &refused.to_string());
        assert_eq!(logon(refused).as_deref(), Some(expected.as_str()));
        let mod_error = Error::new(ErrorKind::ConnectionRefused, "Required server mods missing or outdated: a");
        assert_eq!(logon(mod_error).as_deref(), Some("Required server mods missing or outdated: a"));
        assert_eq!(
            logon(Error::new(ErrorKind::TimedOut, "timed out")).as_deref(),
            Some("Failed to join game: connection timed out")
        );
        assert_eq!(
            logon(Error::new(ErrorKind::ConnectionAborted, "QUIC connection: timed out")).as_deref(),
            Some("Failed to join game: connection timed out")
        );
        assert_eq!(
            logon(Error::new(ErrorKind::ConnectionRefused, "connection refused")).as_deref(),
            Some("Failed to join game: connection refused")
        );
        assert_eq!(
            logon(Error::new(ErrorKind::UnexpectedEof, "eof")).as_deref(),
            Some("Failed to join game: connection closed by game server")
        );
        assert_eq!(
            logon(Error::new(
                ErrorKind::PermissionDenied,
                "QUIC connection: the cryptographic handshake failed: error 42: invalid peer certificate: ApplicationVerificationFailure",
            ))
            .as_deref(),
            Some("Failed to join game: TLS certificate verification failed")
        );
        assert_eq!(
            logon(Error::new(ErrorKind::InvalidData, "TLS certificate verification failed")).as_deref(),
            Some("Failed to join game: TLS certificate verification failed")
        );
        assert_eq!(
            logon(Error::new(ErrorKind::Other, "SPKI fingerprint mismatch")).as_deref(),
            Some("Failed to join game: TLS certificate verification failed")
        );
        assert_eq!(
            logon(Error::new(ErrorKind::Other, "TLS 1.3 client init failed")).as_deref(),
            Some("Failed to join game: TLS handshake failed")
        );
        assert_eq!(
            logon(Error::new(ErrorKind::NotConnected, "no QUIC target")).as_deref(),
            Some("Failed to join game: could not reach game server")
        );
        assert_eq!(
            logon(Error::new(ErrorKind::InvalidData, "invalid D2RX profile")).as_deref(),
            Some("Failed to join game: incompatible or invalid server response")
        );
        assert_eq!(
            finished_notice(
                &cx(false, false),
                failed(AttachedNetworkPhase::Logon, Error::new(ErrorKind::PermissionDenied, crate::ruleset::ROTW_UNAVAILABLE))
            )
            .as_deref(),
            Some(crate::ruleset::ROTW_UNAVAILABLE)
        );
    }

    #[test]
    fn tcpip_and_non_quic_realm_logon_failures_never_take_the_quic_notices() {
        let ticket = || Error::new(ErrorKind::UnexpectedEof, TicketJoinError::Refused);
        assert_eq!(finished_notice(&cx(true, true), failed(AttachedNetworkPhase::Logon, ticket())), None);
        let non_quic_ticket = finished_notice(&cx(false, false), failed(AttachedNetworkPhase::Logon, ticket()));
        assert_ne!(non_quic_ticket.as_deref(), Some(TICKET_REFUSED_NOTICE));
        assert_eq!(
            non_quic_ticket.as_deref(),
            Some("Failed to join game: connection closed by game server")
        );
        let proof = || Error::new(ErrorKind::PermissionDenied, "refused");
        assert_eq!(finished_notice(&cx(true, false), failed(AttachedNetworkPhase::Logon, proof())), None);
        let non_quic_proof = finished_notice(&cx(false, false), failed(AttachedNetworkPhase::Logon, proof()));
        assert_ne!(non_quic_proof.as_deref(), Some("refused"));
        assert_eq!(
            non_quic_proof.as_deref(),
            Some("Failed to join game: connection rejected by game server")
        );
    }

    #[test]
    fn an_unasked_realm_quic_end_shows_the_d8_notice() {
        let ended = || AttachedNetworkOutcome::Ended { sent_leave: false };
        assert_eq!(finished_notice(&cx(false, true), ended()).as_deref(), Some(GAME_SERVER_ENDED_NOTICE));
        for kind in [ErrorKind::UnexpectedEof, ErrorKind::ConnectionReset, ErrorKind::ConnectionAborted, ErrorKind::BrokenPipe, ErrorKind::TimedOut] {
            let lost = failed(AttachedNetworkPhase::Session, Error::new(kind, "quinn: connection lost"));
            assert_eq!(finished_notice(&cx(false, true), lost).as_deref(), Some(GAME_SERVER_ENDED_NOTICE), "{kind:?}");
        }
        // a protocol fault keeps its own text
        let fault = failed(AttachedNetworkPhase::Session, Error::new(ErrorKind::InvalidData, "bad frame"));
        assert_eq!(finished_notice(&cx(false, true), fault).as_deref(), Some("bad frame"));
    }

    #[test]
    fn a_player_exit_or_an_earlier_notice_suppresses_the_d8_notice() {
        let lost = || failed(AttachedNetworkPhase::Session, Error::new(ErrorKind::ConnectionReset, "reset"));
        let ended = || AttachedNetworkOutcome::Ended { sent_leave: false };
        let requested = FinishedContext { requested_in_play: true, ..cx(false, true) };
        let noticed = FinishedContext { notice_set: true, ..cx(false, true) };
        for suppressed in [&requested, &noticed] {
            assert_eq!(finished_notice(suppressed, ended()), None);
            assert_eq!(finished_notice(suppressed, lost()), None);
        }
        // Save and Exit wrote Leave
        assert_eq!(finished_notice(&cx(false, true), AttachedNetworkOutcome::Ended { sent_leave: true }), None);
    }

    #[test]
    fn tcpip_and_non_quic_games_never_take_the_d8_notice() {
        let lost = || failed(AttachedNetworkPhase::Session, Error::new(ErrorKind::ConnectionReset, "reset"));
        let ended = || AttachedNetworkOutcome::Ended { sent_leave: false };
        for (tcpip, quic) in [(true, true), (true, false), (false, false)] {
            assert_eq!(finished_notice(&cx(tcpip, quic), ended()), None, "tcpip={tcpip} quic={quic}");
            assert_eq!(finished_notice(&cx(tcpip, quic), lost()).as_deref(), Some("reset"), "tcpip={tcpip} quic={quic}");
        }
    }

    #[test]
    fn a_d8_end_still_drains_and_returns_to_the_lobby_or_character_select() {
        for origin in [Origin::Lobby, Origin::PrivatePlay] {
            let mut host = WindowSession::new(());
            let id = host.accept((), origin).unwrap().id;
            host.event(id, Event::LogonConfirmed);
            host.event(id, Event::FirstWorldPresented);
            let mut exit = GameExit::default();
            let outcome = AttachedNetworkOutcome::Ended { sent_leave: false };
            exit.finish(&outcome);
            assert!(finished_notice(&cx(false, true), outcome).is_some());
            // the server ended the game: the presenter fails, then the network drains
            assert!(host.event(id, Event::PresenterFailed).complete.is_none());
            assert!(host.event(id, Event::NetworkDrained).complete.is_none());
            let done = host.event(id, Event::PresenterDrained).complete;
            assert!(matches!(done, Some(Completion::Return { origin: returned, .. }) if returned == origin), "{done:?}");
        }
    }
}

#[cfg(test)]
mod logon_failure_return_tests {
    use super::*;
    use super::super::device_lease::{AppDevice, CertifiedClose, Owner};
    use super::super::worker::ReturnedGame;
    use super::super::{Cmd, Frontend, GameGeneration, Reply, ReturnTo};
    use d2_bnet::session::GameTicket;
    use d2r_ui::frontend::CharacterRow;
    use d2r_ui::frontend::character_select::SelectEvent;
    use std::io::{Error, ErrorKind};
    use std::time::Duration;

    struct StageReceipt {
        owner: Owner<SessionId>,
        device: Arc<()>,
        immutable: Arc<()>,
    }

    impl CertifiedClose<(), (), SessionId> for StageReceipt {
        fn retired_owner(&self) -> Owner<SessionId> {
            self.owner
        }

        fn device(&self) -> &Arc<()> {
            &self.device
        }

        fn immutable(&self) -> &Arc<()> {
            &self.immutable
        }
    }

    impl checked_handoff::StageClose<(), (), SessionId> for StageReceipt {
        fn was_live_stage(&self) -> bool {
            true
        }
    }

    struct NetworkCloseReceipt(NetworkReceipt<SessionId, (u8, GameKey)>);

    impl checked_handoff::NetworkClose<u8, SessionId, GameKey> for NetworkCloseReceipt {
        fn game_key(&self) -> checked_handoff::GameKey<u8, SessionId, GameKey> {
            let (session, (window, worker)) = self.0.key();
            checked_handoff::GameKey { window, session, worker }
        }
    }

    fn hero_row(max_difficulty: u8) -> (CharacterRow, u8) {
        (
            CharacterRow {
                name: "Hero".into(),
                class: 1,
                level: 1,
                hardcore: false,
                dead: false,
                expansion: true,
                ladder: false,
                title: None,
            },
            max_difficulty,
        )
    }

    fn poll_logon_failure(
        network: &mut AttachedNetwork<SessionId, (u8, GameKey)>,
        id: SessionId,
        owner: (u8, GameKey),
    ) -> (AttachedNetworkOutcome, NetworkReceipt<SessionId, (u8, GameKey)>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "checked network worker did not retire");
            match network.poll_checked(id, owner) {
                None => std::thread::park_timeout(Duration::from_millis(2)),
                Some(CheckedNetworkEvent::Started { .. }) => panic!("logon failure must not emit Started"),
                Some(CheckedNetworkEvent::Finished {
                    id: got_id,
                    owner: got_owner,
                    outcome,
                    d2gs_logon_attempts,
                    close,
                }) => {
                    assert_eq!((got_id, got_owner), (id, owner));
                    assert_eq!(d2gs_logon_attempts, Some(1));
                    let receipt = close.expect("realm logon failure must return a verified receipt");
                    assert!(!network.is_active());
                    return (outcome, receipt);
                }
            }
        }
    }

    #[test]
    fn online_lobby_logon_timeout_and_refused_return_to_lobby_with_notice() {
        let mut window_session = WindowSession::new(());
        let mut network = AttachedNetwork::<SessionId, (u8, GameKey)>::default();
        let (device, immutable) = (Arc::new(()), Arc::new(()));
        let mut lease: AppDevice<(), (), SessionId> = AppDevice::new(device.clone(), immutable.clone());
        let mut front = Frontend::default();
        let rows = vec![hero_row(0)];
        front.reply(Reply::Characters(rows.clone()));
        front.on_select(SelectEvent::Lobby(0));
        front.reply(Reply::CharacterChosen);
        front.outbox.clear();
        assert_eq!(front.screen, Screen::Lobby);

        let mut step = 0u64;
        for (error_kind, detail, expected_notice) in [
            (
                ErrorKind::TimedOut,
                "QUIC connect to [2001:db8::1]:4000 timed out",
                "Failed to join game: connection timed out",
            ),
            (
                ErrorKind::ConnectionRefused,
                "connection refused",
                "Failed to join game: connection refused",
            ),
        ] {
            for stage_first in [true, false] {
                step += 1;
                front.notice = None;
                let generation = GameGeneration::fixture(step);
                front.reply(Reply::Joined(JoinedGame {
                    generation,
                    destination: ReturnTo::Lobby,
                    ticket: GameTicket {
                        address: std::net::Ipv4Addr::LOCALHOST,
                        port: 4000,
                        game_hash: 1,
                        game_token: 2,
                        game_name: format!("lobby-test-{step}"),
                        character: Some(("Hero".into(), 1)),
                    },
                    timing: None,
                    direct_named_join: false,
                }));
                assert_eq!(front.screen, Screen::InGame);
                let joined = front.joined.take().expect("joined game");
                let key = GameKey::of(&joined);
                let session_id = window_session.accept(joined.ticket, Origin::Lobby).expect("accept").id;
                let realm_owner = lease.realm().unwrap().owner;
                let surface = SurfaceKey { window: 1u8, owner: realm_owner, epoch: step };
                let checked_key = checked_handoff::GameKey { window: 1u8, session: session_id, worker: key };
                let mut flow = Handoff::start(&mut lease, checked_key, surface).expect("handoff start");
                let released_surface = SurfaceOwner::new((), surface).release();
                let stage_receipt = StageReceipt {
                    owner: realm_owner,
                    device: device.clone(),
                    immutable: immutable.clone(),
                };

                let caller = std::thread::current();
                network
                    .start_checked_realm_logon_failure(
                        session_id,
                        (1u8, key),
                        Error::new(error_kind, detail),
                        move || caller.unpark(),
                    )
                    .expect("start checked realm logon failure");
                let (outcome, net_receipt) = poll_logon_failure(&mut network, session_id, (1u8, key));

                if stage_first {
                    flow.stage_closed(&mut lease, released_surface, &stage_receipt).unwrap();
                    assert!(!flow.poll_never_attached(&mut lease).unwrap());
                    flow.network_closed(&NetworkCloseReceipt(net_receipt)).unwrap();
                    let notice = finished_notice(
                        &FinishedContext {
                            tcpip: false,
                            quic: true,
                            expansion: true,
                            requested_in_play: false,
                            notice_set: front.notice.is_some(),
                        },
                        outcome,
                    );
                    if let Some(msg) = notice {
                        front.notice = Some(crate::realm_ui::Modal::message(msg));
                    }
                    assert!(window_session.event(session_id, Event::NetworkDrained).complete.is_none());
                    assert_eq!(window_session.phase(), Phase::Draining);
                    assert!(flow.poll_never_attached(&mut lease).unwrap());
                } else {
                    flow.network_closed(&NetworkCloseReceipt(net_receipt)).unwrap();
                    let notice = finished_notice(
                        &FinishedContext {
                            tcpip: false,
                            quic: true,
                            expansion: true,
                            requested_in_play: false,
                            notice_set: front.notice.is_some(),
                        },
                        outcome,
                    );
                    if let Some(msg) = notice {
                        front.notice = Some(crate::realm_ui::Modal::message(msg));
                    }
                    assert!(window_session.event(session_id, Event::NetworkDrained).complete.is_none());
                    assert_eq!(window_session.phase(), Phase::Draining);
                    flow.stage_closed(&mut lease, released_surface, &stage_receipt).unwrap();
                    assert!(flow.poll_never_attached(&mut lease).unwrap());
                }

                let done = window_session.event(session_id, Event::PresenterDrained).complete;
                assert_eq!(
                    done,
                    Some(Completion::Return { id: session_id, origin: Origin::Lobby, connected: false })
                );
                assert_eq!(flow.take_realm_return_request(), Some(checked_key));

                front.game_ended_with_preview_act(key.generation, false, None);
                assert_eq!(front.screen, Screen::Lobby);
                assert_eq!(front.notice.as_ref().map(|m| m.prompt.as_str()), Some(expected_notice));
                assert!(front.join_wait.is_none());
                assert!(matches!(
                    front.outbox.as_slice(),
                    [Cmd::GameEnded { generation: got, confirmed_act: None }] if *got == key.generation
                ));
                front.outbox.clear();

                front.reply(Reply::GameReturned(ReturnedGame::fixture(
                    key.generation,
                    ReturnTo::Lobby,
                    Vec::new(),
                    rows.clone(),
                )));
                let committed = front.finish_worker_batch().expect("committed lobby return");
                let reopened = flow.return_to_realm(&mut lease, &committed).expect("reopen realm");
                assert_eq!(reopened.owner, Owner::Realm(step + 1));
                window_session.event(session_id, Event::RealmReady);

                assert_eq!(window_session.phase(), Phase::Realm);
                assert!(!front.busy);
                assert!(front.outbox.iter().any(|cmd| matches!(cmd, Cmd::ListGames)));
                front.outbox.clear();
            }
        }
    }

    #[test]
    fn online_play_private_logon_failure_returns_to_char_select_with_notice() {
        let mut window_session = WindowSession::new(());
        let mut network = AttachedNetwork::<SessionId, (u8, GameKey)>::default();
        let (device, immutable) = (Arc::new(()), Arc::new(()));
        let mut lease: AppDevice<(), (), SessionId> = AppDevice::new(device.clone(), immutable.clone());
        let mut front = Frontend::default();
        front.realm_zones = super::super::realm_zones::State::new(false);
        let rows = vec![hero_row(2)];
        front.reply(Reply::Characters(rows.clone()));
        assert_eq!(front.screen, Screen::Select);

        for (index, stage_first) in [true, false].into_iter().enumerate() {
            let step = (index + 1) as u64;
            front.notice = None;
            front.on_select(SelectEvent::Play(0));
            front.resolve_play_difficulty(Some(0));
            assert!(matches!(front.outbox.as_slice(), [Cmd::PlayPrivate { .. }]));
            front.outbox.clear();

            let generation = GameGeneration::fixture(step);
            front.reply(Reply::Joined(JoinedGame {
                generation,
                destination: ReturnTo::CharacterSelect,
                ticket: GameTicket {
                    address: std::net::Ipv4Addr::LOCALHOST,
                    port: 4000,
                    game_hash: 1,
                    game_token: 2,
                    game_name: format!("private-test-{step}"),
                    character: Some(("Hero".into(), 1)),
                },
                timing: None,
                direct_named_join: false,
            }));
            assert_eq!(front.screen, Screen::InGame);
            let joined = front.joined.take().expect("joined game");
            let key = GameKey::of(&joined);
            let session_id = window_session.accept(joined.ticket, Origin::PrivatePlay).expect("accept").id;
            let realm_owner = lease.realm().unwrap().owner;
            let surface = SurfaceKey { window: 1u8, owner: realm_owner, epoch: step };
            let checked_key = checked_handoff::GameKey { window: 1u8, session: session_id, worker: key };
            let mut flow = Handoff::start(&mut lease, checked_key, surface).expect("handoff start");
            let released_surface = SurfaceOwner::new((), surface).release();
            let stage_receipt = StageReceipt {
                owner: realm_owner,
                device: device.clone(),
                immutable: immutable.clone(),
            };

            let caller = std::thread::current();
            network
                .start_checked_realm_logon_failure(
                    session_id,
                    (1u8, key),
                    Error::new(ErrorKind::TimedOut, "QUIC connect to [2001:db8::1]:4000 timed out"),
                    move || caller.unpark(),
                )
                .expect("start checked realm logon failure");
            let (outcome, net_receipt) = poll_logon_failure(&mut network, session_id, (1u8, key));

            if stage_first {
                flow.stage_closed(&mut lease, released_surface, &stage_receipt).unwrap();
                assert!(!flow.poll_never_attached(&mut lease).unwrap());
                flow.network_closed(&NetworkCloseReceipt(net_receipt)).unwrap();
                let notice = finished_notice(
                    &FinishedContext {
                        tcpip: false,
                        quic: true,
                        expansion: true,
                        requested_in_play: false,
                        notice_set: front.notice.is_some(),
                    },
                    outcome,
                );
                if let Some(msg) = notice {
                    front.notice = Some(crate::realm_ui::Modal::message(msg));
                }
                assert!(window_session.event(session_id, Event::NetworkDrained).complete.is_none());
                assert!(flow.poll_never_attached(&mut lease).unwrap());
            } else {
                flow.network_closed(&NetworkCloseReceipt(net_receipt)).unwrap();
                let notice = finished_notice(
                    &FinishedContext {
                        tcpip: false,
                        quic: true,
                        expansion: true,
                        requested_in_play: false,
                        notice_set: front.notice.is_some(),
                    },
                    outcome,
                );
                if let Some(msg) = notice {
                    front.notice = Some(crate::realm_ui::Modal::message(msg));
                }
                assert!(window_session.event(session_id, Event::NetworkDrained).complete.is_none());
                flow.stage_closed(&mut lease, released_surface, &stage_receipt).unwrap();
                assert!(flow.poll_never_attached(&mut lease).unwrap());
            }

            let done = window_session.event(session_id, Event::PresenterDrained).complete;
            assert_eq!(
                done,
                Some(Completion::Return { id: session_id, origin: Origin::PrivatePlay, connected: false })
            );
            assert_eq!(flow.take_realm_return_request(), Some(checked_key));

            front.game_ended_with_preview_act(key.generation, false, None);
            assert_eq!(front.screen, Screen::Select);
            assert_eq!(
                front.notice.as_ref().map(|m| m.prompt.as_str()),
                Some("Failed to join game: connection timed out")
            );
            assert!(front.join_wait.is_none());
            assert!(matches!(
                front.outbox.as_slice(),
                [Cmd::GameEnded { generation: got, confirmed_act: None }] if *got == key.generation
            ));
            front.outbox.clear();

            front.reply(Reply::GameReturned(ReturnedGame::fixture(
                key.generation,
                ReturnTo::CharacterSelect,
                Vec::new(),
                rows.clone(),
            )));
            let committed = front.finish_worker_batch().expect("committed private play return");
            assert!(front.private_play.is_none());
            assert!(!front.busy);
            let reopened = flow.return_to_realm(&mut lease, &committed).expect("reopen realm");
            assert_eq!(reopened.owner, Owner::Realm(step + 1));
            window_session.event(session_id, Event::RealmReady);
            assert_eq!(window_session.phase(), Phase::Realm);
        }
    }
}
