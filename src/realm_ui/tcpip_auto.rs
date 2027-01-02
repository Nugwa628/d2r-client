//! tcpip-mp (1212, `--test-drivers` only): the unattended TCP/IP character select of a two-client test run.
//!
//! `D2R_TCPIP_AUTO=host:<character>:<port>` hosts a public game (the left button in public mode: the window's
//! `Cmd::HostTcpip` with `public: true` on that port); `local:<character>` starts the private game of the Play
//! button; `join:<character>:<host[:port]>` joins one (the join panel's
//! `Cmd::JoinTcpip`). `D2R_TCPIP_AUTO_GAMES=N` (default 1) plays N games in a row: after each game returns to the
//! character select the next one starts (the rejoin), and after the last one the window closes. A join that comes
//! back to the select without entering the game (the host not listening yet) is tried again, up to [`JOIN_TRIES`]
//! times. `D2R_TCPIP_AUTO_DIFFICULTY` = 0, 1 or 2 (default 0) is the hosted game's difficulty.
//!
//! The driver only issues the commands the select's own buttons issue; the worker, the server and the window decide
//! the rest. Each step is one `tcpip-auto:` log line.

use std::time::{Duration, Instant};

use super::worker::Cmd;
use super::{Frontend, JoinModal, PrivatePlay, Screen, TcpipMode};

pub const ENV: &str = "D2R_TCPIP_AUTO";
pub const GAMES_ENV: &str = "D2R_TCPIP_AUTO_GAMES";
pub const DIFFICULTY_ENV: &str = "D2R_TCPIP_AUTO_DIFFICULTY";
/// The select must have stayed idle this long before a game starts (the roster and the stage settle).
pub const IDLE: Duration = Duration::from_millis(1500);
/// A join that did not enter the game is tried again this often.
pub const JOIN_TRIES: u32 = 5;
/// No row with the character's name after this long: the window closes.
pub const ROSTER_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Host { character: String, port: u16, difficulty: u8 },
    Join { character: String, address: String },
    /// Host a game nobody else can join, like the select's Play button.
    Local { character: String, difficulty: u8 },
    /// Create a fresh offline native Warlock through the local writer queue, then host public TCP/IP games.
    CreateWarlock { character: String, port: u16, difficulty: u8 },
}

impl Plan {
    /// `host:<character>:<port>`, `join:<character>:<host[:port]>`, or `create-warlock:<character>:<port>`.
    pub fn parse(text: &str, difficulty: u8) -> Result<Self, String> {
        let mut parts = text.trim().splitn(3, ':');
        let (verb, character, rest) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if character.is_empty() || rest.is_empty() != (verb == "local") {
            return Err(format!("{ENV}: local:<character>, host:<character>:<port>, join:<character>:<host[:port]>, or create-warlock:<character>:<port>, not {text:?}"));
        }
        match verb {
            "host" => {
                let port = rest.parse::<u16>().ok().filter(|&p| p != 0).ok_or_else(|| format!("{ENV}: {rest:?} is not a port"))?;
                Ok(Self::Host { character: character.into(), port, difficulty })
            }
            "local" => Ok(Self::Local { character: character.into(), difficulty }),
            "join" => {
                super::tcpip::parse_address(rest).map_err(|e| format!("{ENV}: {}", e.message()))?;
                Ok(Self::Join { character: character.into(), address: rest.into() })
            }
            "create-warlock" => {
                let port = rest.parse::<u16>().ok().filter(|&p| p != 0).ok_or_else(|| format!("{ENV}: {rest:?} is not a port"))?;
                Ok(Self::CreateWarlock { character: character.into(), port, difficulty })
            }
            v => Err(format!("{ENV}: local, host, join, or create-warlock, not {v:?}")),
        }
    }

    fn character(&self) -> &str {
        match self {
            Self::Host { character, .. } | Self::Local { character, .. } | Self::Join { character, .. } | Self::CreateWarlock { character, .. } => character,
        }
    }
}

pub struct TcpipAuto {
    plan: Plan,
    games: u32,
    /// Games that entered the world and came back.
    played: u32,
    /// The current attempt went out / reached the world.
    attempted: bool,
    entered: bool,
    tries: u32,
    idle_since: Option<Instant>,
    started: Instant,
    missing_noted: bool,
    /// Offline Warlock creation request already submitted for `Plan::CreateWarlock`.
    warlock_requested: bool,
    /// `Frontend::joined_count` when the current attempt went out.
    joined_at_attempt: u32,
}

impl TcpipAuto {
    pub fn from_env() -> Option<Self> {
        let text = std::env::var(ENV).ok().filter(|v| !v.trim().is_empty())?;
        let difficulty = std::env::var(DIFFICULTY_ENV).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0u8).min(2);
        let games = std::env::var(GAMES_ENV).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1u32).max(1);
        match Plan::parse(&text, difficulty) {
            Ok(plan) => {
                eprintln!("tcpip-auto: armed {plan:?}, {games} game(s)");
                Some(Self::new(plan, games, Instant::now()))
            }
            Err(e) => {
                eprintln!("tcpip-auto: {e}");
                None
            }
        }
    }

    pub fn new(plan: Plan, games: u32, now: Instant) -> Self {
        Self { plan, games, played: 0, attempted: false, entered: false, tries: 0, idle_since: None, started: now, missing_noted: false, warlock_requested: false, joined_at_attempt: 0 }
    }

    /// One frame of the TCP/IP character select (`App::draw`). `stage_ready`: the select's 3D stage is open and
    /// entry is not blocked (the Play / Host button's own guard, `stage_entry_blocked`); a game started before that
    /// retires the stage under the world's scene ticket and the world leaves at once (tcpip-mp run P1, 2026-12-12).
    pub fn tick(&mut self, front: &mut Frontend, now: Instant, stage_ready: bool) {
        if front.select.tcpip.is_none() || front.exit {
            return;
        }
        // The select does not draw while the game runs: a join reply since the attempt is the entry.
        if self.attempted && front.joined_count != self.joined_at_attempt {
            self.entered = true;
        }
        if front.screen == Screen::InGame {
            if !self.entered {
                eprintln!("tcpip-auto: game {} entered", self.played + 1);
            }
            self.entered = true;
            self.idle_since = None;
            return;
        }
        let idle = stage_ready && front.screen == Screen::Select && !front.busy && front.private_play.is_none() && !front.return_fence.returning()
            && front.notice.is_none();
        if !idle {
            // a refusal notice: dismissed like its Ok button, so a failed join can be tried again
            if front.screen == Screen::Select && self.attempted && !self.entered && front.notice.is_some() && !front.busy && front.private_play.is_none() {
                eprintln!("tcpip-auto: notice {:?} dismissed", front.status);
                front.notice = None;
            }
            self.idle_since = None;
            return;
        }
        let since = *self.idle_since.get_or_insert(now);
        if now.duration_since(since) < IDLE {
            return;
        }
        if self.attempted {
            self.attempted = false;
            if self.entered {
                self.entered = false;
                self.played += 1;
                self.tries = 0;
                eprintln!("tcpip-auto: game {} returned to the character select", self.played);
            } else {
                self.tries += 1;
                eprintln!("tcpip-auto: attempt {} came back without the game", self.tries);
                if self.tries >= JOIN_TRIES || matches!(self.plan, Plan::Host { .. } | Plan::Local { .. } | Plan::CreateWarlock { .. }) {
                    eprintln!("tcpip-auto: giving up; the window closes");
                    front.exit = true;
                    return;
                }
            }
            self.idle_since = Some(now);
            return;
        }
        if self.played >= self.games {
            eprintln!("tcpip-auto: {} game(s) played; the window closes", self.played);
            front.exit = true;
            return;
        }
        let name = self.plan.character().to_string();
        let Some(index) = front.rows.iter().position(|(row, _)| row.name.eq_ignore_ascii_case(&name) && !(row.hardcore && row.dead)) else {
            if matches!(self.plan, Plan::CreateWarlock { .. }) && !self.warlock_requested {
                match front.try_auto_create_warlock(&name) {
                    Ok(true) => {
                        self.warlock_requested = true;
                        self.idle_since = None;
                        eprintln!("tcpip-auto: requested offline Warlock creation for {name:?}");
                        return;
                    }
                    Ok(false) => {}
                    Err(reason) => {
                        eprintln!("tcpip-auto: offline Warlock creation failed: {reason}");
                        front.exit = true;
                        return;
                    }
                }
            }
            if !self.missing_noted {
                self.missing_noted = true;
                eprintln!("tcpip-auto: no roster row {name:?} yet ({} rows)", front.rows.len());
            }
            if now.duration_since(self.started) >= ROSTER_TIMEOUT {
                eprintln!("tcpip-auto: no roster row {name:?}; the window closes");
                front.exit = true;
            }
            return;
        };
        if matches!(self.plan, Plan::CreateWarlock { .. }) && self.warlock_requested {
            self.warlock_requested = false;
            eprintln!("tcpip-auto: created warlock {:?} class={}", front.rows[index].0.name, front.rows[index].0.class);
        }
        let character = front.rows[index].0.name.clone();
        front.select.selected = Some(index);
        front.private_play = Some(PrivatePlay::Starting(character.clone()));
        self.attempted = true;
        self.joined_at_attempt = front.joined_count;
        match &self.plan {
            Plan::Host { port, difficulty, .. } | Plan::CreateWarlock { port, difficulty, .. } => {
                front.select.tcpip = Some(TcpipMode { public: true, online: false });
                front.tcpip_port = *port;
                front.join_wait = Some(JoinModal::Wait);
                eprintln!("tcpip-auto: host {character} public port {port} difficulty {difficulty} (game {})", self.played + 1);
                let terror_zones = front.creator_terror_zones(&character, *difficulty);
                front.send(Cmd::HostTcpip { character, difficulty: *difficulty, public: true, port: *port, terror_zones });
            }
            Plan::Local { difficulty, .. } => {
                front.select.tcpip = Some(TcpipMode { public: false, online: false });
                eprintln!("tcpip-auto: local game of {character}, difficulty {difficulty} (game {})", self.played + 1);
                let terror_zones = front.creator_terror_zones(&character, *difficulty);
                front.send(Cmd::HostTcpip { character, difficulty: *difficulty, public: false, port: front.tcpip_port, terror_zones });
            }
            Plan::Join { address, .. } => {
                front.tcpip_address = address.clone();
                front.join_wait = Some(JoinModal::Wait);
                eprintln!("tcpip-auto: join {character} at {address} (game {}, try {})", self.played + 1, self.tries + 1);
                front.send(Cmd::JoinTcpip { character, address: address.clone() });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parses_host_and_join_and_refuses_the_rest() {
        assert_eq!(Plan::parse("host:TcpSorc:4000", 1), Ok(Plan::Host { character: "TcpSorc".into(), port: 4000, difficulty: 1 }));
        assert_eq!(Plan::parse("join:TcpPala:127.0.0.1:4000", 0), Ok(Plan::Join { character: "TcpPala".into(), address: "127.0.0.1:4000".into() }));
        assert_eq!(Plan::parse("join:TcpPala:localhost", 0), Ok(Plan::Join { character: "TcpPala".into(), address: "localhost".into() }));
        assert_eq!(Plan::parse("create-warlock:AshHex:4000", 0), Ok(Plan::CreateWarlock { character: "AshHex".into(), port: 4000, difficulty: 0 }));
        assert_eq!(Plan::parse("local:TcpSorc", 2), Ok(Plan::Local { character: "TcpSorc".into(), difficulty: 2 }));
        for bad in ["", "local:", "local:TcpSorc:4000", "host:TcpSorc", "host:TcpSorc:0", "host:TcpSorc:x", "play:TcpSorc:4000", "join:TcpPala:", "host::4000", "join:TcpPala:203.0.113.4:99999", "create-warlock:AshHex:0", "create-warlock::4000"] {
            assert!(Plan::parse(bad, 0).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn create_warlock_submits_creation_and_hosts_after_row_appears() {
        use d2_gs::d2r::Profile;
        use super::super::RosterTab;
        use d2r_ui::frontend::CharacterRow;

        let profile = Profile { build: 95032, save_version: 105, layout: 2, capabilities: d2_gs::d2r::ALL_CAPABILITIES };
        let mut f = Frontend::tcpip(true, 4000);
        f.screen = Screen::Select;
        f.busy = false;
        f.select.set_roster(RosterTab::Offline);
        f.warlock = super::super::warlock_dialog::State::bound(profile);
        f.warlock_ready(1, Some(profile));
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut d = TcpipAuto::new(Plan::CreateWarlock { character: "AshHex".into(), port: 4000, difficulty: 0 }, 1, t0);
        for ms in (0..=2000).step_by(100) {
            d.tick(&mut f, at(ms), true);
        }
        assert!(matches!(f.outbox.pop(), Some(Cmd::CreateWarlock { name, class: 7, .. }) if name == "AshHex"));
        assert!(f.outbox.is_empty());

        // Simulate completed creation returning the Warlock row to the offline roster.
        let row = CharacterRow { name: "AshHex".into(), class: 7, level: 1, expansion: true, ..CharacterRow::default() };
        f.offline_rows = vec![row.clone()];
        f.rows = vec![(row, 0)];
        f.busy = false;
        for ms in (2100..=4000).step_by(100) {
            d.tick(&mut f, at(ms), true);
        }
        assert!(matches!(f.outbox.pop(), Some(Cmd::HostTcpip { character, port: 4000, difficulty: 0, public: true, terror_zones: false }) if character == "AshHex"));
    }

    /// The select does not draw while the game runs: the driver sees the game only through the join count, and a
    /// game that came back counts as played (run P1b, 2026-12-12: it read the return as a failed join and joined again).
    #[test]
    fn a_game_counts_by_the_join_reply_and_the_stage_gates_the_entry() {
        use d2r_ui::frontend::CharacterRow;
        let mut f = Frontend::default();
        f.select.tcpip = Some(TcpipMode { public: true, online: false });
        f.screen = Screen::Select;
        f.busy = false; // the default frontend is busy until the roster arrives
        f.rows = vec![(CharacterRow { name: "TcpPala".into(), expansion: true, ..CharacterRow::default() }, 1)];
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut d = TcpipAuto::new(Plan::Join { character: "TcpPala".into(), address: "127.0.0.1:4000".into() }, 1, t0);
        // the stage is not ready: nothing goes out
        for ms in (0..=4000).step_by(100) {
            d.tick(&mut f, at(ms), false);
        }
        assert!(f.outbox.is_empty() && f.private_play.is_none());
        // ready and idle for IDLE: one join
        for ms in (4100..=6000).step_by(100) {
            d.tick(&mut f, at(ms), true);
        }
        assert!(matches!(f.outbox.pop(), Some(Cmd::JoinTcpip { character, .. }) if character == "TcpPala"));
        assert!(f.outbox.is_empty());
        // the join reply (no draw in between), then the game returns to an idle select
        f.joined_count += 1;
        f.private_play = None;
        f.join_wait = None;
        f.busy = false;
        for ms in (20_000..=22_000).step_by(100) {
            d.tick(&mut f, at(ms), true);
        }
        assert_eq!(d.played, 1, "the returned game counts");
        assert!(f.outbox.is_empty(), "no second join after the one game");
        for ms in (22_100..=24_000).step_by(100) {
            d.tick(&mut f, at(ms), true);
        }
        assert!(f.exit, "after its games the window closes");
    }
}
