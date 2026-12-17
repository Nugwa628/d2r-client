//! Opt-in timing owned by the one realm command that committed the entry.

use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Route {
    NamedJoin,
    PrivatePlay,
}

#[derive(Debug)]
struct Stamp {
    entry: u64,
    route: Route,
    committed: Instant,
}

/// Move with the actual UI command, never as a parallel FIFO or a game-name lookup.
#[derive(Debug)]
pub struct Commit(Stamp);

/// The MCP request returned an accepted ticket. BNCS may still refuse the handoff.
pub(super) struct Accepted(Stamp);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Boundary {
    Commit,
    McpAccepted,
    #[cfg(d2r_world_host)]
    Attached { worker: u64, session: u64 },
    #[cfg(d2r_world_host)]
    Frame { worker: u64, session: u64, world: u64, event: FrameEvent },
    #[cfg(not(d2r_world_host))]
    SplitSpawned,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Record {
    entry: u64,
    route: Route,
    boundary: Boundary,
    elapsed_us: u128,
}

impl std::fmt::Display for Record {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let route = match self.route { Route::NamedJoin => "named_join", Route::PrivatePlay => "private_play" };
        let event = match self.boundary {
            Boundary::Commit => "commit",
            Boundary::McpAccepted => "mcp_accepted",
            #[cfg(d2r_world_host)]
            Boundary::Attached { .. } => "presenter_attached",
            #[cfg(d2r_world_host)]
            Boundary::Frame { event, .. } => match event {
                FrameEvent::Bound => "world_bound",
                FrameEvent::Present => "first_world_present",
                FrameEvent::Playable => "first_playable",
            },
            #[cfg(not(d2r_world_host))]
            Boundary::SplitSpawned => "split_spawned",
        };
        write!(out, "ENTRYTIMING v=1 pid={} entry={} route={} event={} elapsed_us={}",
            std::process::id(), self.entry, route, event, self.elapsed_us)?;
        #[cfg(d2r_world_host)]
        if let Boundary::Attached { worker, session } = self.boundary {
            write!(out, " worker_generation={worker} session={session}")?;
        }
        #[cfg(d2r_world_host)]
        if let Boundary::Frame { worker, session, world, .. } = self.boundary {
            write!(out, " worker_generation={worker} session={session} cast_world={world}")?;
        }
        Ok(())
    }
}

impl Stamp {
    fn record(&self, boundary: Boundary, at: Instant) -> Record {
        Record { entry: self.entry, route: self.route, boundary, elapsed_us: at.duration_since(self.committed).as_micros() }
    }

    fn emit(&self, boundary: Boundary, at: Instant) {
        let _ = writeln!(std::io::stderr().lock(), "{}", self.record(boundary, at));
    }
}

fn allocate(enabled: bool, next: &AtomicU64) -> Option<u64> {
    if !enabled {
        return None;
    }
    next.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1)).ok()
}

pub(super) fn commit(route: Route) -> Option<Commit> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let enabled = *ENABLED.get_or_init(|| std::env::var_os("D2R_ENTRY_TIMING").is_some_and(|value| value == "1"));
    let entry = allocate(enabled, &NEXT)?;
    let committed = Instant::now();
    let stamp = Stamp { entry, route, committed };
    stamp.emit(Boundary::Commit, committed);
    Some(Commit(stamp))
}

impl Commit {
    pub(super) fn mcp_accepted(self) -> Accepted {
        self.0.emit(Boundary::McpAccepted, Instant::now());
        Accepted(self.0)
    }
}

impl Accepted {
    #[cfg(d2r_world_host)]
    pub(super) fn attached(self, worker: u64, session: u64) -> Attached {
        self.0.emit(Boundary::Attached { worker, session }, Instant::now());
        Attached { stamp: self.0, worker, session, milestones: Milestones::default(), opening: None, world: None }
    }

    #[cfg(not(d2r_world_host))]
    pub(super) fn split_spawned(self) {
        self.0.emit(Boundary::SplitSpawned, Instant::now());
    }
}

#[cfg(d2r_world_host)]
#[derive(Clone, Copy)]
pub(crate) struct WorldFrame {
    pub world_id: u64,
    pub spawn_era: u64,
    pub surface_epoch: u64,
    pub resident_avatar: bool,
}

#[cfg(d2r_world_host)]
pub(crate) struct PresentedFrame {
    pub world: WorldFrame,
    pub current_surface: bool,
    pub uncovered: bool,
    pub natural_gate: bool,
    pub normal_input: bool,
}

#[cfg(d2r_world_host)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameEvent { Bound, Present, Playable }

#[cfg(d2r_world_host)]
#[derive(Default)]
struct Milestones {
    world: Option<u64>,
    playable: bool,
    bypassed: bool,
}

#[cfg(d2r_world_host)]
impl Milestones {
    fn presented(&mut self, frame: PresentedFrame, mut emit: impl FnMut(FrameEvent)) {
        if !frame.current_surface || frame.world.world_id == 0 || self.playable {
            return;
        }
        match self.world {
            Some(world) if world != frame.world.world_id => {
                // A different scene cannot complete the first scene's measurement.
                self.bypassed = true;
                return;
            }
            Some(_) => {}
            None => {
                self.world = Some(frame.world.world_id);
                emit(FrameEvent::Bound);
                emit(FrameEvent::Present);
            }
        }
        self.bypassed |= frame.uncovered && !frame.natural_gate;
        if frame.uncovered && frame.natural_gate && frame.normal_input && frame.world.resident_avatar && !self.bypassed {
            self.playable = true;
            emit(FrameEvent::Playable);
        }
    }
}

#[cfg(d2r_world_host)]
pub(crate) struct Attached {
    stamp: Stamp,
    worker: u64,
    session: u64,
    milestones: Milestones,
    opening: Option<WorldTrace>,
    world: Option<WorldTrace>,
}

#[cfg(d2r_world_host)]
impl Attached {
    pub(crate) fn world_started(&mut self) -> Option<WorldTrace> {
        if self.milestones.world.is_some() {
            self.milestones.bypassed = true;
        }
        self.world = None;
        self.opening = WorldTrace::begin();
        self.opening.clone()
    }

    pub(crate) fn world_adopted(&mut self) {
        self.world = self.opening.take().filter(|world| world.opened_after_era.get().is_some());
        if let Some(world) = &self.world {
            world_mark(world.id, "world_host_adopt", "window", Instant::now());
        }
    }

    pub(crate) fn observing_world(&self) -> bool { self.world.is_some() && !self.milestones.playable }

    pub(crate) fn world_frame(&self, spawn_era: u64, surface_epoch: u64, resident_avatar: bool) -> Option<WorldFrame> {
        let world = self.world.as_ref()?;
        Some(WorldFrame {
            world_id: world.id, spawn_era: world.current_spawn_era(spawn_era), surface_epoch, resident_avatar,
        })
    }

    pub(crate) fn presented(&mut self, frame: PresentedFrame, at: Instant) {
        let (worker, session, world) = (self.worker, self.session, frame.world.world_id);
        self.milestones.presented(frame, |event| {
            if event == FrameEvent::Playable {
                world_mark(world, "playable_release", "natural", at);
            }
            self.stamp.emit(Boundary::Frame { worker, session, world, event }, at);
        });
    }
}

// Scene evidence for the entry trace. These are the reserved scene-level CASTPHASE rows.
#[cfg(d2r_world_host)]
static WORLD_CLOCK: OnceLock<Instant> = OnceLock::new();

#[cfg(d2r_world_host)]
#[derive(Clone)]
pub(crate) struct WorldTrace {
    id: u64,
    opened_after_era: std::sync::Arc<OnceLock<u64>>,
}

#[cfg(d2r_world_host)]
impl WorldTrace {
    fn begin() -> Option<Self> {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let enabled = *ENABLED.get_or_init(|| std::env::var_os("D2R_CAST_PHASE_TRACE").is_some_and(|v| v == "1"));
        let id = allocate(enabled, &NEXT)?;
        WORLD_CLOCK.get_or_init(Instant::now);
        world_mark(id, "world_begin", "-", Instant::now());
        Some(Self { id, opened_after_era: Default::default() })
    }

    // Sample the outgoing era after the previous host's existing close fence and before the actual opener.
    pub(crate) fn around_open<T>(&self, previous_era: u64, open: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        world_mark(self.id, "world_open_start", "-", Instant::now());
        let result = open();
        if result.is_ok() {
            let _ = self.opened_after_era.set(previous_era);
        }
        world_mark(self.id, "world_open_done", if result.is_ok() { "ok" } else { "failed" }, Instant::now());
        result
    }

    fn current_spawn_era(&self, current: u64) -> u64 {
        if self.opened_after_era.get().is_some_and(|before| *before < current) { current } else { 0 }
    }
}

#[cfg(d2r_world_host)]
fn world_mark(id: u64, event: &'static str, detail: &'static str, at: Instant) {
    if let Some(elapsed) = WORLD_CLOCK.get().and_then(|zero| at.checked_duration_since(*zero)) {
        let _ = writeln!(std::io::stderr().lock(),
            "CASTPHASE v=1 pid={} world={id} origin={id} item=0 us={} event={event} detail={detail}",
            std::process::id(), elapsed.as_micros());
    }
}
