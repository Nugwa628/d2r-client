//! D2GS entry for the realm window's attached gameplay path.

mod job;
#[cfg(all(test, windows))]
mod admission_tests;
#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/play/attached_network/_hook_attached_network.rs"));
#[cfg(all(test, windows))]
mod refusal_tests;
#[cfg(test)]
mod realm_tests;
#[cfg(test)]
pub(crate) mod headless;

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use d2_bnet::session::GameTicket;
use d2_gs::d2gs::{GameLogon, Session};
use d2_gs::d2r::Profile;
use d2_transport::TransportPolicy;
use winit::event_loop::EventLoopProxy;

use crate::diag::{self, Category, Level};
use crate::open_game::{NativeAdmission, OpenGame};
use crate::presentation::{Config, Presenter, Wake};
use crate::realm_proof::QuicTarget;
use crate::world::{ClientWorld, SessionMode};

use super::PlayNetwork;
use job::{Control, Notice, Slot, StartError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachedNetworkPhase {
    Logon,
    Prepare,
    Session,
    CancelLeave,
}

#[derive(Debug)]
pub(crate) enum AttachedNetworkOutcome {
    CancelledBeforeLogon,
    FaultBeforeD2gs,
    CancelledAfterLogon,
    /// The session loop returned cleanly; `sent_leave` distinguishes a local
    /// Leave write from a remote server end (`0x06`, `0xB0`, `0xB4`, or EOF).
    Ended { sent_leave: bool },
    Failed { phase: AttachedNetworkPhase, error: io::Error },
    Panicked,
}

pub(crate) enum AttachedNetworkEvent<G> {
    Started { id: G, presenter: Presenter, config: Config },
    Finished { id: G, outcome: AttachedNetworkOutcome, d2gs_logon_attempts: Option<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetworkCloseKind {
    NeverSpawned,
    JoinedBeforeStartup,
    JoinedAfterStartup,
}

/// Move-only authority for this slot's accepted session and outer return key.
#[derive(Debug)]
pub(crate) struct NetworkReceipt<G, K> {
    id: G,
    owner: K,
    kind: NetworkCloseKind,
}

impl<G: Copy, K: Copy> NetworkReceipt<G, K> {
    pub(crate) fn key(&self) -> (G, K) { (self.id, self.owner) }
    pub(crate) fn kind(&self) -> NetworkCloseKind { self.kind }
}

#[derive(Debug)]
pub(crate) enum NetworkUnverified {
    /// Connection was attempted, but the logon/cleanup boundary was not confirmed.
    Logon,
    /// A preparation failure and a separate failure writing Leave.
    PrepareLeave(io::Error),
    /// Leave failed. The original error is in the outcome.
    Leave,
    /// Gameplay returned an error. The original error is in the outcome.
    Session,
    /// The thread joined after unwinding, with no checked cleanup result.
    Panicked,
}

#[derive(Debug)]
pub(crate) enum CheckedNetworkStartError<G, K> {
    Rejected(io::Error),
    NoWorker { error: io::Error, receipt: NetworkReceipt<G, K> },
}

pub(crate) enum CheckedNetworkEvent<G, K> {
    Started { id: G, owner: K, presenter: Presenter, config: Config },
    Finished {
        id: G,
        owner: K,
        outcome: AttachedNetworkOutcome,
        d2gs_logon_attempts: Option<u8>,
        close: Result<NetworkReceipt<G, K>, NetworkUnverified>,
    },
}

enum Cleanup {
    Complete,
    Unverified(NetworkUnverified),
}

struct WorkerReport {
    attempts: u8,
    startup_sent: bool,
    cleanup: Cleanup,
}

pub(crate) struct AttachedNetwork<G, K = ()> {
    slot: Slot<G, (Presenter, Config), (AttachedNetworkOutcome, WorkerReport)>,
    binding: Option<(G, K)>,
    startup_seen: bool,
    poisoned: bool,
}

impl<G, K> Default for AttachedNetwork<G, K> {
    fn default() -> Self {
        Self { slot: Slot::default(), binding: None, startup_seen: false, poisoned: false }
    }
}

impl<G: Copy + Ord> AttachedNetwork<G> {
    /// `quic` is the realm join's QUIC target beside the unchanged `GameTicket`; `None` joins over TCP.
    pub(crate) fn start(&mut self, id: G, ticket: GameTicket, quic: Option<QuicTarget>, edition: Option<u8>, proxy: EventLoopProxy<Wake>, witness_fault: bool) -> io::Result<()> {
        self.spawn(id, ticket, quic, edition, proxy, witness_fault).map_err(|error| match error {
            StartError::Rejected(error) | StartError::NoWorker { error, .. } => error,
        })
    }

    pub(crate) fn request_stop(&self, id: G) -> bool {
        self.binding.is_none() && self.slot.request_stop(id)
    }

    pub(crate) fn poll(&mut self, id: G) -> Option<AttachedNetworkEvent<G>> {
        if self.binding.is_some() { return None; }
        Some(match self.slot.poll(id)? {
            Notice::Started { id, startup: (presenter, config) } => AttachedNetworkEvent::Started { id, presenter, config },
            Notice::Finished(joined) => {
                let (id, result) = joined.into_result();
                let (outcome, d2gs_logon_attempts) = match result {
                    Ok((outcome, report)) => (outcome, Some(report.attempts)),
                    Err(_) => {
                        diag::emit_stderr(Category::Net, Level::Error, "D2GS attached network worker panicked");
                        if diag::net_log::is_enabled() {
                            diag::net_log::write_line(format!("{} NET attached_worker panicked", diag::utc_iso_now()));
                        }
                        (AttachedNetworkOutcome::Panicked, None)
                    }
                };
                AttachedNetworkEvent::Finished { id, outcome, d2gs_logon_attempts }
            }
        })
    }
}

impl<G: Copy + Ord, K: Copy + Eq> AttachedNetwork<G, K> {
    pub(crate) fn start_checked(&mut self, id: G, owner: K, ticket: GameTicket, quic: Option<QuicTarget>, edition: Option<u8>, proxy: EventLoopProxy<Wake>, witness_fault: bool)
        -> Result<(), CheckedNetworkStartError<G, K>> {
        match self.spawn(id, ticket, quic, edition, proxy, witness_fault) {
            Ok(()) => {
                self.binding = Some((id, owner));
                self.startup_seen = false;
                Ok(())
            }
            Err(StartError::Rejected(error)) => Err(CheckedNetworkStartError::Rejected(error)),
            Err(StartError::NoWorker { id, error }) => Err(CheckedNetworkStartError::NoWorker {
                error,
                receipt: NetworkReceipt { id, owner, kind: NetworkCloseKind::NeverSpawned },
            }),
        }
    }

    pub(crate) fn request_stop_checked(&self, id: G, owner: K) -> bool {
        self.binding == Some((id, owner)) && self.slot.request_stop(id)
    }

    /// Check after consuming startup and before beginning presenter attachment.
    pub(crate) fn is_live_checked(&self, id: G, owner: K) -> bool {
        self.binding == Some((id, owner)) && self.startup_seen && self.slot.is_live(id)
    }

    pub(crate) fn poll_checked(&mut self, id: G, owner: K) -> Option<CheckedNetworkEvent<G, K>> {
        let (_, owner) = self.binding.filter(|binding| *binding == (id, owner))?;
        Some(match self.slot.poll(id)? {
            Notice::Started { id, startup: (presenter, config) } => {
                self.startup_seen = true;
                CheckedNetworkEvent::Started { id, owner, presenter, config }
            }
            Notice::Finished(joined) => {
                let (id, result) = joined.into_result();
                self.binding = None;
                self.startup_seen = false;
                let (outcome, d2gs_logon_attempts, close) = match result {
                    Ok((outcome, report)) => {
                        let close = match report.cleanup {
                            Cleanup::Complete => Ok(NetworkReceipt {
                                id, owner,
                                kind: if report.startup_sent { NetworkCloseKind::JoinedAfterStartup }
                                      else { NetworkCloseKind::JoinedBeforeStartup },
                            }),
                            Cleanup::Unverified(reason) => Err(reason),
                        };
                        (outcome, Some(report.attempts), close)
                    }
                    Err(_) => {
                        diag::emit_stderr(Category::Net, Level::Error, "D2GS attached network worker panicked");
                        if diag::net_log::is_enabled() {
                            diag::net_log::write_line(format!("{} NET attached_worker panicked", diag::utc_iso_now()));
                        }
                        (AttachedNetworkOutcome::Panicked, None, Err(NetworkUnverified::Panicked))
                    }
                };
                self.poisoned = close.is_err();
                if self.poisoned {
                    diag::emit_stderr(
                        Category::Net,
                        Level::Warn,
                        "D2GS attached network slot poisoned (cleanup unverified)",
                    );
                    if diag::net_log::is_enabled() {
                        diag::net_log::write_line(format!(
                            "{} NET attached_slot poisoned cleanup_err={:?}",
                            diag::utc_iso_now(),
                            close.as_ref().err()
                        ));
                    }
                }
                CheckedNetworkEvent::Finished { id, owner, outcome, d2gs_logon_attempts, close }
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn start_checked_realm_logon_failure(
        &mut self,
        id: G,
        owner: K,
        error: io::Error,
        wake: impl Fn() + Send + 'static,
    ) -> Result<(), CheckedNetworkStartError<G, K>> {
        if self.poisoned {
            return Err(CheckedNetworkStartError::Rejected(io::Error::other(
                "attached network cleanup was not verified",
            )));
        }
        match self.slot.start(id, error, wake, move |error, _control| {
            let mut report = WorkerReport {
                attempts: 1,
                startup_sent: false,
                cleanup: Cleanup::Unverified(NetworkUnverified::Logon),
            };
            report.cleanup = logon_failed(&LogonRoute::NativeRealm, None, &error);
            (
                AttachedNetworkOutcome::Failed {
                    phase: AttachedNetworkPhase::Logon,
                    error,
                },
                report,
            )
        }) {
            Ok(()) => {
                self.binding = Some((id, owner));
                self.startup_seen = false;
                Ok(())
            }
            Err(StartError::Rejected(error)) => Err(CheckedNetworkStartError::Rejected(error)),
            Err(StartError::NoWorker { id, error }) => Err(CheckedNetworkStartError::NoWorker {
                error,
                receipt: NetworkReceipt { id, owner, kind: NetworkCloseKind::NeverSpawned },
            }),
        }
    }
}

impl<G: Copy + Ord, K> AttachedNetwork<G, K> {
    pub(crate) fn is_active(&self) -> bool { self.slot.is_active() }

    fn spawn(&mut self, id: G, ticket: GameTicket, quic: Option<QuicTarget>, edition: Option<u8>, proxy: EventLoopProxy<Wake>, witness_fault: bool) -> Result<(), StartError<G>> {
        if self.poisoned {
            diag::emit_stderr(
                Category::Net,
                Level::Warn,
                "D2GS join rejected: attached network slot poisoned",
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET join_rejected reason=slot_poisoned",
                    diag::utc_iso_now()
                ));
            }
            return Err(StartError::Rejected(io::Error::other("attached network cleanup was not verified")));
        }
        self.slot.start(id, (ticket, quic, edition), move || { let _ = proxy.send_event(Wake); }, move |(ticket, quic, edition), control| {
            let mut report = WorkerReport { attempts: 0, startup_sent: false, cleanup: Cleanup::Complete };
            let outcome = run_attached(ticket, quic, edition, control, witness_fault, &mut report);
            (outcome, report)
        })
    }
}

/// Save errors belong to the open game's sink. Preserve both the original preparation
/// error and any separate Leave write failure for the checked network owner.
fn before_play_outcome(prepare: Option<io::Error>, leave: io::Result<()>, cleanup: &mut Cleanup) -> AttachedNetworkOutcome {
    if let Some(error) = prepare {
        *cleanup = match leave {
            Ok(()) => Cleanup::Complete,
            Err(leave) => {
                diag::emit_stderr(
                    Category::Net,
                    Level::Warn,
                    &format!("D2GS early leave write failed after prepare error: kind={:?} err={leave}", leave.kind()),
                );
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} NET early_leave_failed phase=prepare kind={:?} err={leave}",
                        diag::utc_iso_now(),
                        leave.kind()
                    ));
                }
                Cleanup::Unverified(NetworkUnverified::PrepareLeave(leave))
            }
        };
        return AttachedNetworkOutcome::Failed { phase: AttachedNetworkPhase::Prepare, error };
    }
    match leave {
        Ok(()) => {
            *cleanup = Cleanup::Complete;
            AttachedNetworkOutcome::CancelledAfterLogon
        }
        Err(error) => {
            diag::emit_stderr(
                Category::Net,
                Level::Warn,
                &format!("D2GS cancel leave write failed: kind={:?} err={error}", error.kind()),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET early_leave_failed phase=cancel kind={:?} err={error}",
                    diag::utc_iso_now(),
                    error.kind()
                ));
            }
            *cleanup = Cleanup::Unverified(NetworkUnverified::Leave);
            AttachedNetworkOutcome::Failed { phase: AttachedNetworkPhase::CancelLeave, error }
        }
    }
}

fn route_label(route: &LogonRoute<'_>) -> &'static str {
    match route {
        LogonRoute::Realm => "realm",
        LogonRoute::NativeRealm => "native_realm",
        LogonRoute::ClassicOpen(_) => "classic_open",
        LogonRoute::NativeOpen(_) => "native_open",
    }
}

fn classify_logon_error(error: &io::Error) -> &'static str {
    if crate::wire::mod_protocol::is_mod_reject_error(error) {
        return "mod_refused";
    }
    match error.kind() {
        io::ErrorKind::TimedOut => "timeout",
        io::ErrorKind::ConnectionRefused => "refused",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::UnexpectedEof => "unexpected_eof",
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe => "reset",
        io::ErrorKind::NotConnected => "no_transport",
        _ if error.to_string().contains("D2GS refused") => "refused",
        _ => "error",
    }
}

fn classify_session_error(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::UnexpectedEof => "unexpected_eof",
        io::ErrorKind::TimedOut => "timeout",
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe => "connection_reset",
        _ => "io_error",
    }
}

/// Decide save ownership before consulting the process-wide TCP/IP handoff.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AdmissionMode {
    Classic,
    NativeTcpip,
    NativeRealm,
}

impl AdmissionMode {
    fn current() -> Self {
        if crate::ruleset::native_realm() {
            Self::NativeRealm
        } else if crate::ruleset::d2r() {
            Self::NativeTcpip
        } else {
            Self::Classic
        }
    }

    fn local_game(self, take: impl FnOnce() -> Option<OpenGame>) -> Option<OpenGame> {
        if self == Self::NativeRealm { None } else { take() }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LogonRoute<'a> {
    Realm,
    NativeRealm,
    ClassicOpen(&'a [u8]),
    NativeOpen(&'a [u8]),
}

fn logon_route(mode: AdmissionMode, class: u8, save: Option<&[u8]>) -> io::Result<LogonRoute<'_>> {
    use AdmissionMode::*;
    if mode == Classic {
        crate::classic_character_class(class)?;
    }
    match (mode, save) {
        (Classic, None) => Ok(LogonRoute::Realm),
        (Classic, Some(bytes)) => Ok(LogonRoute::ClassicOpen(bytes)),
        (NativeTcpip, Some(bytes)) => Ok(LogonRoute::NativeOpen(bytes)),
        (NativeTcpip, None) => Err(io::Error::new(io::ErrorKind::InvalidInput, "3.4 TCP/IP requires a matching local character save")),
        // Without ROTW_DLC, Warlock (class 7) cannot enter a native realm game; Classic (edition 1)
        // and Expansion (edition 2) characters remain playable while the worker and gateway refuse edition 3.
        (NativeRealm, None) if !crate::ruleset::rotw_available() && class == 7 => {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, crate::ruleset::ROTW_UNAVAILABLE))
        }
        (NativeRealm, None) if class <= 7 => Ok(LogonRoute::NativeRealm),
        (NativeRealm, None) => Err(io::Error::new(io::ErrorKind::InvalidInput, "unsupported native realm character class")),
        (NativeRealm, Some(_)) => Err(io::Error::new(io::ErrorKind::InvalidInput, "a native realm ticket cannot upload a character")),
    }
}

// A local refusal consumes the ticket but never starts a connection. Keep
// cleanup verified so the worker can retire the sink and stop its host.
#[cfg(test)]
fn begin_logon<'a>(
    mode: AdmissionMode,
    class: u8,
    open: Option<&'a OpenGame>,
    report: &mut WorkerReport,
) -> io::Result<(LogonRoute<'a>, Option<NativeAdmission>)> {
    let (route, admission, _) = prepare_logon(mode, class, open, report, None)?;
    Ok((route, admission))
}

fn prepare_logon<'a>(
    mode: AdmissionMode,
    class: u8,
    open: Option<&'a OpenGame>,
    report: &mut WorkerReport,
    shared: Option<Profile>,
) -> io::Result<(LogonRoute<'a>, Option<NativeAdmission>, Option<Vec<u8>>)> {
    let ready = logon_route(mode, class, open.map(|game| game.save.as_slice()))
        .and_then(|route| {
            let admission = open.filter(|_| mode == AdmissionMode::NativeTcpip).map(NativeAdmission::acquire).transpose()?;
            let upload = if let Some(profile) = shared {
                if !profile.shared_stash() || mode == AdmissionMode::Classic {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid shared stash profile"));
                }
                // Read the pair under the same directory reservation as the character.
                let stash = open.map(|game| game.sink.shared_upload()).transpose()?;
                // A pair the server cannot take is refused here, while nothing was dialed.
                if let (Some(game), Some(stash)) = (open, &stash) {
                    d2_gs::stash::upload_frames(&game.save, stash, 0)?;
                }
                stash
            } else {
                None
            };
            Ok((route, admission, upload))
        })
        .inspect_err(|error| {
            if let Some(game) = open {
                crate::open_game::refused(&game.sink, error);
            }
        })?;
    report.attempts += 1;
    report.cleanup = Cleanup::Unverified(NetworkUnverified::Logon);
    Ok(ready)
}

/// A native bootstrap refusal ends the save sink without a live session to leave.
/// The joined worker can return to character select and show the server's refusal.
/// A transport failure alone cannot establish that the server rejected the join.
fn open_logon_failed(route: &LogonRoute<'_>, sink: &crate::open_game::SaveSink, error: &io::Error) -> Cleanup {
    crate::open_game::refused(sink, error);
    if matches!(route, LogonRoute::NativeOpen(_))
        && (crate::wire::mod_protocol::is_mod_reject_error(error)
            || matches!(
                sink.report().join_failed,
                Some((Some(_), ref detail)) if detail.starts_with("D2GS refused the join with code ")
            ))
    {
        Cleanup::Complete
    } else {
        Cleanup::Unverified(NetworkUnverified::Logon)
    }
}

/// Realm logons upload no local save, so any pre-session logon failure retires cleanly without poisoning.
fn logon_failed(route: &LogonRoute<'_>, open: Option<&OpenGame>, error: &io::Error) -> Cleanup {
    match (route, open) {
        (LogonRoute::Realm | LogonRoute::NativeRealm, None) => Cleanup::Complete,
        (_, Some(game)) => open_logon_failed(route, &game.sink, error),
        (_, None) => Cleanup::Unverified(NetworkUnverified::Logon),
    }
}
/// A lost realm session has no local save to settle; an open game's save stays unverified.
fn session_failed(open: Option<&OpenGame>) -> Cleanup {
    match open {
        None => Cleanup::Complete,
        Some(_) => Cleanup::Unverified(NetworkUnverified::Session),
    }
}

/// The handshake requires an exact match before logon. Publish only that same profile.
fn negotiated_caps(expected: Profile, accepted: Option<Profile>) -> io::Result<u32> {
    let Some(profile) = accepted else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Missing 3.4 session profile"));
    };
    if profile != expected {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Incompatible 3.4 session profile"));
    }
    Ok(profile.capabilities)
}

/// The attached worker owns presentation capabilities until it leaves, fails, or unwinds.
struct SessionCaps<F: Fn(u32)>(F);

impl<F: Fn(u32)> SessionCaps<F> {
    fn new(set: F) -> Self {
        set(0);
        Self(set)
    }

    fn publish(&self, caps: u32) {
        (self.0)(caps);
    }
}

impl<F: Fn(u32)> Drop for SessionCaps<F> {
    fn drop(&mut self) {
        (self.0)(0);
    }
}

pub(crate) struct MissileOutcomesSessionGuard {
    _private: (),
}

impl MissileOutcomesSessionGuard {
    pub(crate) fn from_manifest(manifest: Option<&d2_gs::d2r::ModManifest>) -> Self {
        let enabled = manifest.is_some_and(d2_gs::d2r::ModManifest::offers_missile_outcomes);
        d2r_render::map_particles::outcomes::set_active(enabled);
        Self { _private: () }
    }
}

impl Drop for MissileOutcomesSessionGuard {
    fn drop(&mut self) {
        d2r_render::map_particles::outcomes::set_active(false);
    }
}

enum StashRoute<'a> {
    Disabled,
    Realm,
    Upload(&'a [u8]),
}

#[cfg(test)]
fn connect_game(
    route: &LogonRoute<'_>,
    address: SocketAddr,
    logon: &GameLogon<'_>,
    installed: impl FnOnce() -> Profile,
    caps: &SessionCaps<impl Fn(u32)>,
) -> io::Result<Session> {
    connect_profile(route, address, logon, installed, caps, StashRoute::Disabled)
}

#[cfg(test)]
fn connect_profile(
    route: &LogonRoute<'_>,
    address: SocketAddr,
    logon: &GameLogon<'_>,
    installed: impl FnOnce() -> Profile,
    caps: &SessionCaps<impl Fn(u32)>,
    shared: StashRoute<'_>,
) -> io::Result<Session> {
    connect_with_target(crate::realm_proof::transport_policy(), route, address, logon, installed, caps, shared, None)
}

/// Joins by route. Realm routes follow the transport policy: the QUIC `quic` target, or TCP only when the policy
/// allows it, so a QUIC-only join without a target fails before any socket exists. Local games stay on TCP.
fn connect_with_target(
    policy: TransportPolicy,
    route: &LogonRoute<'_>,
    address: SocketAddr,
    logon: &GameLogon<'_>,
    installed: impl FnOnce() -> Profile,
    caps: &SessionCaps<impl Fn(u32)>,
    shared: StashRoute<'_>,
    quic: Option<&QuicTarget>,
) -> io::Result<Session> {
    let timeout = Duration::from_secs(10);
    // Private realm joins require CA validation (`active_config`); TCP/IP joins also allow
    // the ad-hoc ephemeral host verifier (`active_tcpip_config`).
    let proof_cfg = match route {
        LogonRoute::Realm | LogonRoute::NativeRealm => crate::realm_proof::active_config(),
        LogonRoute::ClassicOpen(_) | LogonRoute::NativeOpen(_) => {
            crate::realm_proof::active_tcpip_config()
        }
    };
    let save = match route {
        LogonRoute::Realm => {
            return crate::realm_proof::connect_realm_classic_routed(
                policy,
                address,
                logon,
                Duration::from_secs(5),
                proof_cfg.as_deref(),
                quic,
            );
        }
        LogonRoute::ClassicOpen(_) | LogonRoute::NativeOpen(_) if quic.is_some() => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a QUIC join target cannot carry a local game"));
        }
        LogonRoute::ClassicOpen(save) => {
            return crate::realm_proof::connect_open_classic(
                address,
                logon,
                save,
                timeout,
                proof_cfg.as_deref(),
            );
        }
        LogonRoute::NativeRealm => None,
        LogonRoute::NativeOpen(save) => Some(*save),
    };
    let expected = installed();
    let installed_mods = crate::mods::installed_mod_entries();
    let session = match (save, shared) {
        (None, StashRoute::Realm) => {
            crate::realm_proof::connect_realm_d2r_routed(
                policy,
                address,
                logon,
                timeout,
                expected,
                true,
                &installed_mods,
                proof_cfg.as_deref(),
                quic,
            )
            .map_err(crate::wire::mod_protocol::mod_negotiation_error_to_io)?
        }
        (Some(bytes), StashRoute::Upload(stash)) => {
            crate::realm_proof::connect_open_stash_d2r_with_mods(
                address,
                logon,
                bytes,
                stash,
                0u64,
                timeout,
                expected,
                &installed_mods,
                proof_cfg.as_deref(),
            )
            .map_err(crate::wire::mod_protocol::mod_negotiation_error_to_io)?
        }
        (_, StashRoute::Realm | StashRoute::Upload(_)) => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "shared stash ownership mismatch"));
        }
        // MCP supplies the hash and token unchanged. D2RX precedes the greeting on this same socket.
        (None, StashRoute::Disabled) => {
            crate::realm_proof::connect_realm_d2r_routed(
                policy,
                address,
                logon,
                timeout,
                expected,
                false,
                &installed_mods,
                proof_cfg.as_deref(),
                quic,
            )
            .map_err(crate::wire::mod_protocol::mod_negotiation_error_to_io)?
        }
        (Some(bytes), StashRoute::Disabled) => {
            crate::realm_proof::connect_open_d2r_with_mods(
                address,
                logon,
                bytes,
                timeout,
                expected,
                &installed_mods,
                proof_cfg.as_deref(),
            )
            .map_err(crate::wire::mod_protocol::mod_negotiation_error_to_io)?
        }
    };
    caps.publish(negotiated_caps(expected, session.d2r_profile())?);
    Ok(session)
}

/// Who owns the session an open game belongs to: the hosting client's private play or LAN game is player-owned;
/// a joined game, a realm game (no open game) and anything unknown stay server-managed.
fn session_policy_of(open: Option<&OpenGame>) -> d2_mod::SessionPolicy {
    open.map_or(d2_mod::SessionPolicy::ServerManaged, |game| game.sink.session_policy())
}

fn run_attached(ticket: GameTicket, quic: Option<QuicTarget>, realm_edition: Option<u8>, control: &mut Control<'_, (Presenter, Config)>, witness_fault: bool, report: &mut WorkerReport) -> AttachedNetworkOutcome {
    use AttachedNetworkOutcome::{CancelledBeforeLogon, Ended, Failed};
    use AttachedNetworkPhase::{Logon, Session as Playing};

    let caps = SessionCaps::new(crate::ruleset::set_negotiated_caps);
    let policy = crate::realm_proof::transport_policy();
    if control.stopped() {
        diag::record(Category::Net, Level::Info, "D2GS logon cancelled before connect");
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!("{} NET logon cancelled_before_connect", diag::utc_iso_now()));
        }
        return CancelledBeforeLogon;
    }
    if witness_fault {
        diag::record(Category::Net, Level::Warn, "D2GS logon aborted (witness fault)");
        return AttachedNetworkOutcome::FaultBeforeD2gs;
    }
    let GameTicket { address, port, game_hash, game_token, character, game_name, .. } = ticket;
    let Some((character, character_class)) = character else {
        diag::emit_stderr(Category::Net, Level::Error, "D2GS logon failed: no character in game ticket");
        return Failed { phase: Logon, error: io::Error::new(io::ErrorKind::InvalidInput, "no character in game ticket") };
    };
    let logon = GameLogon { game_hash, game_token, character_class, locale: 0, character_name: &character };
    let mode = AdmissionMode::current();
    let open = mode.local_game(|| crate::open_game::take(address, port, &character));
    let shared = crate::ruleset::shared_stash().then(crate::ruleset::game_profile);
    let (route, admission, upload) = match prepare_logon(mode, character_class, open.as_ref(), report, shared) {
        Ok(ready) => ready,
        Err(error) => {
            diag::emit_stderr(
                Category::Net,
                Level::Warn,
                &format!("D2GS logon refused locally: kind={:?} err={error}", error.kind()),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET logon local_refusal kind={:?} err={error}",
                    diag::utc_iso_now(),
                    error.kind()
                ));
            }
            return Failed { phase: Logon, error };
        }
    };
    let address = SocketAddr::from((address, port));
    let peer = diag::redact_socket_addr(address);
    let route_name = route_label(&route);
    let dial_transport = if quic.is_some() { "quic" } else { "tcp" };
    diag::emit_stderr(
        Category::Net,
        Level::Info,
        &format!(
            "D2GS logon start route={route_name} transport={dial_transport} peer={peer} attempt={}",
            report.attempts
        ),
    );
    if diag::net_log::is_enabled() {
        diag::net_log::write_line(format!(
            "{} NET D2GS logon_start route={route_name} policy={policy} transport={dial_transport} peer={peer} shared_stash={} attempt={}",
            diag::utc_iso_now(),
            shared.is_some(),
            report.attempts
        ));
    }
    let logon_start = std::time::Instant::now();
    let connected = if let Some(profile) = shared {
        let stash = upload.as_deref().map_or(StashRoute::Realm, StashRoute::Upload);
        connect_with_target(policy, &route, address, &logon, || profile, &caps, stash, quic.as_ref())
    } else {
        connect_with_target(policy, &route, address, &logon, crate::ruleset::game_profile, &caps, StashRoute::Disabled, quic.as_ref())
    };
    let logon_ms = logon_start.elapsed().as_millis();
    drop(upload);
    let _save_directories = admission.map(NativeAdmission::into_writeback);
    if let Err(error) = &connected {
        report.cleanup = logon_failed(&route, open.as_ref(), error);
        let cause = classify_logon_error(error);
        diag::emit_stderr(
            Category::Net,
            Level::Error,
            &format!(
                "D2GS logon failed cause={cause} route={route_name} transport={dial_transport} peer={peer} elapsed_ms={logon_ms} kind={:?} err={error}",
                error.kind()
            ),
        );
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} NET D2GS logon_failed cause={cause} route={route_name} transport={dial_transport} peer={peer} elapsed_ms={logon_ms} kind={:?} cleanup_verified={} err={error}",
                diag::utc_iso_now(),
                error.kind(),
                matches!(report.cleanup, Cleanup::Complete)
            ));
        }
    }
    let session = match connected {
        Ok(session) => session,
        Err(error) => return Failed { phase: Logon, error },
    };
    let actual_transport = if session.is_quic() { "quic" } else { "tcp" };
    diag::emit_stderr(
        Category::Net,
        Level::Info,
        &format!(
            "D2GS LoadSuccess route={route_name} transport={actual_transport} peer={peer} rtt_ms={logon_ms} difficulty={}",
            session.flags.difficulty
        ),
    );
    if diag::net_log::is_enabled() {
        let caps_hex = session.d2r_profile().map_or(0, |p| p.capabilities);
        diag::net_log::write_line(format!(
            "{} NET D2GS LoadSuccess route={route_name} transport={actual_transport} peer={peer} rtt_ms={logon_ms} difficulty={} expansion={} ladder={} caps={caps_hex:#x} mod_manifest={}",
            diag::utc_iso_now(),
            session.flags.difficulty,
            session.flags.expansion,
            session.flags.ladder,
            session.mod_manifest().is_some()
        ));
    }
    report.cleanup = Cleanup::Unverified(NetworkUnverified::Leave);
    // Scope the mod-channel, packet-injection, and world-bridge bindings to this live session so
    // disconnect clears stale channel IDs, queued injections, and airborne corpse state.
    let _mod_net = if session
        .d2r_profile()
        .is_some_and(|p| p.supports(d2_gs::d2r::CAP_MOD_PROTOCOL))
        && let Some(manifest) = session.mod_manifest()
    {
        super::mod_net::ModNetSessionGuard::activate_manifest(manifest).unwrap_or_else(|err| {
            eprintln!(
                "d2r-client mod-net: invalid negotiated ModManifest ({err}); falling back to empty channel map"
            );
            super::mod_net::ModNetSessionGuard::activate(d2_mod::ModChannelMap::new())
        })
    } else {
        super::mod_net::ModNetSessionGuard::activate(d2_mod::ModChannelMap::new())
    };
    let _missile_outcomes = MissileOutcomesSessionGuard::from_manifest(session.mod_manifest());
    // The guard's drop resets the policy; only this client's own hosted game is player-owned.
    super::mod_packets_bridge::global_world_bridge().set_session_policy(session_policy_of(open.as_ref()));
    // Scope the inbox to the negotiated socket, including preparation failures and leave drains.
    let session_edition = open.as_ref().and_then(|game| game.sink.native_edition()).or(realm_edition);
    let _shared = shared.map(|_| super::shared_session::install_with_edition(open.as_ref().map(|game| game.sink.clone()), session_edition));
    // Keep the accepted ticket's own sink. Realm logons have no save stream.
    let stop = |mut session: Session, prepare, cleanup: &mut Cleanup| {
        let sink = open.as_ref().map(|game| game.sink.as_ref());
        let leave = crate::open_game::leave_before_play(&mut session, sink);
        before_play_outcome(prepare, leave, cleanup)
    };
    if control.stopped() {
        diag::record(Category::Net, Level::Info, &format!("D2GS session cancelled after logon peer={peer}"));
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!("{} NET D2GS cancelled_after_logon peer={peer}", diag::utc_iso_now()));
        }
        return stop(session, None, &mut report.cleanup);
    }
    let mut world = ClientWorld::new(&character);
    world.set_difficulty(session.flags.difficulty);
    world.set_session_mode(SessionMode::RealmGame);
    let (mut network, presenter, mut config) = match PlayNetwork::prepare(&session) {
        Ok(prepared) => prepared,
        Err(error) => {
            diag::emit_stderr(
                Category::Net,
                Level::Error,
                &format!("D2GS session prepare failed peer={peer} kind={:?} err={error}", error.kind()),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET D2GS prepare_failed peer={peer} kind={:?} err={error}",
                    diag::utc_iso_now(),
                    error.kind()
                ));
            }
            return stop(session, Some(error), &mut report.cleanup);
        }
    };
    // The realm route has no save sink to present a 0xB4 end; the window shows it.
    network.server_end_notice = open.is_none();
    if !game_name.trim().is_empty() {
        config.game_name = Some(game_name);
    }
    if !control.send_start((presenter, config)) {
        diag::record(Category::Net, Level::Info, &format!("D2GS session cancelled before window attach peer={peer}"));
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!("{} NET D2GS cancelled_before_attach peer={peer}", diag::utc_iso_now()));
        }
        return stop(session, None, &mut report.cleanup);
    }
    report.startup_sent = true;
    if control.stopped() {
        diag::record(Category::Net, Level::Info, &format!("D2GS session cancelled after startup peer={peer}"));
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!("{} NET D2GS cancelled_after_startup peer={peer}", diag::utc_iso_now()));
        }
        return stop(session, None, &mut report.cleanup);
    }
    report.cleanup = Cleanup::Unverified(NetworkUnverified::Session);
    // tcpip-mp 1212: a `realm --test-drivers` launch arms the test drivers of the embedded world too.
    let test_drivers = crate::play::REALM_TEST_DRIVERS.load(std::sync::atomic::Ordering::Relaxed);
    let session_start = std::time::Instant::now();
    match network.task_with_leave(session, world, test_drivers, control.stop_flag())() {
        Ok(sent_leave) => {
            report.cleanup = Cleanup::Complete;
            let duration_ms = session_start.elapsed().as_millis();
            let (level, reason) = if sent_leave {
                (Level::Info, "local_leave")
            } else {
                (Level::Warn, "remote_close_or_eof")
            };
            diag::emit_stderr(
                Category::Net,
                level,
                &format!(
                    "D2GS session ended cause={reason} transport={actual_transport} peer={peer} duration_ms={duration_ms}"
                ),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET D2GS session_ended cause={reason} transport={actual_transport} peer={peer} duration_ms={duration_ms}",
                    diag::utc_iso_now()
                ));
            }
            Ended { sent_leave }
        }
        Err(error) => {
            let duration_ms = session_start.elapsed().as_millis();
            let cause = classify_session_error(&error);
            diag::emit_stderr(
                Category::Net,
                Level::Error,
                &format!(
                    "D2GS unexpected disconnect cause={cause} transport={actual_transport} peer={peer} duration_ms={duration_ms} kind={:?} err={error}",
                    error.kind()
                ),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET D2GS unexpected_disconnect cause={cause} transport={actual_transport} peer={peer} duration_ms={duration_ms} kind={:?} err={error}",
                    diag::utc_iso_now(),
                    error.kind()
                ));
            }
            if shared.is_none() {
                report.cleanup = session_failed(open.as_ref());
            }
            Failed { phase: Playing, error }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2r::{ALL_CAPABILITIES, CAP_NATIVE_SAVE, CAP_NATIVE_TABLES, CAP_TERROR_ZONES, CAP_WARLOCK, REQUIRED_CAPABILITIES};
    use std::cell::Cell;

    #[test]
    fn session_policy_follows_who_hosted_the_open_game() {
        use d2_mod::SessionPolicy::{LanHost, ServerManaged, SinglePlayer};
        let game_as = |policy| {
            let sink = crate::open_game::SaveSink::new(std::env::temp_dir().join("policy-hero.d2s"));
            if let Some(policy) = policy {
                sink.set_session_policy(policy);
            }
            OpenGame { address: std::net::Ipv4Addr::LOCALHOST, port: 4123, character: "Hero".into(), save: std::sync::Arc::new(vec![1]), sink }
        };
        assert_eq!(session_policy_of(None), ServerManaged, "a realm game has no open game");
        assert_eq!(session_policy_of(Some(&game_as(None))), ServerManaged, "a joined game is the host's");
        assert_eq!(session_policy_of(Some(&game_as(Some(SinglePlayer)))), SinglePlayer, "private play");
        assert_eq!(session_policy_of(Some(&game_as(Some(LanHost)))), LanHost, "public LAN host");
        assert_eq!(session_policy_of(Some(&game_as(Some(ServerManaged)))), ServerManaged, "a remote joiner");
    }

    #[test]
    fn shared_realm_requires_exact_profile_and_has_no_upload() {
        let mut report = WorkerReport { attempts: 0, startup_sent: false, cleanup: Cleanup::Complete };
        let profile = Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES);
        for bad in [Profile::new(93847, d2_gs::d2r::STASH_CAPABILITIES), Profile::new(95032, d2_gs::d2r::ALL_CAPABILITIES), Profile { layout: profile.layout + 1, ..profile }] {
            assert!(prepare_logon(AdmissionMode::NativeRealm, 7, None, &mut report, Some(bad)).is_err());
            assert!(negotiated_caps(profile, Some(bad)).is_err());
        }
        assert!(prepare_logon(AdmissionMode::Classic, 0, None, &mut report, Some(profile)).is_err());
        assert_eq!(report.attempts, 0);
        assert!(matches!(report.cleanup, Cleanup::Complete));
        let ready = prepare_logon(AdmissionMode::NativeRealm, 7, None, &mut report, Some(profile)).unwrap();
        assert!(matches!(ready, (LogonRoute::NativeRealm, None, None)));
        assert_eq!(report.attempts, 1);
        assert_eq!(negotiated_caps(profile, Some(profile)).unwrap(), d2_gs::d2r::STASH_CAPABILITIES);
        let extended = Profile::new(95032, d2_gs::d2r::EXTENDED_STASH_CAPABILITIES);
        let ready_ext = prepare_logon(AdmissionMode::NativeRealm, 7, None, &mut report, Some(extended)).unwrap();
        assert!(matches!(ready_ext, (LogonRoute::NativeRealm, None, None)));
        assert_eq!(negotiated_caps(extended, Some(extended)).unwrap(), d2_gs::d2r::EXTENDED_STASH_CAPABILITIES);
    }

    #[test]
    fn a_quic_only_realm_join_without_a_target_never_dials_tcp() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let logon = GameLogon { game_hash: 1, game_token: 2, character_class: 1, locale: 0, character_name: "Quic" };
        let caps = SessionCaps::new(|_| {});
        for (route, shared) in [
            (LogonRoute::Realm, StashRoute::Disabled),
            (LogonRoute::NativeRealm, StashRoute::Disabled),
            (LogonRoute::NativeRealm, StashRoute::Realm),
        ] {
            let result = connect_with_target(TransportPolicy::QuicOnly, &route, address, &logon, || Profile::new(95032, d2_gs::d2r::ALL_CAPABILITIES), &caps, shared, None);
            assert_eq!(result.err().unwrap().kind(), io::ErrorKind::NotConnected);
        }
        assert!(matches!(listener.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock), "a TCP game dial happened");
    }

    #[test]
    fn early_leave_preserves_preparation_and_cancellation_errors() {
        use AttachedNetworkOutcome::{CancelledAfterLogon, Failed};
        use AttachedNetworkPhase::{CancelLeave, Prepare};
        use io::ErrorKind::{BrokenPipe, InvalidInput};

        let mut cleanup = Cleanup::Unverified(NetworkUnverified::Leave);
        let prepare = || Some(io::Error::from(InvalidInput));
        let broken = || Err(io::Error::from(BrokenPipe));
        let failed = before_play_outcome(prepare(), Ok(()), &mut cleanup);
        assert!(matches!(failed, Failed { phase: Prepare, error } if error.kind() == InvalidInput));
        assert!(matches!(cleanup, Cleanup::Complete));

        let failed = before_play_outcome(prepare(), broken(), &mut cleanup);
        assert!(matches!(failed, Failed { phase: Prepare, error } if error.kind() == InvalidInput));
        assert!(matches!(&cleanup, Cleanup::Unverified(NetworkUnverified::PrepareLeave(e)) if e.kind() == BrokenPipe));

        assert!(matches!(before_play_outcome(None, Ok(()), &mut cleanup), CancelledAfterLogon));
        assert!(matches!(cleanup, Cleanup::Complete));
        let failed = before_play_outcome(None, broken(), &mut cleanup);
        assert!(matches!(failed, Failed { phase: CancelLeave, error } if error.kind() == BrokenPipe));
        assert!(matches!(cleanup, Cleanup::Unverified(NetworkUnverified::Leave)));
    }

    #[test]
    fn native_bootstrap_refusal_allows_checked_return_with_the_original_notice() {
        use d2_gs::system_error::{code, system_error_key};

        for code in [code::GAME_FULL, code::ILLEGAL_JOIN] {
            let sink = crate::open_game::SaveSink::new(Default::default());
            let detail = format!("D2GS refused the join with code {code} ({}) while waiting for GameFlags", system_error_key(code, false));
            let error = io::Error::new(io::ErrorKind::ConnectionRefused, detail.clone());
            assert!(matches!(open_logon_failed(&LogonRoute::NativeOpen(b"save"), &sink, &error), Cleanup::Complete));
            let report = sink.report();
            assert!(report.ended && report.written == 0 && report.errors.is_empty());
            assert_eq!(report.join_failed, Some((Some(code), detail)));
        }

        // A structured 0xEB mod-handshake rejection before logon is also a clean pre-logon refusal.
        let sink = crate::open_game::SaveSink::new(Default::default());
        let reject = d2_gs::d2r::ModReject::rejected(
            "Required server mods missing or outdated: custom-loot (>= 1.2.0, missing)",
            vec![d2_gs::d2r::ModRejectIssue {
                reason: d2_gs::d2r::ModRejectReason::Missing,
                mod_id: "custom-loot".into(),
                min_version: "1.2.0".into(),
                client_version: String::new(),
            }],
        );
        let error = crate::wire::mod_protocol::mod_negotiation_error_to_io(
            d2_gs::d2r::ModNegotiationError::Rejected(reject),
        );
        assert!(matches!(open_logon_failed(&LogonRoute::NativeOpen(b"save"), &sink, &error), Cleanup::Complete));
        assert!(sink.report().ended);
    }

    #[test]
    fn ambiguous_logon_failures_and_classic_cleanup_stay_unverified() {
        use io::ErrorKind::{ConnectionRefused, InvalidData, TimedOut, UnexpectedEof};

        for (route, kind, message) in [
            (LogonRoute::NativeOpen(b"save"), ConnectionRefused, "socket refused with code 15"),
            (LogonRoute::NativeOpen(b"save"), ConnectionRefused, "D2GS refused the join with code "),
            (LogonRoute::NativeOpen(b"save"), InvalidData, "Incompatible 3.4 session profile"),
            (LogonRoute::NativeOpen(b"save"), TimedOut, "read timeout"),
            (LogonRoute::NativeOpen(b"save"), UnexpectedEof, "truncated response"),
            (LogonRoute::ClassicOpen(b"save"), ConnectionRefused, "D2GS refused the join with code 15"),
        ] {
            let sink = crate::open_game::SaveSink::new(Default::default());
            let cleanup = open_logon_failed(&route, &sink, &io::Error::new(kind, message));
            assert!(matches!(cleanup, Cleanup::Unverified(NetworkUnverified::Logon)));
            assert!(sink.report().ended);
        }
    }

    #[test]
    fn native_tcpip_requires_an_open_game_and_never_uses_a_classic_route() {
        let save = b"upload".as_slice();
        assert_eq!(logon_route(AdmissionMode::Classic, 6, None).unwrap(), LogonRoute::Realm);
        assert_eq!(logon_route(AdmissionMode::Classic, 6, Some(save)).unwrap(), LogonRoute::ClassicOpen(save));
        assert_eq!(logon_route(AdmissionMode::NativeTcpip, 7, Some(save)).unwrap(), LogonRoute::NativeOpen(save));
        assert_eq!(logon_route(AdmissionMode::NativeTcpip, 7, None).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn mcp_statstring_cannot_send_a_warlock_on_a_classic_ticket() {
        // The MCP reader accepts class-plus-one in byte 13 even outside the 1.14d range.
        let mut blob = [0xff; 33];
        blob[0..2].copy_from_slice(&[0x81, 0x80]); // one character
        blob[13] = 8;
        blob[25] = 1;
        blob[26..28].copy_from_slice(&[0xa0, 0x80]); // expansion, softcore
        let class = d2_bnet::statstring::parse_character(&blob).unwrap().class;
        assert_eq!(class, 7);
        assert_eq!(logon_route(AdmissionMode::Classic, class, None).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(logon_route(AdmissionMode::Classic, class, Some(b"save")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn only_a_compatible_game_profile_can_publish_capabilities() {
        for (build, other) in [(93847, 95032), (95032, 93847)] {
            let expected = Profile::new(build, ALL_CAPABILITIES);
            assert_eq!(negotiated_caps(expected, Some(expected)).unwrap(), ALL_CAPABILITIES);
            assert_eq!(negotiated_caps(expected, None).unwrap_err().kind(), io::ErrorKind::InvalidData);
            for incompatible in [
                Profile::new(other, ALL_CAPABILITIES),
                Profile { save_version: expected.save_version - 1, ..expected },
                Profile { layout: expected.layout + 1, ..expected },
                Profile::new(build, CAP_NATIVE_TABLES),
                Profile::new(build, CAP_NATIVE_SAVE),
                Profile::new(build, REQUIRED_CAPABILITIES),
                Profile::new(build, REQUIRED_CAPABILITIES | CAP_TERROR_ZONES),
                Profile::new(build, REQUIRED_CAPABILITIES | CAP_WARLOCK),
                Profile::new(build, u32::MAX),
            ] {
                let error = negotiated_caps(expected, Some(incompatible)).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{incompatible:?}");
            }
        }
    }

    #[test]
    fn capabilities_are_scoped_to_one_join_even_on_early_return() {
        let expected = Profile::new(93847, ALL_CAPABILITIES);
        let visible = Cell::new(ALL_CAPABILITIES);
        let join = |accepted| -> io::Result<u32> {
            let caps = SessionCaps::new(|value| visible.set(value));
            assert_eq!(visible.get(), 0);
            caps.publish(negotiated_caps(expected, accepted)?);
            Ok(visible.get())
        };
        assert_eq!(join(Some(expected)).unwrap(), ALL_CAPABILITIES);
        assert_eq!(visible.get(), 0);
        assert!(join(None).is_err());
        assert_eq!(visible.get(), 0);
        assert!(join(Some(Profile::new(expected.build, REQUIRED_CAPABILITIES))).is_err());
        assert_eq!(visible.get(), 0);
    }

    #[test]
    fn realm_logon_failures_verify_cleanup_without_poisoning() {
        use d2_gs::system_error::{code, system_error_key};
        use io::ErrorKind::{
            ConnectionRefused, InvalidData, NotConnected, PermissionDenied, TimedOut, UnexpectedEof,
        };

        let mod_reject = crate::wire::mod_protocol::mod_negotiation_error_to_io(
            d2_gs::d2r::ModNegotiationError::Rejected(d2_gs::d2r::ModReject::rejected(
                "Required server mods missing or outdated: sample-mod (>= 1.0.0, missing)",
                vec![d2_gs::d2r::ModRejectIssue {
                    reason: d2_gs::d2r::ModRejectReason::Missing,
                    mod_id: "sample-mod".into(),
                    min_version: "1.0.0".into(),
                    client_version: String::new(),
                }],
            )),
        );
        let d2gs_refusal = io::Error::new(
            ConnectionRefused,
            format!(
                "D2GS refused the join with code {} ({}) while waiting for GameFlags",
                code::GAME_FULL,
                system_error_key(code::GAME_FULL, false)
            ),
        );
        let errors = [
            io::Error::new(TimedOut, "QUIC connect timed out"),
            io::Error::new(ConnectionRefused, "connection refused"),
            io::Error::new(UnexpectedEof, "eof during logon"),
            io::Error::new(InvalidData, "bad D2RX header"),
            io::Error::new(PermissionDenied, "identity refused"),
            io::Error::new(NotConnected, "missing QUIC target"),
            mod_reject,
            d2gs_refusal,
        ];
        for route in [LogonRoute::Realm, LogonRoute::NativeRealm] {
            for error in &errors {
                assert!(
                    matches!(logon_failed(&route, None, error), Cleanup::Complete),
                    "{route:?} failed with {error:?}"
                );
            }
        }
        for route in [LogonRoute::ClassicOpen(b"save"), LogonRoute::NativeOpen(b"save")] {
            for error in &errors {
                assert!(
                    matches!(
                        logon_failed(&route, None, error),
                        Cleanup::Unverified(NetworkUnverified::Logon)
                    ),
                    "{route:?} without open game must stay unverified for {error:?}"
                );
            }
        }
    }

    #[test]
    fn checked_realm_logon_failure_returns_receipt_and_allows_subsequent_join() {
        use std::time::Instant;

        let mut network = AttachedNetwork::<u32, u32>::default();
        let poll_until_finished = |network: &mut AttachedNetwork<u32, u32>,
                                   id: u32,
                                   owner: u32,
                                   expect_start: bool| {
            let mut started = false;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                assert!(Instant::now() < deadline, "worker did not retire for join {id}");
                match network.poll_checked(id, owner) {
                    None => std::thread::park_timeout(Duration::from_millis(2)),
                    Some(CheckedNetworkEvent::Started { id: got_id, owner: got_owner, .. }) => {
                        assert_eq!((got_id, got_owner), (id, owner));
                        assert!(expect_start && !started);
                        started = true;
                    }
                    Some(CheckedNetworkEvent::Finished {
                        id: got_id,
                        owner: got_owner,
                        outcome,
                        d2gs_logon_attempts,
                        close,
                    }) => {
                        assert_eq!((got_id, got_owner), (id, owner));
                        assert_eq!(started, expect_start);
                        return (outcome, d2gs_logon_attempts, close);
                    }
                }
            }
        };

        let caller = std::thread::current();
        network
            .slot
            .start(
                1,
                (),
                move || caller.unpark(),
                move |(), _control| {
                    let error = io::Error::new(
                        io::ErrorKind::TimedOut,
                        "QUIC connect to [2001:db8::1]:4000 timed out",
                    );
                    let cleanup = logon_failed(&LogonRoute::NativeRealm, None, &error);
                    (
                        AttachedNetworkOutcome::Failed {
                            phase: AttachedNetworkPhase::Logon,
                            error,
                        },
                        WorkerReport { attempts: 1, startup_sent: false, cleanup },
                    )
                },
            )
            .unwrap();
        network.binding = Some((1, 101));
        network.startup_seen = false;
        let (outcome, attempts, close) = poll_until_finished(&mut network, 1, 101, false);
        assert!(matches!(
            outcome,
            AttachedNetworkOutcome::Failed { phase: AttachedNetworkPhase::Logon, error }
                if error.kind() == io::ErrorKind::TimedOut
        ));
        assert_eq!(attempts, Some(1));
        let receipt = close.expect("native realm logon timeout must not poison");
        assert_eq!(receipt.key(), (1, 101));
        assert_eq!(receipt.kind(), NetworkCloseKind::JoinedBeforeStartup);
        assert!(!network.poisoned && !network.is_active() && network.binding.is_none());

        let caller = std::thread::current();
        network
            .slot
            .start(
                2,
                (),
                move || caller.unpark(),
                move |(), _control| {
                    let error = io::Error::new(io::ErrorKind::ConnectionRefused, "connection refused");
                    let cleanup = logon_failed(&LogonRoute::Realm, None, &error);
                    (
                        AttachedNetworkOutcome::Failed {
                            phase: AttachedNetworkPhase::Logon,
                            error,
                        },
                        WorkerReport { attempts: 1, startup_sent: false, cleanup },
                    )
                },
            )
            .unwrap();
        network.binding = Some((2, 102));
        network.startup_seen = false;
        let (outcome, attempts, close) = poll_until_finished(&mut network, 2, 102, false);
        assert!(matches!(
            outcome,
            AttachedNetworkOutcome::Failed { phase: AttachedNetworkPhase::Logon, error }
                if error.kind() == io::ErrorKind::ConnectionRefused
        ));
        assert_eq!(attempts, Some(1));
        let receipt = close.expect("classic realm logon refusal must not poison");
        assert_eq!(receipt.key(), (2, 102));
        assert_eq!(receipt.kind(), NetworkCloseKind::JoinedBeforeStartup);
        assert!(!network.poisoned && !network.is_active() && network.binding.is_none());

        let caller = std::thread::current();
        network
            .slot
            .start(
                3,
                (),
                move || caller.unpark(),
                move |(), control| {
                    let (_, presenter, _) = crate::presentation::connected_channel();
                    assert!(control.send_start((presenter, Config::default())));
                    (
                        AttachedNetworkOutcome::Ended { sent_leave: true },
                        WorkerReport { attempts: 1, startup_sent: true, cleanup: Cleanup::Complete },
                    )
                },
            )
            .unwrap();
        network.binding = Some((3, 103));
        network.startup_seen = false;
        let (outcome, attempts, close) = poll_until_finished(&mut network, 3, 103, true);
        assert!(matches!(outcome, AttachedNetworkOutcome::Ended { sent_leave: true }));
        assert_eq!(attempts, Some(1));
        let receipt = close.expect("subsequent join after logon failures succeeds");
        assert_eq!(receipt.key(), (3, 103));
        assert_eq!(receipt.kind(), NetworkCloseKind::JoinedAfterStartup);
        assert!(!network.poisoned && !network.is_active() && network.binding.is_none());
    }

    #[test]
    fn run_attached_online_realm_logon_failure_verifies_cleanup_and_keeps_network_unpoisoned() {
        use std::net::{Ipv4Addr, TcpListener};
        use std::time::Instant;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let peer = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            drop(stream);
        });

        let ticket = GameTicket {
            address: Ipv4Addr::LOCALHOST,
            port,
            game_hash: 0x1234,
            game_token: 0x5678,
            game_name: "logon-fail-test".into(),
            character: Some(("Hero".into(), 1)),
        };

        let mut network = AttachedNetwork::<u32, u32>::default();
        let caller = std::thread::current();
        network
            .slot
            .start(
                1,
                ticket,
                move || caller.unpark(),
                move |ticket, control| {
                    let mut report = WorkerReport { attempts: 0, startup_sent: false, cleanup: Cleanup::Complete };
                    let outcome = run_attached(ticket, None, None, control, false, &mut report);
                    (outcome, report)
                },
            )
            .unwrap();
        network.binding = Some((1, 201));
        network.startup_seen = false;

        let deadline = Instant::now() + Duration::from_secs(10);
        let (outcome, attempts, close) = loop {
            assert!(Instant::now() < deadline, "run_attached worker did not retire");
            match network.poll_checked(1, 201) {
                None => std::thread::park_timeout(Duration::from_millis(2)),
                Some(CheckedNetworkEvent::Started { .. }) => panic!("failed logon must not emit Started"),
                Some(CheckedNetworkEvent::Finished { outcome, d2gs_logon_attempts, close, .. }) => {
                    break (outcome, d2gs_logon_attempts, close);
                }
            }
        };
        peer.join().unwrap();

        assert!(matches!(
            outcome,
            AttachedNetworkOutcome::Failed { phase: AttachedNetworkPhase::Logon, .. }
        ));
        assert_eq!(attempts, Some(1));
        let receipt = close.expect("run_attached realm logon failure must verify cleanup");
        assert_eq!(receipt.key(), (1, 201));
        assert_eq!(receipt.kind(), NetworkCloseKind::JoinedBeforeStartup);
        assert!(!network.poisoned && !network.is_active() && network.binding.is_none());
        assert_eq!(crate::ruleset::negotiated_caps(), 0);
    }

    #[test]
    fn missile_outcomes_session_guard_tracks_manifest_and_clears_on_drop() {
        let _lock = crate::play::missile_outcomes_test_lock();
        use d2_gs::d2r::ModManifest;
        use d2r_render::map_particles::outcomes;

        {
            let _guard = MissileOutcomesSessionGuard::from_manifest(None);
            assert!(!outcomes::is_active());
        }
        assert!(!outcomes::is_active());

        {
            let plain = ModManifest::default();
            let _guard = MissileOutcomesSessionGuard::from_manifest(Some(&plain));
            assert!(!outcomes::is_active());
        }
        assert!(!outcomes::is_active());

        {
            let offered = ModManifest::default().offering_missile_outcomes();
            let _guard = MissileOutcomesSessionGuard::from_manifest(Some(&offered));
            assert!(outcomes::is_active());
        }
        assert!(!outcomes::is_active());
    }
}
