//! Unattended single-launch full connected session loop driver
//! for `d2r-client realm` (`D2R_REALM_LOOP=<dir>`).
//!
//! Capture the full live realm loop as swapchain PNGs in one launch.
//! 1. Character Select (3D campfire + equipped roster) -> `01-select-initial.png`
//! 2. Game 1 (`Private Play` Normal on `MovePaladin`): live world -> `ESC -> BESTIARY` (`skeleton1`, Hell + TZ 96,
//!    attack anim + 3D orbit) -> `Return to Game` -> Inventory responsiveness -> `ESC -> SAVE AND EXIT`
//! 3. Post-Exit Character Select (campfire + equipped roster restored) -> `02-select-return.png`
//! 4. `CREATE NEW` Character Creation (3D class stage) -> `03-create.png`
//! 5. `LOBBY` (`Join Game` + live chat + 3D portrait/lineup -> `04-lobby-join.png`; `Create Game` -> `05-lobby-create.png`)
//! 6. Rejoin `Game 2` from Lobby `Create Game`: live world + Inventory + Shako hover -> `Save and Exit` -> `06-lobby-return.png` -> clean exit 0.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use d2r_ui::frontend::character_create::{CreateEvent, NewCharacter};
use d2r_ui::frontend::character_select::SelectEvent;
use d2r_ui::frontend::lobby::{LobbyEvent, TAB_CREATE};

use super::stage::LobbyNote;
use super::{Frontend, Screen};

const ENV: &str = "D2R_REALM_LOOP";
const CREATE_ENV: &str = "D2R_REALM_LOOP_CREATE";

/// Opt-in character creation target (`D2R_REALM_LOOP_CREATE=<class>:<name>`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct CreateTarget {
    class: u8,
    name: String,
}

impl CreateTarget {
    fn parse(text: &str) -> Result<Self, String> {
        let (class_raw, name_raw) = text
            .trim()
            .split_once(':')
            .ok_or_else(|| format!("{CREATE_ENV}: expected <class>:<name>, not {text:?}"))?;
        let class = match class_raw.trim().to_ascii_lowercase().as_str() {
            "0" | "amazon" | "ama" => 0,
            "1" | "sorceress" | "sor" => 1,
            "2" | "necromancer" | "nec" => 2,
            "3" | "paladin" | "pal" => 3,
            "4" | "barbarian" | "bar" => 4,
            "5" | "druid" | "dru" => 5,
            "6" | "assassin" | "ass" => 6,
            other => return Err(format!("{CREATE_ENV}: unsupported classic class {other:?}")),
        };
        let name = name_raw.trim();
        if name.len() < 2 || name.len() > 15 || !name.bytes().all(|b| b.is_ascii_alphabetic() || matches!(b, b'-' | b'_')) {
            return Err(format!("{CREATE_ENV}: invalid character name {name:?}"));
        }
        Ok(Self { class, name: name.to_string() })
    }

    fn from_env() -> Option<Self> {
        let raw = std::env::var(CREATE_ENV).ok().filter(|v| !v.trim().is_empty())?;
        match Self::parse(&raw) {
            Ok(target) => Some(target),
            Err(err) => {
                eprintln!("REALM_LOOP: {err}");
                None
            }
        }
    }
}

const G1_SCRIPT: &str = "up:2.5,pause:1.2,bestiary:6.0:0,bestiary:2.5:1,optclose:1.5,inv:1.5,hovereq:2.0:1,close:0.8,saveexit:1.5";
const G2_SCRIPT: &str = "up:2.5,inv:1.5,hovereq:2.0:1,close:0.8,saveexit:1.5";

pub(super) fn enabled() -> bool {
    std::env::var_os(ENV).is_some_and(|v| !v.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    WaitInitialSelect,
    WaitCreateSubmit,
    WaitCreatedSelect,
    WaitDiffModal,
    WaitReturnSelect,
    WaitCreate,
    WaitLobbyJoin,
    WaitLobbyChat,
    WaitLobbyCreate,
    WaitGame2Return,
    WaitSelectChar2,
    WaitGame3Return,
    Done,
}

pub(super) struct RealmLoop {
    dir: PathBuf,
    phase: Phase,
    since: Option<Instant>,
    started: Instant,
    game2_name: String,
    create_target: Option<CreateTarget>,
    pending_dump: Option<PathBuf>,
    dumped: bool,
    probe: LobbyProbe,
}

/// The Lobby phases' state line: what the frontend waits for and what the window drew since the last line.
#[derive(Default)]
struct LobbyProbe {
    started: Option<Instant>,
    printed: Option<Instant>,
    shot: bool,
    ticks: u32,
    draws: u32,
    lobby_draws: u32,
    with_views: u32,
    refreshed: u32,
    last: Option<(Option<usize>, LobbyNote)>,
}

impl LobbyProbe {
    const EVERY: Duration = Duration::from_secs(3);
    const SHOT_AFTER: Duration = Duration::from_secs(5);

    fn note(&mut self, screen: Screen, views: Option<usize>, note: Option<LobbyNote>) {
        self.draws += 1;
        if screen != Screen::Lobby {
            return;
        }
        self.lobby_draws += 1;
        self.with_views += u32::from(views.is_some());
        let note = note.unwrap_or_default();
        self.refreshed += u32::from(note.refreshed.is_some());
        self.last = Some((views, note));
    }

    /// The state line when one is due (then the counters restart).
    fn line(&mut self, now: Instant, phase: Phase, front: &Frontend, stage_open: bool, returning: bool) -> Option<String> {
        let started = *self.started.get_or_insert(now);
        self.ticks += 1;
        if self.printed.is_some_and(|t| now.duration_since(t) < Self::EVERY) || now.duration_since(started) < Self::EVERY {
            return None;
        }
        self.printed = Some(now);
        let chosen = front.chosen.and_then(|i| front.rows.get(i)).map(|(r, _)| r.name.as_str());
        let line = format!(
            "REALM_LOOP: probe {phase:?} +{:.1} s screen={:?} busy={} returning={returning} stage_open={stage_open} \
             channel={:?} chosen={chosen:?} rows={} members={} games={} notice={:?} split={:?} figures={} | \
             ticks={} draws={} lobby_draws={} with_views={} refreshed={} last={:?}",
            now.duration_since(started).as_secs_f32(),
            front.screen,
            front.busy,
            front.channel,
            front.rows.len(),
            front.lobby_ext.members.len(),
            front.games.len(),
            front.notice.as_ref().map(|m| &m.prompt),
            front.lobby.members.capture_split,
            front.lobby.members.figures.len(),
            self.ticks,
            self.draws,
            self.lobby_draws,
            self.with_views,
            self.refreshed,
            self.last,
        );
        (self.ticks, self.draws, self.lobby_draws, self.with_views, self.refreshed) = (0, 0, 0, 0, 0);
        Some(line)
    }

    fn shot_due(&mut self, now: Instant) -> bool {
        let due = !self.shot && self.started.is_some_and(|t| now.duration_since(t) >= Self::SHOT_AFTER);
        self.shot |= due;
        due
    }
}

impl RealmLoop {
    pub(super) fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os(ENV).filter(|v| !v.is_empty())?);
        let _ = std::fs::create_dir_all(&dir);
        let driver = Self::new(dir);
        eprintln!("REALM_LOOP: armed dir={} game2={}", driver.dir.display(), driver.game2_name);
        Some(driver)
    }

    fn new(dir: PathBuf) -> Self {
        Self::with_create(dir, CreateTarget::from_env())
    }

    fn with_create(dir: PathBuf, create_target: Option<CreateTarget>) -> Self {
        let mut seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x517cc1b7, |d| d.as_nanos() as u64)
            | 1;
        let suffix: String = (0..6)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (b'a' + (seed % 26) as u8) as char
            })
            .collect();
        let game2_name = format!("mf78{suffix}");
        Self {
            dir,
            phase: Phase::WaitInitialSelect,
            since: None,
            started: Instant::now(),
            game2_name,
            create_target,
            pending_dump: None,
            dumped: false,
            probe: LobbyProbe::default(),
        }
    }

    /// Pick the newly created character when active, else `D2R_REALM_LOOP_CHAR`, else `MovePaladin`, else slot 3 or 0.
    fn pick_char(&self, front: &Frontend) -> Option<usize> {
        if let Some(target) = &self.create_target
            && let Some(idx) = front.rows.iter().position(|(r, _)| r.name.eq_ignore_ascii_case(&target.name))
        {
            return Some(idx);
        }
        if let Ok(want) = std::env::var("D2R_REALM_LOOP_CHAR")
            && !want.trim().is_empty()
            && let Some(idx) = front.rows.iter().position(|(r, _)| r.name.eq_ignore_ascii_case(want.trim()))
        {
            return Some(idx);
        }
        front
            .rows
            .iter()
            .position(|(r, _)| r.name.eq_ignore_ascii_case("MovePaladin"))
            .or_else(|| (front.rows.len() > 3).then_some(3))
            .or_else(|| (!front.rows.is_empty()).then_some(0))
    }

    fn g1_script() -> String {
        std::env::var("D2R_REALM_LOOP_G1").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| G1_SCRIPT.to_string())
    }

    fn g2_script() -> String {
        std::env::var("D2R_REALM_LOOP_G2").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| G2_SCRIPT.to_string())
    }

    fn skip_create() -> bool {
        std::env::var("D2R_REALM_LOOP_SKIP_CREATE").is_ok_and(|v| v.trim() == "1")
    }

    fn char2_name() -> Option<String> {
        std::env::var("D2R_REALM_LOOP_CHAR2").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    fn g3_script() -> String {
        std::env::var("D2R_REALM_LOOP_G3").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| G2_SCRIPT.to_string())
    }

    fn pick_char2(&self, front: &Frontend) -> Option<usize> {
        let want = Self::char2_name()?;
        front
            .rows
            .iter()
            .position(|(r, _)| r.name.eq_ignore_ascii_case(&want))
            .or_else(|| {
                let first = self.pick_char(front);
                front.rows.iter().enumerate().find(|(i, (r, _))| Some(*i) != first && !(r.hardcore && r.dead)).map(|(i, _)| i)
            })
    }

    pub(super) fn take_dump(&mut self) -> Option<PathBuf> {
        self.pending_dump.take()
    }

    /// One window redraw that reached the stage: the Lobby's capture views (None: none) and its stage frame.
    pub(super) fn note_draw(&mut self, screen: Screen, views: Option<usize>, note: Option<LobbyNote>) {
        if matches!(self.phase, Phase::WaitLobbyJoin | Phase::WaitLobbyChat | Phase::WaitLobbyCreate) {
            self.probe.note(screen, views, note);
        }
    }

    pub(super) fn tick(&mut self, front: &mut Frontend, stage_open: bool, returning: bool) {
        if self.phase == Phase::Done {
            return;
        }
        if self.started.elapsed() > Duration::from_secs(240) {
            eprintln!("REALM_LOOP: safety timeout in phase {:?} screen={:?} busy={}", self.phase, front.screen, front.busy);
            front.exit = true;
            self.phase = Phase::Done;
            return;
        }
        // A closed realm session cannot bring the next step back: the run ends with the close notice instead of
        // waiting for the safety timeout on a screen that never changes.
        if front.screen == Screen::Closed {
            eprintln!("REALM_LOOP: the realm session closed in phase {:?}: {:?}", self.phase, front.status);
            front.exit = true;
            self.phase = Phase::Done;
            return;
        }
        if self.pending_dump.is_some() {
            return;
        }
        let now = Instant::now();
        if matches!(self.phase, Phase::WaitLobbyJoin | Phase::WaitLobbyChat | Phase::WaitLobbyCreate) {
            if let Some(line) = self.probe.line(now, self.phase, front, stage_open, returning) {
                eprintln!("{line}");
            }
            if self.probe.shot_due(now) {
                self.pending_dump = Some(self.dir.join("03b-lobby-probe.png"));
                return;
            }
        }
        match self.phase {
            Phase::WaitInitialSelect => {
                if front.screen == Screen::Select && !front.busy && stage_open {
                    if let Some(target) = self.create_target.clone() {
                        let exists = front.rows.iter().any(|(r, _)| r.name.eq_ignore_ascii_case(&target.name));
                        if !exists {
                            eprintln!(
                                "REALM_LOOP: opening Create for class={} name={:?} (rows={})",
                                target.class,
                                target.name,
                                front.rows.len()
                            );
                            front.on_select(SelectEvent::Create);
                            front.create.class = Some(target.class);
                            front.create.name.set_text(&target.name);
                            self.phase = Phase::WaitCreateSubmit;
                            self.since = None;
                            self.dumped = false;
                            return;
                        }
                    }
                    if front.rows.is_empty() {
                        return;
                    }
                    if let Some(idx) = self.pick_char(front) {
                        front.select.selected = Some(idx);
                    }
                    let since = *self.since.get_or_insert(now);
                    if since.elapsed() >= Duration::from_millis(2500) {
                        if !self.dumped {
                            eprintln!(
                                "REALM_LOOP: 01-select-initial rows={} selected={:?} looks={}",
                                front.rows.len(),
                                front.select.selected,
                                front.looks.len()
                            );
                            self.pending_dump = Some(self.dir.join("01-select-initial.png"));
                            self.dumped = true;
                            return;
                        }
                        let g1 = Self::g1_script();
                        crate::presentation::arm_realm_hand(&g1, "g1-");
                        let diff: u8 = std::env::var("D2R_REALM_LOOP_DIFFICULTY")
                            .ok()
                            .and_then(|v| v.trim().parse().ok())
                            .map(|d: u8| d.min(2))
                            .unwrap_or(0);
                        if std::env::var("D2R_REALM_LOOP_DIFF_SHOT").is_ok_and(|v| v.trim() == "1") {
                            if let Some(idx) = self.pick_char(front) {
                                front.on_select(SelectEvent::Play(idx));
                                eprintln!("REALM_LOOP: opened Difficulty Modal for idx={idx}");
                            }
                            self.phase = Phase::WaitDiffModal;
                            self.since = None;
                            self.dumped = false;
                            return;
                        }
                        if let Some(idx) = self.pick_char(front) {
                            front.on_select(SelectEvent::Play(idx));
                            front.resolve_play_difficulty(Some(diff));
                            eprintln!("REALM_LOOP: launching Game 1 (Private Play diff={diff}, idx={idx})");
                        }
                        self.phase = Phase::WaitReturnSelect;
                        self.since = None;
                        self.dumped = false;
                    }
                }
            }
            Phase::WaitCreateSubmit => {
                if front.screen == Screen::Create && !front.busy {
                    let Some(target) = self.create_target.clone() else {
                        self.phase = Phase::WaitInitialSelect;
                        return;
                    };
                    let since = *self.since.get_or_insert(now);
                    if since.elapsed() >= Duration::from_millis(1200) {
                        if !self.dumped {
                            eprintln!(
                                "REALM_LOOP: 01a-create-submit class={} name={:?}",
                                target.class, target.name
                            );
                            self.pending_dump = Some(self.dir.join("01a-create-submit.png"));
                            self.dumped = true;
                            return;
                        }
                        front.on_create(CreateEvent::Create(NewCharacter {
                            name: target.name.clone(),
                            class: target.class,
                            expansion: true,
                            hardcore: false,
                            ladder: false,
                            rotw: front.create.rotw_enabled && front.create.version == 2,
                        }));
                        eprintln!(
                            "REALM_LOOP: submitted CreateCharacter class={} name={:?}",
                            target.class, target.name
                        );
                        self.phase = Phase::WaitCreatedSelect;
                        self.since = None;
                        self.dumped = false;
                    }
                }
            }
            Phase::WaitCreatedSelect => {
                if front.screen == Screen::Select && !front.busy && stage_open {
                    if let Some(target) = &self.create_target
                        && let Some(idx) = front.rows.iter().position(|(r, _)| r.name.eq_ignore_ascii_case(&target.name))
                    {
                        front.select.selected = Some(idx);
                        eprintln!(
                            "REALM_LOOP: created character visible idx={idx} name={:?} class={} rows={}",
                            target.name,
                            front.rows[idx].0.class,
                            front.rows.len()
                        );
                        self.phase = Phase::WaitInitialSelect;
                        self.since = None;
                        self.dumped = false;
                    }
                }
            }
            Phase::WaitDiffModal => {
                let since = *self.since.get_or_insert(now);
                if since.elapsed() >= Duration::from_millis(600) {
                    if !self.dumped {
                        self.pending_dump = Some(self.dir.join("01b-difficulty-modal.png"));
                        self.dumped = true;
                        return;
                    }
                    let diff: u8 = std::env::var("D2R_REALM_LOOP_DIFFICULTY")
                        .ok()
                        .and_then(|v| v.trim().parse().ok())
                        .map(|d: u8| d.min(2))
                        .unwrap_or(0);
                    front.resolve_play_difficulty(Some(diff));
                    eprintln!("REALM_LOOP: launching Game 1 after modal shot (diff={diff})");
                    self.phase = Phase::WaitReturnSelect;
                    self.since = None;
                    self.dumped = false;
                }
            }
            Phase::WaitReturnSelect => {
                if front.screen == Screen::Select && !front.busy && !returning && stage_open {
                    if let Some(idx) = self.pick_char(front) {
                        front.select.selected = Some(idx);
                    }
                    let since = *self.since.get_or_insert(now);
                    if since.elapsed() >= Duration::from_millis(2500) {
                        if !self.dumped {
                            eprintln!(
                                "REALM_LOOP: 02-select-return rows={} selected={:?} looks={} notice={:?}",
                                front.rows.len(),
                                front.select.selected,
                                front.looks.len(),
                                front.notice.as_ref().map(|m| &m.prompt)
                            );
                            self.pending_dump = Some(self.dir.join("02-select-return.png"));
                            self.dumped = true;
                            return;
                        }
                        if std::env::var("D2R_REALM_LOOP_SINGLE").is_ok_and(|v| v.trim() == "1") {
                            eprintln!("REALM_LOOP: single-game proof complete; exiting cleanly");
                            front.exit = true;
                            self.phase = Phase::Done;
                            return;
                        }
                        if Self::skip_create() {
                            if let Some(idx) = self.pick_char(front) {
                                front.select.selected = Some(idx);
                                front.on_select(SelectEvent::Lobby(idx));
                                eprintln!("REALM_LOOP: skipping Create, entering Lobby idx={idx}");
                            }
                            self.phase = Phase::WaitLobbyJoin;
                            self.since = None;
                            self.dumped = false;
                            return;
                        }
                        front.on_select(SelectEvent::Create);
                        front.create.class = Some(3); // Paladin
                        front.create.name.set_text("AuditHero");
                        self.phase = Phase::WaitCreate;
                        self.since = None;
                        self.dumped = false;
                    }
                }
            }
            Phase::WaitCreate => {
                if front.screen == Screen::Create {
                    let since = *self.since.get_or_insert(now);
                    if since.elapsed() >= Duration::from_millis(2000) {
                        if !self.dumped {
                            eprintln!("REALM_LOOP: 03-create class={:?} name={:?}", front.create.class, front.create.name.text());
                            self.pending_dump = Some(self.dir.join("03-create.png"));
                            self.dumped = true;
                            return;
                        }
                        front.on_create(CreateEvent::Back);
                        if let Some(idx) = self.pick_char(front) {
                            front.select.selected = Some(idx);
                            front.on_select(SelectEvent::Lobby(idx));
                            eprintln!("REALM_LOOP: entering Lobby idx={idx}");
                        }
                        self.phase = Phase::WaitLobbyJoin;
                        self.since = None;
                        self.dumped = false;
                    }
                }
            }
            Phase::WaitLobbyJoin => {
                if front.screen == Screen::Lobby && !front.busy && !front.channel.is_empty() {
                    let since = *self.since.get_or_insert(now);
                    if since.elapsed() >= Duration::from_millis(2500) {
                        eprintln!(
                            "REALM_LOOP: Lobby joined channel={:?} members={} games={}",
                            front.channel,
                            front.lobby_ext.members.len(),
                            front.games.len()
                        );
                        front.on_lobby(LobbyEvent::Chat("Round 39 Lobby audit".into()));
                        self.phase = Phase::WaitLobbyChat;
                        self.since = Some(now);
                        self.dumped = false;
                    }
                }
            }
            Phase::WaitLobbyChat => {
                if front.screen == Screen::Lobby && self.since.is_some_and(|s| s.elapsed() >= Duration::from_millis(1200)) {
                    if !self.dumped {
                        eprintln!(
                            "REALM_LOOP: 04-lobby-join chat_lines={} members={} games={}",
                            front.chat.len(),
                            front.lobby_ext.members.len(),
                            front.games.len()
                        );
                        self.pending_dump = Some(self.dir.join("04-lobby-join.png"));
                        self.dumped = true;
                        return;
                    }
                    front.lobby.tab = TAB_CREATE;
                    front.lobby.game_name.set_text(&self.game2_name);
                    front.lobby.description.set_text("Round 39 Game 2");
                    self.phase = Phase::WaitLobbyCreate;
                    self.since = Some(now);
                    self.dumped = false;
                }
            }
            Phase::WaitLobbyCreate => {
                if front.screen == Screen::Lobby && self.since.is_some_and(|s| s.elapsed() >= Duration::from_millis(1000)) {
                    if !self.dumped {
                        eprintln!("REALM_LOOP: 05-lobby-create game={}", self.game2_name);
                        self.pending_dump = Some(self.dir.join("05-lobby-create.png"));
                        self.dumped = true;
                        return;
                    }
                    if let Some(req) = front.lobby.create_request() {
                        let g2 = Self::g2_script();
                        crate::presentation::arm_realm_hand(&g2, "g2-");
                        front.on_lobby(LobbyEvent::Create(req));
                        eprintln!("REALM_LOOP: launching Game 2 ({})", self.game2_name);
                        self.phase = Phase::WaitGame2Return;
                        self.since = None;
                        self.dumped = false;
                    } else {
                        eprintln!("REALM_LOOP: create_request() returned None!");
                        front.exit = true;
                        self.phase = Phase::Done;
                    }
                }
            }
            Phase::WaitGame2Return => {
                if front.screen == Screen::Lobby && !front.busy && !returning && stage_open {
                    let since = *self.since.get_or_insert(now);
                    if since.elapsed() >= Duration::from_millis(2500) {
                        if !self.dumped {
                            eprintln!(
                                "REALM_LOOP: 06-lobby-return channel={:?} notice={:?} — ALL STEPS COMPLETE",
                                front.channel,
                                front.notice.as_ref().map(|m| &m.prompt)
                            );
                            self.pending_dump = Some(self.dir.join("06-lobby-return.png"));
                            self.dumped = true;
                            return;
                        }
                        if Self::char2_name().is_some() {
                            front.on_lobby(LobbyEvent::Exit);
                            eprintln!("REALM_LOOP: leaving Lobby for Character Select (Char 2 switch)");
                            self.phase = Phase::WaitSelectChar2;
                            self.since = None;
                            self.dumped = false;
                            return;
                        }
                        front.exit = true;
                        self.phase = Phase::Done;
                    }
                }
            }
            Phase::WaitSelectChar2 => {
                if front.screen == Screen::Select && !front.busy && !returning && stage_open && !front.rows.is_empty() {
                    if let Some(idx) = self.pick_char2(front) {
                        front.select.selected = Some(idx);
                        let since = *self.since.get_or_insert(now);
                        if since.elapsed() >= Duration::from_millis(2000) {
                            if !self.dumped {
                                eprintln!(
                                    "REALM_LOOP: 07-select-char2 idx={idx} name={:?}",
                                    front.rows.get(idx).map(|(r, _)| r.name.as_str())
                                );
                                self.pending_dump = Some(self.dir.join("07-select-char2.png"));
                                self.dumped = true;
                                return;
                            }
                            let g3 = Self::g3_script();
                            crate::presentation::arm_realm_hand(&g3, "g3-");
                            front.on_select(SelectEvent::Play(idx));
                            front.resolve_play_difficulty(Some(0)); // Normal
                            eprintln!("REALM_LOOP: launching Game 3 on Char 2 (idx={idx})");
                            self.phase = Phase::WaitGame3Return;
                            self.since = None;
                            self.dumped = false;
                        }
                    } else {
                        eprintln!("REALM_LOOP: no second character found, ending");
                        front.exit = true;
                        self.phase = Phase::Done;
                    }
                }
            }
            Phase::WaitGame3Return => {
                if front.screen == Screen::Select && !front.busy && !returning && stage_open {
                    let since = *self.since.get_or_insert(now);
                    if since.elapsed() >= Duration::from_millis(1500) {
                        eprintln!("REALM_LOOP: Game 3 returned to Character Select — ALL STEPS COMPLETE");
                        front.exit = true;
                        self.phase = Phase::Done;
                    }
                }
            }
            Phase::Done => {}
        }
    }
}

/// Synchronously read back the rendered swapchain texture and write an RGB PNG (test driver only).
pub(super) fn dump_swapchain_png(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture, path: &Path) {
    if !texture.usage().contains(wgpu::TextureUsages::COPY_SRC) {
        eprintln!("REALM_LOOP: {} skipped (no COPY_SRC on swapchain)", path.display());
        return;
    }
    let (w, h) = (texture.width(), texture.height());
    let row = (w * 4).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("realm realm_loop dump"),
        size: u64::from(row) * u64::from(h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("realm realm_loop copy") });
    enc.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mapped = loop {
        let _ = device.poll(wgpu::PollType::Poll);
        match rx.try_recv() {
            Ok(Ok(())) => break true,
            Ok(Err(e)) => {
                eprintln!("REALM_LOOP: map error for {}: {e}", path.display());
                break false;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => {
                eprintln!("REALM_LOOP: map timeout for {}: {e:?}", path.display());
                break false;
            }
        }
    };
    if !mapped {
        return;
    }
    let Ok(data) = slice.get_mapped_range() else { return };
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    let format = texture.format();
    for y in 0..h {
        for px in data[(y * row) as usize..][..(w * 4) as usize].chunks_exact(4) {
            match format {
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => rgb.extend([px[0], px[1], px[2]]),
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => rgb.extend([px[2], px[1], px[0]]),
                wgpu::TextureFormat::Rgb10a2Unorm => {
                    let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                    rgb.extend([v & 1023, (v >> 10) & 1023, (v >> 20) & 1023].map(|c| (c >> 2) as u8));
                }
                _ => rgb.extend([px[0], px[1], px[2]]),
            }
        }
    }
    drop(data);
    buffer.unmap();
    let written = std::fs::File::create(path).map_err(|e| e.to_string()).and_then(|file| {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.write_header().and_then(|mut wr| wr.write_image_data(&rgb)).map_err(|e| e.to_string())
    });
    match written {
        Ok(()) => eprintln!("REALM_LOOP: wrote {} ({w}x{h})", path.display()),
        Err(e) => eprintln!("REALM_LOOP: write {} failed: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_session_ends_the_run_with_its_notice() {
        for phase in [Phase::WaitReturnSelect, Phase::WaitCreate, Phase::WaitLobbyJoin, Phase::WaitLobbyChat, Phase::WaitLobbyCreate] {
            let mut driver = RealmLoop::new(PathBuf::new());
            driver.phase = phase;
            let mut front = Frontend { screen: Screen::Lobby, ..Frontend::default() };
            front.reply(super::super::Reply::Closed("@strConnectionLost".into(), Default::default()));
            assert_eq!(front.screen, Screen::Closed);
            driver.tick(&mut front, true, false);
            assert!(front.exit, "{phase:?}");
            assert_eq!(driver.phase, Phase::Done, "{phase:?}");
        }
    }

    #[test]
    fn create_target_parses_classic_classes_and_rejects_invalid_inputs() {
        assert_eq!(CreateTarget::parse("sorceress:StarterSorc"), Ok(CreateTarget { class: 1, name: "StarterSorc".into() }));
        assert_eq!(CreateTarget::parse("1:EmberWitch"), Ok(CreateTarget { class: 1, name: "EmberWitch".into() }));
        assert_eq!(CreateTarget::parse("pal:SunGuard"), Ok(CreateTarget { class: 3, name: "SunGuard".into() }));
        for bad in ["", "sorceress", "sorceress:A", "sorceress:TooLongCharacterName", "warlock:Ash", "7:Ash", "sorceress:Bad1"] {
            assert!(CreateTarget::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn create_target_opens_create_from_empty_roster_and_submits() {
        use super::super::worker::Cmd;
        use d2r_ui::frontend::CharacterRow;

        let target = CreateTarget::parse("sorceress:StarterSorc").unwrap();
        let mut driver = RealmLoop::with_create(PathBuf::from("out"), Some(target));
        let mut front = Frontend { screen: Screen::Select, busy: false, ..Frontend::default() };
        driver.tick(&mut front, true, false);
        assert_eq!(driver.phase, Phase::WaitCreateSubmit);
        assert_eq!(front.screen, Screen::Create);
        assert_eq!(front.create.class, Some(1));
        assert_eq!(front.create.name.text(), "StarterSorc");

        // Advance past the form hold to dump, then submit CreateCharacter.
        driver.since = Some(Instant::now() - Duration::from_secs(2));
        driver.tick(&mut front, true, false);
        assert!(driver.take_dump().is_some_and(|p| p.ends_with("01a-create-submit.png")));
        driver.tick(&mut front, true, false);
        assert_eq!(driver.phase, Phase::WaitCreatedSelect);
        assert!(matches!(
            front.outbox.as_slice(),
            [Cmd::CreateCharacter(c)] if c.name == "StarterSorc" && c.class == 1 && c.expansion && !c.hardcore
        ));

        // Once the new character arrives on Character Select, it becomes selected and enters the normal flow.
        front.outbox.clear();
        front.screen = Screen::Select;
        front.busy = false;
        front.rows = vec![(CharacterRow { name: "StarterSorc".into(), class: 1, level: 1, expansion: true, ..CharacterRow::default() }, 0)];
        driver.tick(&mut front, true, false);
        assert_eq!(driver.phase, Phase::WaitInitialSelect);
        assert_eq!(front.select.selected, Some(0));
    }

    #[test]
    fn the_connecting_screen_does_not_end_the_run() {
        let mut driver = RealmLoop::new(PathBuf::new());
        let mut front = Frontend::default();
        assert_eq!(front.screen, Screen::Connecting);
        driver.tick(&mut front, false, false);
        assert!(!front.exit);
        assert_eq!(driver.phase, Phase::WaitInitialSelect);
    }
}
