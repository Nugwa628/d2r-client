//! The 3D stage under the realm screens (character select and character create), world builds on
//! Windows only.
//!
//! The installed menus place a Camera3D stage behind the panels (`mainmenupanelhd` Acts I..V for character select,
//! `charactercreatepanelhd` for create; `d2r_ui::frontend::stage3d`). The window opens one
//! `FrontendScene` with every stage (`specs::stage_specs`, the same list the headless batch
//! `frontend-stage` renders) on its own thread once the roster is known, then adopts the scene's device: the
//! surface, swap chain and UI renderer are made on it, as the game window does with its world host
//! (`presentation/window/world_host.rs` `Gfx::with_world`). Each frame the shown stage is presented into the swap
//! image by the display route (`display_capture::FramePresenter`), and the realm screen's UI loads over it.
//!
//! - Select: the latest server-confirmed act of the selected character, when observed. An unknown act uses
//!   the existing Act I backdrop. Class and look still come from the roster appearance components. Create uses
//!   the create stage, with the chosen class's hero playing its select clip.
//! - Lobby: the lobby capture stage (`specs::stage_specs_lobby`, the biome `ui_lobby.json` alone with the
//!   MainCaptureCamera). [`Shown::Lobby`] takes the lobby screen's views (`captureInView` 0 the own character's
//!   portrait, 1..8 the member figurines, each with its window rect). The stages refresh at most one capture per
//!   redraw and composite ready captures over the UI underlay. A member's look comes from its chat statstring
//!   (class and appearance components) and loads after the open. A replaced look stays empty until its first
//!   capture is available. Off: `D2R_CLIENT_LOBBY=0`.
//! - The other screens keep the cleared frame.
//! - The scene opens at the window's native render extent (within runtime limits) and live-resizes after a
//!   window resize settles; when frame and swapchain sizes differ, `stage_fit` presents with centred aspect-contain.
//! - Off: `D2R_CLIENT_STAGE=0` (the window stays on its own device, UI over the cleared frame, as before).
//!   Data root: `D2R_CLIENT_WORLD_ROOT` (default `.`), the world window's.
use std::path::PathBuf;
use std::thread::JoinHandle;

#[cfg(test)]
#[path = "gateway_stage_tests.rs"]
mod gateway_stage_tests;

#[path = "stage_fit.rs"]
pub(super) mod stage_fit;

use d2r_render::display_capture::FramePresenter;
use d2r_render::world_host::frontend::{Camera, FrontendScene, LobbyCapture, LobbyFrame, StageSpec};
use d2r_render::world_host::frontend::specs::{LiveColored, Shot, stage_specs_lobby_colored, stage_specs_lobby_confirmed};
use d2r_ui::assets::{Assets, GameReader};
use d2r_ui::frontend::{character_select, stage3d::{self, CLASSES}, tree::Tree};

use super::preview_act::{ConfirmedAct, stage_index};
use super::worker::Look;
use super::{checked_handoff::StageClose, device_lease::{Owner, CertifiedClose}, leased_open, window_session::SessionId};
use d2r_render::world_host::app_device::{AppGpu, ImmutableRetention, ClosedStageGpu};
use std::sync::Arc;

struct Reservation {
    realm: u64,
    serial: u64,
    gpu: Arc<AppGpu>,
    retained: Arc<ImmutableRetention>,
}

pub(super) struct StageRetired {
    realm: u64,
    closed: ClosedStageGpu,
}
impl CertifiedClose<AppGpu, ImmutableRetention, SessionId> for StageRetired {
    fn retired_owner(&self) -> Owner<SessionId> { Owner::Realm(self.realm) }
    fn device(&self) -> &Arc<AppGpu> { self.closed.device() }
    fn immutable(&self) -> &Arc<ImmutableRetention> { self.closed.immutable() }
}
impl StageClose<AppGpu, ImmutableRetention, SessionId> for StageRetired {
    fn was_live_stage(&self) -> bool { true }
}
type CloseResult = Result<Option<StageRetired>, String>;


/// What the realm window shows this frame.
pub enum Shown<'a> {
    /// Character select with an online character and its confirmed act, or no online selection.
    Select(Option<(&'a str, Option<ConfirmedAct>)>),
    /// A local save can appear after the scene opened, independently of realm chat refresh.
    Offline(Option<(&'a str, Option<ConfirmedAct>)>),
    /// Character create with this MCP class chosen.
    Create(Option<u8>),
    /// The lobby: these capture views, composited into their rects.
    Lobby(&'a [LobbyView<'a>]),
    Other,
}

/// One lobby capture view.
pub struct LobbyView<'a> {
    /// `captureInView`: 0 the main portrait, 1..8 the member figurines.
    pub view: usize,
    /// [x, y, w, h] window pixels.
    pub rect: [f32; 4],
    pub who: LobbyWho<'a>,
}

pub enum LobbyWho<'a> {
    /// A roster character (by name).
    Own(&'a str),
    /// A chat member: its user name and chat statstring.
    Member { user: &'a str, statstring: &'a [u8] },
}

/// A fault that only says the stage could not draw one of its inputs (render-core
/// `Error::Invalid`, "render input: ..."), such as a hero clip the look's set lacks. It is raised while the frame's
/// inputs are built, before its GPU work, so the device stays in a known state.
fn is_content_fault(e: &str) -> bool {
    e.starts_with("render input:")
}

/// Records a stage fault as content ([`is_content_fault`]) or device fault (the first of each kind).
fn note_fault(opened: &mut Opened, e: String) {
    let to = if is_content_fault(&e) { &mut opened.content_fault } else { &mut opened.fault };
    to.get_or_insert(e);
}

/// What a retirement feeds into the leased close (device admission), and its warning. A device
/// or lifecycle fault and a never-adopted stage stay Unverified. A content fault alone retires the stage as failed
/// with a logged warning: the game join that retires it goes on (MadWars, z54b: a new Sorceress whose clip the
/// shared set lacked failed every select frame, and the retirement then ended the joined game with exit 1).
fn retire_prior(fault: Option<String>, content: Option<String>, adopted: bool) -> (Result<(), String>, Option<String>) {
    let prior = fault.map_or(Ok(()), Err).and_then(|_| adopted.then_some(()).ok_or_else(|| "Stage was never adopted".into()));
    let warning = content.filter(|_| prior.is_ok()).map(|e| format!("d2r-client realm: warning: the 3D stage retires as failed after a content fault (no device fault; the close checks the device): {e}"));
    (prior, warning)
}

// Even after a frame fault, drain the scene and check the plan after the drain. Keep both
// diagnostics if shutdown fails and leaves a plan behind.
fn finish_headless(
    fault: Option<String>,
    content_fault: Option<String>,
    close: impl FnOnce() -> Result<(), String>,
    check_plan: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let closed = close();
    let plan = check_plan();
    let errors: Vec<_> = [fault, content_fault, closed.err(), plan.err()].into_iter().flatten().collect();
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
}

struct Opened {
    scene: FrontendScene,
    reserved: Option<Reservation>,
    /// A device or lifecycle fault: the retirement feeds it into device admission (Unverified).
    fault: Option<String>,
    /// The first content fault (an input the stage could not draw, "render input:..."). No GPU
    /// work failed; the stage retires as failed with a warning and the device is still checked by the close.
    content_fault: Option<String>,
    /// The hero slot of the last select frame (None: no hero drawn).
    select_hero: Option<usize>,
    shots: Vec<Shot>,
    acts: Vec<Option<u8>>,
    presented_roster_act: Option<u8>,
    /// The create stage's hero classes (slot order).
    create: Vec<String>,
    /// Current roster inputs for the selected Lobby portrait / Select hero refresh.
    roster: Vec<RosterEntry>,
    /// The roster the stage opened with.
    opened_roster: Vec<RosterEntry>,
    /// The frame after a window resize.
    fit: stage_fit::Fit,
    extent: [u32; 2],
    resize_pending: bool,
    resize_rejected: Option<[u32; 2]>,
    /// loadperf build 8: the roster's (name, MCP class), and the selection the join preload was last started
    /// for (`Some(None)`: character select without a selected character).
    classes: Vec<(String, u8)>,
    preloaded: Option<Option<u8>>,
}

type ColoredLook = (&'static str, [u8; 11], [u8; 11]);
type Worn = Vec<(String, String)>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct RosterEntry {
    name: String,
    look: ColoredLook,
    worn: Worn,
}

fn stage_rows(looks: &[Look]) -> impl Iterator<Item = (&Look, ColoredLook, &[(String, String)])> {
    looks.iter().filter_map(|l| {
        let class = *CLASSES.get(usize::from(l.class))?;
        let worn: &[(String, String)] = if l.appearance == [0xff; 11] { &[] } else { &l.worn };
        Some((l, (class, l.appearance, l.colors), worn))
    })
}

// Filter once, before the engine splits by act. Live.4 remains reserved for fixtures.
fn live_roster(looks: &[Look]) -> (Vec<LiveColored>, Vec<Worn>) {
    stage_rows(looks)
        .map(|(l, (class, gfx, colors), worn)| {
            let live = (
                l.name.clone(),
                class.to_owned(),
                gfx,
                colors,
                Vec::new(),
                stage_index(l.confirmed_act),
            );
            (live, worn.to_vec())
        })
        .unzip()
}

fn roster_specs(
    root: &std::path::Path,
    live: &[LiveColored],
    worn: &[Worn],
) -> Result<(Vec<StageSpec>, Vec<Shot>), String> {
    if worn.iter().all(Vec::is_empty) {
        stage_specs_lobby_colored(root, false, false, lobby_on(), Some(live))
    } else {
        stage_specs_lobby_confirmed(root, false, false, lobby_on(), live, worn)
    }
}

fn roster(looks: &[Look]) -> Vec<RosterEntry> {
    stage_rows(looks)
        .map(|(l, look, worn)| RosterEntry {
            name: l.name.clone(),
            look,
            worn: worn.to_vec(),
        })
        .collect()
}

// The same component can represent several HD units. Compare the exact input
// on every redraw, borrowing both sides until a change requires a new snapshot.
fn roster_matches(looks: &[Look], roster: &[RosterEntry]) -> bool {
    stage_rows(looks)
        .map(|(l, look, worn)| (l.name.as_str(), look, worn))
        .eq(roster.iter().map(|r| (r.name.as_str(), r.look, r.worn.as_slice())))
}

fn was_prebuilt(row: &RosterEntry, opened: &[RosterEntry]) -> bool {
    opened
        .iter()
        .any(|o| o.name.eq_ignore_ascii_case(&row.name) && o.look == row.look && o.worn == row.worn)
}

fn late_inputs(current: Option<&RosterEntry>) -> (Option<ColoredLook>, &[(String, String)]) {
    match current {
        Some(r) => (Some(r.look), &r.worn),
        None => (None, &[]),
    }
}

#[derive(Debug)]
pub(super) enum StageRetireError {
    NotStarted,
    CloserUnavailable(String),
    Unverified(String),
}

#[derive(Debug)]
enum OpenFailure {
    BeforeHost(String),
    Unverified(String),
}

enum Slot {
    Idle,
    Opening(JoinHandle<Result<Opened, OpenFailure>>),
    Open { opened: Box<Opened>, present: FramePresenter, logged: bool },
    Failed, // proven pre-host refusal
    Detaching(JoinHandle<CloseResult>),
    Detached,
    Unverified(String),
}

pub struct StageState {
    slot: Slot,
    failed_closer: Option<JoinHandle<CloseResult>>,
    receipt: Option<StageRetired>,
    /// The act stage the screen shows first (None: unknown, the open warms every stage).
    first: Option<u8>,
    /// The last lobby frame's inputs and result (read by the unattended loop driver).
    lobby_note: Option<LobbyNote>,
}

/// One lobby frame: which views had a loaded actor and whether a portrait was rendered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LobbyNote {
    /// The stage was open for the frame.
    pub open: bool,
    /// The stage has a capture stage.
    pub capture_stage: bool,
    /// (view, actor slot) per layout view; None while the look loads.
    pub slots: Vec<(usize, Option<usize>)>,
    /// The view rendered this frame (None: no portrait was due or ready).
    pub refreshed: Option<u32>,
    /// Captures composited over the window.
    pub drawn: usize,
    pub error: Option<String>,
}

pub fn off() -> bool {
    std::env::var("D2R_CLIENT_STAGE").is_ok_and(|v| v == "0")
}

/// `D2R_CLIENT_LOBBY=0`: no lobby capture stage.
fn lobby_on() -> bool {
    std::env::var("D2R_CLIENT_LOBBY").map_or(true, |v| v != "0")
}

fn select_shot(selected: Option<(&str, Option<ConfirmedAct>)>, shots: &[Shot], acts: &[Option<u8>]) -> Option<(usize, Option<usize>)> {
    let act = stage_index(selected.and_then(|(_, act)| act)) + 1;
    let stage = acts.iter().position(|&a| a == Some(act))?;
    // New or changed roster entries may postdate the open. Use the same backdrop
    // without a hero if its stage exists. A different act cannot stand in for it.
    let hero = selected.and_then(|(name, _)| {
        let named = format!("select-{}", name.to_ascii_lowercase());
        shots.iter().find(|shot| shot.1 == stage && shot.0 == named).and_then(|shot| shot.2)
    });
    Some((stage, hero))
}

/// Only the explicit gateway can replace an online act between two lists in a live
/// scene. With late looks enabled, a resident act already has a stage-specific loader.
/// Frozen looks need a new shot only when a named hero actually moves between stages.
fn missing_gateway_act(front: &super::Frontend, gateway: bool, acts: &[Option<u8>], shots: &[Shot], late: bool) -> bool {
    if !gateway || front.screen != super::Screen::Select || front.busy
        || front.select.roster() != super::RosterTab::Online || front.select.tcpip.is_some()
    {
        return false;
    }
    front.looks.iter().any(|look| {
        let Some(known) = look.confirmed_act else { return false };
        if CLASSES.get(usize::from(look.class)).is_none() { return false; }
        let act = stage_index(Some(known)) + 1;
        let Some(stage) = acts.iter().position(|&a| a == Some(act)) else { return true };
        !late && shots.iter().any(|(key, index, _)| {
            *index != stage && key.strip_prefix("select-").is_some_and(|name| name.eq_ignore_ascii_case(&look.name))
        })
    })
}

/// Keep the authored Act I background for an unselected, empty or Offline roster even
/// if the account starts with zero characters or all online heroes were staged elsewhere.
fn add_default_backdrop(specs: &mut Vec<StageSpec>) -> Result<(), String> {
    let act = stage_index(None) + 1;
    if specs.iter().any(|spec| spec.act == Some(act)) { return Ok(()); }
    let assets = Assets::load(Box::new(GameReader::new()?))?;
    let menu = stage3d::select_stage(&Tree::load(&assets, character_select::MENU_FILE)?)?;
    let authored = menu.act(act).ok_or("missing default Character Select camera")?;
    let (preset, act_eyes) = match specs.iter().find(|spec| spec.act.is_some()) {
        Some(select) => (select.preset.clone(), select.act_eyes.clone()),
        None => {
            let eyes: Vec<[f32; 3]> = (1..=5)
                .map(|a| menu.act(a).map(|s| s.camera.position).ok_or(format!("act {a}")))
                .collect::<Result<_, _>>()?;
            (menu.preset.into(), eyes)
        }
    };
    specs.push(StageSpec {
        name: format!("act{act}"),
        preset,
        act: Some(act),
        act_eyes,
        camera: Camera::from_stage(&authored.camera),
        heroes: vec![],
        biome: None,
        capture_offset: None,
        loaders: vec![d2r_render::world_host::frontend::CaptureLoader {
            view: 0,
            at: authored.position,
            yaw_degrees: authored.yaw_degrees,
            class: None,
        }],
    });
    Ok(())
}

/// Resolve the current roster every redraw, including when a portrait render is skipped.
fn lobby(opened: &mut Opened, views: &[LobbyView<'_>], swap: &wgpu::Texture, note: &mut LobbyNote) -> Result<LobbyFrame, String> {
    note.capture_stage = opened.scene.capture_stage().is_some();
    if !note.capture_stage {
        return Ok(LobbyFrame::default());
    }
    let mut captures = Vec::with_capacity(views.len());
    for v in views {
        let view = u32::try_from(v.view).map_err(|_| format!("lobby view {}", v.view))?;
        let slot = match v.who {
            LobbyWho::Own(name) => {
                let current = opened.roster.iter().find(|r| r.name.eq_ignore_ascii_case(name));
                let original = current.filter(|r| view == 0 && was_prebuilt(r, &opened.opened_roster));
                if let Some(original) = original {
                    let shot = format!("lobby-{}", original.name.to_ascii_lowercase());
                    opened.shots.iter().find(|s| s.0 == shot).and_then(|s| s.2)
                } else {
                    let (look, worn) = late_inputs(current);
                    if view != 0 || worn.is_empty() {
                        opened.scene.lobby_member_colored(view, look)?
                    } else {
                        opened.scene.lobby_member_confirmed(view, look, worn)?
                    }
                }
            }
            LobbyWho::Member { statstring, .. } => {
                let summary = d2_bnet::statstring::parse_chat(statstring).and_then(|c| c.summary);
                let look = summary.and_then(|s| Some((*CLASSES.get(usize::from(s.class))?, s.appearance, s.colors)));
                opened.scene.lobby_member_colored(view, look)?
            }
        };
        note.slots.push((v.view, slot));
        if let Some(slot) = slot {
            captures.push(LobbyCapture { view, slot, rect: v.rect });
        }
    }
    opened.scene.lobby_capture(&captures, swap)
}

fn root() -> PathBuf {
    std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

impl StageState {
    pub fn new() -> Self {
        Self { slot: Slot::Idle, failed_closer: None, receipt: None, first: None, lobby_note: None }
    }

    /// Character select is the first screen of the next open and shows this character's act (None: no
    /// selection, the default backdrop). The open then readies that stage first; the others follow at their
    /// first visit. Not called: every stage is readied in the open.
    pub fn first_shown(&mut self, selected: Option<ConfirmedAct>) {
        self.first = Some(stage_index(selected) + 1);
    }

    /// Starts the stage open on its thread with the roster's looks (once), at `extent`.
    pub fn want(&mut self, looks: &[Look], extent: [u32; 2]) {
        if off() || !matches!(self.slot, Slot::Idle) {
            return;
        }
        let _ = self.start_open(looks, extent, None);
    }

    /// An open or newly adopted stage follows the current confirmed roster on either device path.
    pub(super) fn sync_lobby_roster(&mut self, looks: &[Look]) {
        let Slot::Open { opened, .. } = &mut self.slot else { return };
        if !roster_matches(looks, &opened.roster) {
            opened.roster = roster(looks);
            opened.classes = looks.iter().map(|l| (l.name.clone(), l.class)).collect();
        }
    }

    pub(super) fn want_leased(&mut self, looks: &[Look], extent: [u32; 2],
        lease: &mut leased_open::Lease, scene: &leased_open::Borrow) -> Result<(), String> {
        if off() || !matches!(self.slot, Slot::Idle) { return Err("Stage disabled or not idle".into()); }
        let Owner::Realm(realm) = scene.owner else { return Err("Stage requires a realm generation".into()); };
        let open = leased_open::stage(lease, scene)?;
        let serial = open.cancellation().scene_serial();
        self.start_open(looks, extent, Some((open, Reservation {
            realm, serial, gpu: scene.device.clone(), retained: scene.immutable.clone()
        })))
    }

    fn start_open(&mut self, looks: &[Look], extent: [u32; 2],
        ticket: Option<(leased_open::StageOpen, Reservation)>) -> Result<(), String> {
        let established = d2r_render::world_host::extent::OUTPUT_EXTENT
            .get()
            .map(|_| d2r_render::world_host::extent::ext());
        let extent = super::resolve_stage_open_extent(
            extent,
            established,
            d2r_render::world_host::extent::rebase_extent,
        );
        let refused = ticket.as_ref().map(|(open, _)| open.cancellation());
        let (live, worn) = live_roster(looks);
        let roster = roster(looks);
        let classes: Vec<(String, u8)> = looks.iter().map(|l| (l.name.clone(), l.class)).collect();
        let first = self.first.take();
        let job = crate::worker_stack::builder("realm stage open").spawn(move || {
            let root = root();
            let t_specs = std::time::Instant::now();
            let stage_result = roster_specs(&root, &live, &worn).and_then(|(mut specs, shots)| {
                add_default_backdrop(&mut specs)?;
                Ok((specs, shots))
            });
            let specs_ms = t_specs.elapsed().as_secs_f64() * 1e3;
            let (specs, shots) = stage_result.map_err(|e| {
                if let Some((open, _)) = &ticket { open.cancellation().revoke_unclaimed(); }
                OpenFailure::BeforeHost(e)
            })?;
            eprintln!("d2r-client realm: stage specifications in {specs_ms:.0} ms (before scene open)");
            let create = specs.first().map_or(vec![], |s| s.heroes.iter().map(|h| h.hero.class.name.clone()).collect());
            let acts = specs.iter().map(|spec| spec.act).collect();
            d2r_render::world_host::frontend::first_shown(first.and_then(|act| specs.iter().position(|spec| spec.act == Some(act))));
            let (scene, reserved) = match ticket {
                Some((open, reserved)) => {
                    let cancel = open.cancellation();
                    let scene = open.open(root, extent, &specs).map_err(|e| {
                        cancel.revoke_unclaimed(); OpenFailure::Unverified(e)
                    })?;
                    (scene, Some(reserved))
                }
                None => (FrontendScene::open(root, crate::presentation::WORLD_BACKEND, extent, &specs).map_err(OpenFailure::Unverified)?, None),
            };
            Ok(Opened { scene, shots, acts, presented_roster_act: None, create, reserved, fault: None, content_fault: None, select_hero: None, opened_roster: roster.clone(), roster, fit: Default::default(), extent, resize_pending: false, resize_rejected: None, classes, preloaded: None })
        });
        match job {
            Ok(job) => {
                eprintln!("d2r-client realm: opening the 3D stage of the realm screens on its thread ({} characters, {extent:?})", looks.len());
                self.slot = Slot::Opening(job);
                Ok(())
            }
            Err(e) => {
                eprintln!("d2r-client realm: stage thread: {e} (UI over the cleared frame)");
                if let Some(cancel) = refused { cancel.revoke_unclaimed(); }
                self.slot = Slot::Failed;
                Err(e.to_string())
            }
        }
    }

    /// A finished open: true once, when the window must adopt the scene's device ([`Self::gpu`]).
    pub fn poll(&mut self) -> bool {
        if !matches!(&self.slot, Slot::Opening(job) if job.is_finished()) {
            return false;
        }
        let Slot::Opening(job) = std::mem::replace(&mut self.slot, Slot::Failed) else { return false };
        match job.join() {
            Ok(Ok(opened)) => {
                eprintln!("d2r-client realm: 3D stage open: stages {:?}", opened.scene.stage_names());
                self.slot = Slot::Open { opened: Box::new(opened), present: FramePresenter::default(), logged: false };
                true
            }
            Ok(Err(e)) => {
                match e {
                    OpenFailure::BeforeHost(e) => eprintln!("realm stage specifications: {e}"),
                    OpenFailure::Unverified(e) => {
                        eprintln!("realm stage open: {e}");
                        self.slot = Slot::Unverified(e);
                    }
                }
                false
            }
            Err(_) => {
                eprintln!("d2r-client realm: the stage open thread panicked (UI over the cleared frame)");
                self.slot = Slot::Unverified("stage open panicked".into());
                false
            }
        }
    }

    /// The open scene's instance, device, queue and presentation (for the window's surface and UI renderer).
    pub fn gpu(&self) -> Option<(wgpu::Instance, wgpu::Device, wgpu::Queue, d2r_render::display_hdr::Presentation)> {
        let Slot::Open { opened, .. } = &self.slot else { return None };
        let (i, d, q) = opened.scene.gpu();
        Some((i.clone(), d.clone(), q.clone(), opened.scene.presentation()))
    }

    /// The device adoption failed: the window stays on its own device and the stage closes.
    pub fn refuse(&mut self, why: &str) {
        if matches!(self.slot, Slot::Open { .. }) {
            eprintln!("d2r-client realm: stage surface refused: {why}");
            let slot = std::mem::replace(&mut self.slot, Slot::Failed);
            if let Err(e) = Self::retire_slot(slot) {
                self.slot = Slot::Unverified(e);
            }
        }
    }

    pub(super) fn opening(&self) -> bool {
        matches!(self.slot, Slot::Opening(_))
    }

    pub(super) fn can_resume_choice(&self) -> bool {
        self.receipt.is_none() && matches!(&self.slot, Slot::Open { opened, .. } if opened.fault.is_none())
    }

    pub fn is_open(&self) -> bool {
        matches!(self.slot, Slot::Open { .. })
    }

    pub(super) fn extent(&self) -> Option<[u32; 2]> {
        let Slot::Open { opened, .. } = &self.slot else { return None };
        Some(opened.extent)
    }

    pub(super) fn resize_pending(&self) -> bool {
        let Slot::Open { opened, .. } = &self.slot else { return false };
        opened.resize_pending
    }

    pub(super) fn resize_output(&mut self, want: [u32; 2]) -> d2r_render::world_frame::ResizeOutput {
        use d2r_render::world_frame::ResizeOutput;
        let Slot::Open { opened, .. } = &mut self.slot else { return ResizeOutput::Idle };
        if opened.extent == want {
            opened.resize_rejected = None;
            if opened.resize_pending {
                opened.resize_pending = false;
                let _ = opened.scene.resize_output(None, &mut |_, _| Ok(()));
            }
            return ResizeOutput::Idle;
        }
        if opened.resize_rejected == Some(want) {
            return ResizeOutput::Idle;
        }
        let out = opened.scene.resize_output(Some(want), &mut |_, _| Ok(()));
        match &out {
            ResizeOutput::Committed(ext) => {
                eprintln!("d2r-client realm: live stage resize {:?} -> {ext:?}", opened.extent);
                opened.extent = *ext;
                opened.resize_pending = false;
                opened.resize_rejected = None;
            }
            ResizeOutput::Pending => {
                opened.resize_pending = true;
            }
            ResizeOutput::Rejected(reason) => {
                eprintln!("d2r-client realm: live stage resize {:?} -> {want:?} rejected (keeping {:?}): {reason}", opened.extent, opened.extent);
                opened.resize_pending = false;
                opened.resize_rejected = Some(want);
            }
            ResizeOutput::Unsupported => {
                opened.resize_pending = false;
                opened.resize_rejected = Some(want);
            }
            ResizeOutput::Idle => {
                opened.resize_pending = false;
            }
        }
        out
    }

    /// The create menu can leave between paints. Its screen owner may report that edge here.
    pub fn leave_class_menu(&mut self) {
        if let Slot::Open { opened, .. } = &mut self.slot { opened.scene.leave_class_menu(); }
    }

    /// One stage frame into `swap` for `shown`; true when the swap image holds it (the UI then loads over it). The
    /// lobby composites its views' captures over what `swap` holds (LoadOp::Load, the rects only); true when one
    /// was drawn.
    pub fn frame(&mut self, shown: Shown<'_>, swap: &wgpu::Texture) -> bool {
        if !matches!(&shown, Shown::Create(_)) { self.leave_class_menu(); }
        if matches!(&shown, Shown::Lobby(_)) { self.lobby_note = Some(LobbyNote::default()); }
        let Slot::Open { opened, present, logged } = &mut self.slot else { return false };
        if let Shown::Lobby(views) = shown {
            opened.presented_roster_act = None;
            let note = self.lobby_note.get_or_insert_with(LobbyNote::default);
            note.open = true;
            let (drawn, error) = match lobby(opened, views, swap, note) {
                Ok(frame) => {
                    (note.refreshed, note.drawn) = (frame.refreshed, frame.drawn);
                    (frame.drawn != 0, frame.capture_error)
                }
                Err(error) => (false, Some(error)),
            };
            note.error.clone_from(&error);
            if let Some(error) = error {
                if !*logged {
                    eprintln!("d2r-client realm: lobby capture failed (logged once): {error}");
                    *logged = true;
                }
                note_fault(opened, error);
            }
            return drawn;
        }
        opened.presented_roster_act = None;
        let offline = matches!(&shown, Shown::Offline(_));
        let select = offline || matches!(&shown, Shown::Select(_));
        // loadperf build 8: the class of the selected character (the join preload below).
        let preload_class = match &shown {
            Shown::Select(who) | Shown::Offline(who) => Some(who.and_then(|(name, _)| opened.classes.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, class)| *class))),
            _ => None,
        };
        let pick = match shown {
            Shown::Select(who) | Shown::Offline(who) => {
                if offline || super::worker::lobby_appearance_refresh_on() {
                    let act = stage_index(who.and_then(|(_, act)| act)) + 1;
                    opened.acts.iter().position(|&a| a == Some(act)).map(|stage| {
                        let hero = match who {
                            None => None,
                            Some((name, _)) => {
                                let current = opened.roster.iter().find(|r| r.name.eq_ignore_ascii_case(name));
                                let unchanged = current.is_some_and(|r| was_prebuilt(r, &opened.opened_roster));
                                let prebuilt = unchanged.then(|| {
                                    let named = format!("select-{}", name.to_ascii_lowercase());
                                    opened.shots.iter().find(|shot| shot.1 == stage && shot.0 == named).and_then(|shot| shot.2)
                                }).flatten();
                                if prebuilt.is_some() {
                                    prebuilt
                                } else {
                                    let (look, worn) = late_inputs(current);
                                    let refreshed = if offline && !worn.is_empty() {
                                        opened.scene.select_hero_confirmed(stage, name, look, worn)
                                    } else {
                                        opened.scene.select_hero_colored(stage, name, look)
                                    };
                                    match refreshed {
                                        Ok(slot) => slot,
                                        Err(e) => {
                                            if !*logged {
                                                eprintln!("d2r-client realm: select hero refresh failed (logged once): {e}");
                                                *logged = true;
                                            }
                                            None
                                        }
                                    }
                                }
                            }
                        };
                        (stage, hero, None)
                    })
                } else {
                    select_shot(who, &opened.shots, &opened.acts)
                        .map(|(stage, hero)| (stage, hero, None))
                }
            }
            Shown::Create(class) => {
                let chosen = class.and_then(|c| CLASSES.get(usize::from(c))).and_then(|c| opened.create.iter().position(|h| h.eq_ignore_ascii_case(c)));
                opened.shots.iter().find(|s| s.0 == "create").map(|s| (s.1, None, chosen))
            }
            Shown::Lobby(_) | Shown::Other => None,
        };
        let Some((stage, hero, chosen)) = pick else { return false };
        opened.select_hero = hero.filter(|_| select);
        let select_empty = select && hero.is_none();
        let select_res = if select_empty {
            opened.scene.select_empty(stage)
        } else {
            opened.scene.select(stage, hero)
        };
        if let Err(e) = select_res {
            note_fault(opened, e.to_string());
            if !*logged {
                eprintln!("d2r-client realm: stage select: {e} (logged once)");
                *logged = true;
            }
            return false;
        }
        opened.scene.choose(chosen);
        let mut copied = false;
        let Opened { scene, fit, .. } = &mut **opened;
        let result = scene.frame(&mut |device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture| {
            copied = fit.present(present, device, queue, encoder, texture, swap);
        });
        match result {
            Ok(f) => {
                let presented = copied && f.presented;
                if presented && select {
                    opened.presented_roster_act = opened.acts.get(stage).copied().flatten();
                    // loadperf build 8 (stage-to-world hand-over): character select is on screen; what the next
                    // world needs whatever its act loads now (once per selection; off switches in the engine).
                    if opened.preloaded != preload_class {
                        opened.preloaded = preload_class;
                        d2r_render::world_host::client::preload_for_join(&root(), preload_class.flatten());
                    }
                }
                presented
            }
            Err(e) => {
                note_fault(opened, e.to_string());
                if !*logged {
                    eprintln!("d2r-client realm: stage frame failed (logged once): {e}");
                    *logged = true;
                }
                false
            }
        }
    }

    /// The last lobby frame since the previous call (None: no lobby frame was asked for).
    pub(super) fn take_lobby_note(&mut self) -> Option<LobbyNote> {
        self.lobby_note.take()
    }

    /// Read immediately after a successful frame. Lobby capture never counts as a roster frame.
    pub(super) fn presented_roster_act(&self) -> Option<u8> {
        let Slot::Open { opened, .. } = &self.slot else { return None };
        opened.presented_roster_act
    }

    /// The stage submits its own capture work before the caller's finished foreground.
    pub(super) fn submit_lobby_batch(&mut self, queue: &wgpu::Queue, over: wgpu::CommandBuffer,
        swap: &wgpu::Texture, views: &[LobbyView<'_>]) -> Result<bool, String> {
        let Slot::Open { opened, .. } = &mut self.slot else {
            queue.submit([over]); return Ok(false);
        };
        if opened.scene.gpu().2 != queue {
            let why = "Stage capture requested on a different queue";
            opened.fault.get_or_insert_with(|| why.into());
            return Err(why.into());
        }
        let drawn = self.frame(Shown::Lobby(views), swap);
        queue.submit([over]);
        Ok(drawn)
    }

    /// Whether the stage still holds a content fault (frames fail on an input it could not draw).
    #[allow(dead_code)] // join-bench --late reads it
    pub(super) fn content_fault(&self) -> Option<&str> {
        let Slot::Open { opened, .. } = &self.slot else { return None };
        opened.content_fault.as_deref()
    }

    /// The hero slot the last select frame drew (None: none, or not a select frame).
    #[allow(dead_code)] // join-bench --late reads it
    pub(super) fn select_hero(&self) -> Option<usize> {
        let Slot::Open { opened, .. } = &self.slot else { return None };
        opened.select_hero
    }

    fn check_plan() -> Result<(), String> {
        if d2r_render::world_host::generated::plan_open() {
            Err("a world plan remains open".into())
        } else {
            Ok(())
        }
    }

    fn retire_slot(slot: Slot) -> CloseResult {
        let adopted = matches!(&slot, Slot::Open { .. });
        let opened = match slot {
            Slot::Idle | Slot::Failed | Slot::Detached => return Self::check_plan().map(|_| None),
            Slot::Unverified(e) => return Err(e),
            Slot::Detaching(job) => return job.join().map_err(|_| "stage closer panicked")?,
            Slot::Open { opened, present, .. } => { drop(present); opened }
            Slot::Opening(job) => match job.join() {
                Ok(Ok(opened)) => Box::new(opened),
                Ok(Err(OpenFailure::BeforeHost(_))) => return Self::check_plan().map(|_| None),
                Ok(Err(OpenFailure::Unverified(e))) => return Err(e),
                Err(_) => return Err("stage open panicked".into()),
            },
        };
        let Opened { scene, reserved, fault, content_fault, fit, .. } = *opened;
        drop(fit);
        let Some(reserved) = reserved else {
            scene.close()?;
            Self::check_plan()?;
            return Err("retired Stage had no app lease".into());
        };
        // Feed every prior device refusal into actual device admission before it can reopen; a content fault
        // retires the stage as failed with a warning (the close still checks the device).
        let (prior, warning) = retire_prior(fault, content_fault, adopted);
        if let Some(w) = warning {
            eprintln!("{w}");
        }
        let closed = scene.close_leased(prior, reserved.serial, &reserved.gpu, &reserved.retained)?;
        Self::check_plan()?;
        Ok(Some(StageRetired { realm: reserved.realm, closed }))
    }

    pub(super) fn gateway_update_needed(&self, front: &super::Frontend, gateway: bool) -> bool {
        let Slot::Open { opened, .. } = &self.slot else { return false };
        gateway && missing_gateway_act(front, gateway, &opened.acts, &opened.shots, super::worker::lobby_appearance_refresh_on())
    }

    pub(super) fn start_gateway_refresh(&mut self) -> Result<(), StageRetireError> {
        if !self.is_open() || self.receipt.is_some() { return Err(StageRetireError::NotStarted); }
        self.start_closer(|slot| match slot {
            // The standalone window has no app lease and cannot produce a game handoff receipt.
            Slot::Open { opened, present, .. } if opened.reserved.is_none() => {
                drop(present);
                let Opened { scene, fit, fault, content_fault, .. } = *opened;
                drop(fit);
                finish_headless(fault, content_fault, || scene.close(), Self::check_plan)?;
                Ok(None)
            }
            other => Self::retire_slot(other),
        })
    }

    /// Same realm and device, new scene serial. Never advance the game handoff state.
    pub(super) fn finish_gateway_refresh(&mut self, realm: Option<&leased_open::Borrow>) -> Result<(), String> {
        if !matches!(self.slot, Slot::Detached) { return Err("gateway stage is still live".into()); }
        Self::check_plan()?;
        match (realm, self.receipt.as_ref()) {
            (Some(owner), Some(closed)) if owner.owner == closed.retired_owner()
                && Arc::ptr_eq(&owner.device, closed.device()) && Arc::ptr_eq(&owner.immutable, closed.immutable()) => {}
            (None, None) => {}
            _ => return Err("gateway stage close belongs to a different realm or device".into()),
        }
        self.receipt = None;
        self.first = None;
        self.lobby_note = None;
        self.slot = Slot::Idle;
        Ok(())
    }

    /// The caller has stopped frame dispatch and released its Gfx/surface for this window.
    pub(super) fn start_detach(&mut self) -> Result<(), StageRetireError> {
        self.start_closer(Self::retire_slot)
    }

    fn start_closer(&mut self, retire: fn(Slot) -> CloseResult) -> Result<(), StageRetireError> {
        if self.failed_closer.is_some() {
            return Err(StageRetireError::CloserUnavailable("closer disconnected".into()));
        }
        match &self.slot {
            Slot::Detaching(_) | Slot::Detached => return Ok(()),
            Slot::Unverified(e) => return Err(StageRetireError::Unverified(e.clone())),
            _ => {}
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let job = crate::worker_stack::builder("realm stage retire").spawn(move || {
            let slot = rx.recv().map_err(|_| "stage closer received no slot")?;
            retire(slot)
        }).map_err(|e| StageRetireError::CloserUnavailable(e.to_string()))?;
        let original = std::mem::replace(&mut self.slot, Slot::Detaching(job));
        if let Err(rejected) = tx.send(original) {
            // The receiver is gone. Keep the original host/job for terminal cleanup.
            let Slot::Detaching(failed) = std::mem::replace(&mut self.slot, rejected.0) else { unreachable!() };
            // No renderer was transferred. Retain the closer handle until terminal join.
            self.failed_closer = Some(failed);
            return Err(StageRetireError::CloserUnavailable("closer disconnected".into()));
        }
        Ok(())
    }

    pub(super) fn poll_detach(&mut self) -> std::task::Poll<Result<(), StageRetireError>> {
        use std::task::Poll;
        match &self.slot {
            Slot::Detached => return Poll::Ready(self.check_detached_plan()),
            Slot::Unverified(e) => return Poll::Ready(Err(StageRetireError::Unverified(e.clone()))),
            Slot::Detaching(job) if !job.is_finished() => return Poll::Pending,
            Slot::Detaching(_) => {}
            _ => return Poll::Ready(Err(StageRetireError::NotStarted)),
        }
        let Slot::Detaching(job) = std::mem::replace(&mut self.slot, Slot::Detached) else { unreachable!() };
        match job.join().unwrap_or_else(|_| Err("stage closer panicked".into())).and_then(|receipt| Self::check_plan().map(|_| receipt)) {
            Ok(receipt) => { self.receipt = receipt; Poll::Ready(Ok(())) },
            Err(e) => {
                self.slot = Slot::Unverified(e.clone());
                Poll::Ready(Err(StageRetireError::Unverified(e)))
            }
        }
    }

    pub(super) fn take_live_close(&mut self) -> Result<StageRetired, StageRetireError> {
        if !matches!(self.slot, Slot::Detached) { return Err(StageRetireError::NotStarted); }
        self.check_detached_plan()?;
        self.receipt.take().ok_or_else(|| StageRetireError::Unverified("no unconsumed live Stage close".into()))
    }

    fn check_detached_plan(&mut self) -> Result<(), StageRetireError> {
        Self::check_plan().map_err(|e| {
            self.receipt = None;
            self.slot = Slot::Unverified(e.clone());
            StageRetireError::Unverified(e)
        })
    }

    /// Only after the outer controller verifies the matching gameplay Drained, network join
    /// and realm-ready fences and drops the gameplay Gfx for its sole native window.
    pub(super) fn rearm_after_joined_game(&mut self) -> Result<(), StageRetireError> {
        if !matches!(self.slot, Slot::Detached) { return Err(StageRetireError::NotStarted); }
        self.check_detached_plan()?;
        if self.receipt.is_some() { return Err(StageRetireError::Unverified("previous Stage receipt not delivered".into())); }
        self.first = None;
        self.lobby_note = None;
        self.slot = Slot::Idle;
        Ok(())
    }

    /// Consume a plain, fully opened capture stage. No receipt or rearm is possible.
    /// Unexpected window state still goes through the window's checked retirement.
    pub(super) fn close_headless(mut self) -> Result<(), String> {
        match self.slot {
            Slot::Open { opened, present, .. }
                if opened.reserved.is_none() && self.receipt.is_none() && self.failed_closer.is_none() =>
            {
                drop(present);
                let Opened { scene, fit, fault, content_fault, .. } = *opened;
                drop(fit);
                finish_headless(fault, content_fault, || scene.close(), Self::check_plan)
            }
            _ => {
                self.close();
                match self.slot {
                    Slot::Unverified(e) => Err(e),
                    _ => Err("headless disposal requires an open, unleased Stage".into()),
                }
            }
        }
    }

    /// Terminal disposal may block. It never certifies a same-process reentry.
    pub fn close(&mut self) {
        self.receipt = None;
        self.first = None;
        self.lobby_note = None;
        if let Err(e) = Self::retire_slot(std::mem::replace(&mut self.slot, Slot::Detached)) {
            eprintln!("d2r-client realm: stage retirement: {e}");
            self.slot = Slot::Unverified(e);
        }
        if let Some(job) = self.failed_closer.take() {
            let _ = job.join();
        }
    }
}

/// The realm window's stage of `looks` on the shared app device,
/// opened, drawn and closed on the calling thread. No window and no realm session; the specs, the ticket role and
/// the checked close are the window's.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
pub(crate) struct BenchStage {
    scene: FrontendScene,
    serial: u64,
    shots: Vec<Shot>,
    acts: Vec<Option<u8>>,
    present: FramePresenter,
    /// The shown character's MCP class, and whether the join preload was started (as `StageState::frame` does).
    class: Option<u8>,
    preloaded: bool,
}

#[cfg_attr(not(windows), allow(dead_code))] // only the Windows join bench calls it
impl BenchStage {
    pub(crate) fn open(looks: &[Look], extent: [u32; 2], gpu: &Arc<AppGpu>, retained: &Arc<ImmutableRetention>) -> Result<Self, String> {
        use d2r_render::world_host::app_device::Host;
        let (live, worn) = live_roster(looks);
        let root = root();
        let (mut specs, shots) = roster_specs(&root, &live, &worn)?;
        add_default_backdrop(&mut specs)?;
        let acts = specs.iter().map(|spec| spec.act).collect();
        let ticket = gpu.reserve(retained, Host::Stage)?;
        let serial = ticket.cancellation().scene_serial();
        let extent = super::stage_render_extent(extent);
        let scene = FrontendScene::open_leased(root, crate::presentation::WORLD_BACKEND, extent, &specs, ticket)?;
        Ok(Self { scene, serial, shots, acts, present: FramePresenter::default(), class: looks.first().map(|l| l.class), preloaded: false })
    }

    /// One character select frame of `who` into `swap`; true when the swap image holds it.
    pub(crate) fn frame(&mut self, who: &str, swap: &wgpu::Texture) -> Result<bool, String> {
        let (stage, hero) = select_shot(Some((who, None)), &self.shots, &self.acts).ok_or("no select stage for the default act")?;
        self.scene.select(stage, hero)?;
        self.scene.choose(None);
        let (mut copied, present) = (false, &mut self.present);
        let f = self.scene.frame(&mut |device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture| {
            copied = present.present(device, queue, encoder, texture, swap).is_some();
        })?;
        let presented = copied && f.presented;
        if presented && !std::mem::replace(&mut self.preloaded, true) {
            d2r_render::world_host::client::preload_for_join(&root(), self.class);
        }
        Ok(presented)
    }

    /// The window's checked stage close: the app device is free for the world ticket afterwards.
    pub(crate) fn close(self, gpu: &Arc<AppGpu>, retained: &Arc<ImmutableRetention>) -> Result<(), String> {
        let Self { scene, serial, present, .. } = self;
        drop(present);
        scene.close_leased(Ok(()), serial, gpu, retained)?;
        Self::check()
    }

    fn check() -> Result<(), String> {
        StageState::check_plan()
    }
}

#[cfg(test)]
mod headless_tests {
    use super::*;

    #[test]
    fn a_plain_stage_drains_once_before_checking_the_plan() {
        let calls = std::cell::RefCell::new(Vec::new());
        let result = finish_headless(
            None, None,
            || { calls.borrow_mut().push("close"); Ok(()) },
            || { calls.borrow_mut().push("plan"); Ok(()) },
        );
        assert_eq!(calls.into_inner(), ["close", "plan"]);
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn scene_and_plan_failures_survive_individually_and_together() {
        for (closed, plan, expected) in [
            (Err("drain failed".into()), Ok(()), "drain failed"),
            (Ok(()), Err("plan open".into()), "plan open"),
            (Err("drain failed".into()), Err("plan open".into()), "drain failed; plan open"),
        ] {
            assert_eq!(finish_headless(None, None, || closed, || plan).unwrap_err(), expected);
        }
    }

    #[test]
    fn frame_faults_still_drain_and_fail_the_capture() {
        let result = finish_headless(
            Some("device lost".into()), Some("render input: clip".into()),
            || Err("drain failed".into()), || Err("plan open".into()),
        );
        assert_eq!(result.unwrap_err(), "device lost; render input: clip; drain failed; plan open");
        assert!(finish_headless(Some("device lost".into()), None, || Ok(()), || Ok(())).is_err());
        assert!(finish_headless(None, Some("render input: clip".into()), || Ok(()), || Ok(())).is_err());
    }

    #[test]
    fn opening_stage_terminal_results_never_allow_resume() {
        for failure in [Some(OpenFailure::BeforeHost("refused".into())),
                        Some(OpenFailure::Unverified("device".into())), None] {
            let mut stage = StageState::new();
            stage.slot = Slot::Opening(std::thread::spawn(move || {
                Err(failure.expect("simulated open panic"))
            }));
            assert!(stage.opening() && !stage.can_resume_choice());
            while stage.opening() {
                assert!(!stage.poll());
                std::thread::yield_now();
            }
            assert!(matches!(stage.slot, Slot::Failed | Slot::Unverified(_)));
            assert!(!stage.can_resume_choice());
        }
    }

    #[test]
    fn missing_or_unverified_stages_fail_closed() {
        for slot in [Slot::Idle, Slot::Failed, Slot::Detached] {
            let mut stage = StageState::new();
            stage.slot = slot;
            assert!(stage.close_headless().is_err());
        }
        let mut stage = StageState::new();
        stage.slot = Slot::Unverified("refused".into());
        assert!(matches!(stage.start_detach(), Err(StageRetireError::Unverified(_))));
        assert!(stage.take_live_close().is_err());
        assert_eq!(stage.close_headless(), Err("refused".into()));
    }
}

#[cfg(test)]
mod retire_tests {
    use super::*;

    const CLIP: &str = "render input: map actor: clip hth_townneutral not loaded";

    #[test]
    fn a_missing_clip_is_a_content_fault_and_device_errors_are_not() {
        assert!(is_content_fault(CLIP));
        assert!(is_content_fault("render input: zero-area plane quad (x); not drawn"));
        for e in ["Stage capture requested on a different queue", "wgpu: device lost", "realm: stage 3 of 2", "Stage queue completion missing after wait: timeout"] {
            assert!(!is_content_fault(e), "{e}");
        }
    }

    /// The MadWars join: the select stage failed to draw (content fault), the game join retired it. The
    /// retirement passes Ok into device admission with a warning, so the join continues into the game.
    #[test]
    fn a_failed_lobby_stage_still_lets_the_join_retire_and_continue() {
        let (prior, warning) = retire_prior(None, Some(CLIP.into()), true);
        assert_eq!(prior, Ok(()));
        let w = warning.expect("a logged warning");
        assert!(w.contains("warning") && w.contains("retires as failed") && w.ends_with(CLIP), "{w}");
        // A clean stage: no warning.
        assert_eq!(retire_prior(None, None, true), (Ok(()), None));
    }

    #[test]
    fn device_and_lifecycle_faults_stay_unverified() {
        let device = "Stage capture requested on a different queue".to_string();
        assert_eq!(retire_prior(Some(device.clone()), None, true), (Err(device.clone()), None));
        // a device fault wins over a content fault; no warning, the error is the device's
        assert_eq!(retire_prior(Some(device.clone()), Some(CLIP.into()), true), (Err(device), None));
        assert_eq!(retire_prior(None, Some(CLIP.into()), false).0, Err("Stage was never adopted".to_string()));
        assert_eq!(retire_prior(None, None, false).0, Err("Stage was never adopted".to_string()));
    }

    #[test]
    fn rearm_and_close_clear_stale_stage_hints_and_lobby_notes() {
        let mut stage = StageState::new();
        stage.first_shown(ConfirmedAct::from_world_index(2));
        stage.lobby_note = Some(LobbyNote { open: true, drawn: 2, ..Default::default() });
        stage.slot = Slot::Detached;
        stage.rearm_after_joined_game().expect("rearm from clean Detached");
        assert!(matches!(stage.slot, Slot::Idle));
        assert_eq!(stage.first, None);
        assert_eq!(stage.lobby_note, None);

        stage.first_shown(ConfirmedAct::from_world_index(4));
        stage.lobby_note = Some(LobbyNote { open: true, drawn: 1, ..Default::default() });
        stage.close();
        assert_eq!(stage.first, None);
        assert_eq!(stage.lobby_note, None);
    }
}

#[cfg(all(test, windows))]
#[path = "tests/preview_entry.rs"]
mod preview_entry;
