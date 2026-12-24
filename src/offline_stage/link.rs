//! fx-stage: the client's end of the stand-in server `d2r-stage-server` (tools/d2r-stage-server).
//!
//! Spawn and stop: the verb starts the tool with `--port 0 --lifeline` (the OS picks free loopback ports), its stdout
//! piped and its stdin held. A relay thread prints every tool line into this process's stdout (one run log) and hands
//! over the `STAGE-SERVER listening game <addr> control <addr>` line. At the end (also on an early error, through
//! `Drop`) the client says `bye` on the control channel, closes the tool's stdin and waits up to 10 s for it to exit;
//! only then it is killed. If the client dies, the closed stdin and control socket end the tool (`--lifeline`).
//!
//! Control: `Control` connects the control channel (`d2r_stage_scene::control`), says hello with the run folder,
//! reports the world ready and every recorded frame (from `Clock::report`), and applies the server's messages: arm
//! and disarm the recording, queue the hero's steps, close the window, keep the verdict.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use d2r_stage_scene::control::{parse_listening, Down, Up, PROTOCOL};

use super::Clock;

/// The tool's file name next to the client.
pub const SERVER_EXE: &str = "d2r-stage-server.exe";
/// The environment variable naming the tool (else `--stage-server`, else next to this exe).
pub const SERVER_ENV: &str = "D2R_STAGE_SERVER";
const LISTEN_TIMEOUT: Duration = Duration::from_secs(60);
const STOP_GRACE: Duration = Duration::from_secs(10);

/// The tool to spawn: `--stage-server`, else `D2R_STAGE_SERVER`, else `d2r-stage-server.exe` next to this exe.
pub fn server_exe(arg: Option<PathBuf>) -> Result<PathBuf, String> {
    let exe = match arg.or_else(|| std::env::var_os(SERVER_ENV).map(PathBuf::from)) {
        Some(p) => p,
        None => std::env::current_exe().map_err(|e| format!("this exe's path: {e}"))?.with_file_name(SERVER_EXE),
    };
    if exe.is_file() {
        Ok(exe)
    } else {
        Err(format!(
            "no stand-in server at {}: build d2r-stage-server (tools/d2r-stage-server) and put it \
             next to d2r-client.exe, or pass --stage-server EXE / set {SERVER_ENV}",
            exe.display()
        ))
    }
}

/// What the spawned tool plays.
pub struct Spawn {
    pub exe: PathBuf,
    pub scene: PathBuf,
    pub out: PathBuf,
    pub names: PathBuf,
    pub anchor: [i32; 2],
    pub seed: u32,
    pub port: u16,
}

impl Spawn {
    pub fn args(&self) -> Vec<String> {
        vec![
            "--scene".into(),
            self.scene.display().to_string(),
            "--out".into(),
            self.out.display().to_string(),
            "--names".into(),
            self.names.display().to_string(),
            "--anchor".into(),
            format!("{},{}", self.anchor[0], self.anchor[1]),
            "--seed".into(),
            self.seed.to_string(),
            "--port".into(),
            self.port.to_string(),
            "--lifeline".into(),
        ]
    }
}

/// The stand-in server's addresses, and the process when this client spawned it.
pub struct Server {
    pub game: SocketAddr,
    pub control: SocketAddr,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    relay: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    /// A server that already listens (started by a script).
    pub fn external(game: SocketAddr, control: SocketAddr) -> Self {
        println!("STAGE: stand-in server at game {game} control {control} (not spawned by this client)");
        Self { game, control, child: None, stdin: None, relay: None }
    }

    /// Spawns the tool and waits for its listening line.
    pub fn spawn(s: &Spawn) -> Result<Self, String> {
        let mut cmd = Command::new(&s.exe);
        cmd.args(s.args()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(crate::diag::async_output::child_stderr());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        println!("STAGE: spawning {} {}", s.exe.display(), s.args().join(" "));
        let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", s.exe.display()))?;
        let stdout = child.stdout.take().ok_or("the stand-in server has no stdout pipe")?;
        let (tx, rx) = mpsc::channel();
        let relay = std::thread::Builder::new()
            .name("stage-server-out".into())
            .spawn(move || {
                let mut tx = Some(tx);
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    println!("{line}");
                    if let Some(addrs) = parse_listening(&line)
                        && let Some(tx) = tx.take()
                    {
                        let _ = tx.send(addrs);
                    }
                }
            })
            .map_err(|e| format!("relay thread: {e}"))?;
        let mut server = Self { game: SocketAddr::from(([127, 0, 0, 1], 0)), control: SocketAddr::from(([127, 0, 0, 1], 0)), stdin: child.stdin.take(), child: Some(child), relay: Some(relay) };
        match rx.recv_timeout(LISTEN_TIMEOUT) {
            Ok((game, control)) => {
                server.game = game;
                server.control = control;
                Ok(server)
            }
            Err(_) => {
                let status = server.child.as_mut().and_then(|c| c.try_wait().ok().flatten());
                Err(match status {
                    Some(st) => format!("the stand-in server ended before it listened ({st})"),
                    None => format!("the stand-in server printed no listening line in {} s", LISTEN_TIMEOUT.as_secs()),
                })
            }
        }
    }

    /// The gentle stop: the tool's stdin closes (it has had the control channel's `bye`); it gets [`STOP_GRACE`] to
    /// exit by itself before it is killed. Idempotent.
    pub fn stop(&mut self) {
        drop(self.stdin.take());
        let Some(mut child) = self.child.take() else { return };
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) if started.elapsed() < STOP_GRACE => std::thread::sleep(Duration::from_millis(50)),
                _ => break None,
            }
        };
        match status {
            Some(st) => println!("STAGE: the stand-in server exited ({st}) after {:.1} s", started.elapsed().as_secs_f32()),
            None => {
                let _ = child.kill();
                let st = child.wait().map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
                println!("STAGE: the stand-in server did not exit within {} s; killed ({st})", STOP_GRACE.as_secs());
            }
        }
        if let Some(relay) = self.relay.take() {
            let _ = relay.join(); // its stdout is closed now
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

type Verdict = Result<String, String>;

struct Shared {
    verdict: Mutex<Option<Verdict>>,
    changed: Condvar,
    scene: Mutex<Option<(u32, u32, bool, String)>>,
}

/// The client's control connection to the stand-in server.
pub struct Control {
    stream: TcpStream,
    shared: Arc<Shared>,
    bye_sent: bool,
}

impl Control {
    /// Connects, says hello with the run folder, and starts the writer (the clock's reports) and the reader.
    pub fn connect(addr: SocketAddr, out: &Path, clock: &'static Clock) -> Result<Self, String> {
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(|e| format!("control channel {addr}: {e}"))?;
        stream.set_nodelay(true).ok();
        let mut writer = stream.try_clone().map_err(|e| format!("control socket: {e}"))?;
        writer
            .write_all(format!("{}\n", Up::Hello { version: PROTOCOL, out: out.display().to_string() }.line()).as_bytes())
            .map_err(|e| format!("control hello: {e}"))?;
        let (tx, rx) = mpsc::channel::<Up>();
        clock.up.set(tx).map_err(|_| "the stage control channel is connected twice")?;
        std::thread::Builder::new()
            .name("stage-control-up".into())
            .spawn(move || {
                for m in rx {
                    let bye = m == Up::Bye;
                    if writer.write_all(format!("{}\n", m.line()).as_bytes()).is_err() || bye {
                        break;
                    }
                }
                let _ = writer.shutdown(Shutdown::Write);
            })
            .map_err(|e| format!("control writer: {e}"))?;
        let shared = Arc::new(Shared { verdict: Mutex::new(None), changed: Condvar::new(), scene: Mutex::new(None) });
        let reader = BufReader::new(stream.try_clone().map_err(|e| format!("control socket: {e}"))?);
        let s = shared.clone();
        std::thread::Builder::new()
            .name("stage-control-down".into())
            .spawn(move || {
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    match Down::parse(line.trim_end()) {
                        Ok(m) => apply(clock, &s, m),
                        Err(e) => eprintln!("STAGE control: {e}"),
                    }
                }
                // The control channel ended: without a verdict the run failed (the window closes, so a capped runner
                // does not wait for its cap).
                let none = s.verdict.lock().map(|v| v.is_none()).unwrap_or(true);
                if none {
                    set_verdict(&s, Err("the stand-in server ended the control channel without a verdict".into()));
                    crate::stop::close_own_windows();
                }
            })
            .map_err(|e| format!("control reader: {e}"))?;
        Ok(Self { stream, shared, bye_sent: false })
    }

    /// The scene the server plays (fps, frames, ui, name), announced after the hello.
    pub fn scene(&self, timeout: Duration) -> Result<(u32, u32, bool, String), String> {
        let started = Instant::now();
        loop {
            if let Some(s) = self.shared.scene.lock().ok().and_then(|s| s.clone()) {
                return Ok(s);
            }
            if let Some(Err(e)) = self.shared.verdict.lock().ok().and_then(|v| v.clone()) {
                return Err(format!("the stand-in server: {e}"));
            }
            if started.elapsed() > timeout {
                return Err(format!("the stand-in server announced no scene in {} s", timeout.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The server's verdict, waiting up to `timeout` for it.
    pub fn verdict(&self, timeout: Duration) -> Verdict {
        let Ok(guard) = self.shared.verdict.lock() else { return Err("the verdict lock is poisoned".into()) };
        let (guard, _) = self.shared.changed.wait_timeout_while(guard, timeout, |v| v.is_none()).map_err(|_| "the verdict lock is poisoned".to_string())?;
        guard.clone().unwrap_or_else(|| Err(format!("the stand-in server gave no verdict within {} s", timeout.as_secs())))
    }

    /// The client is leaving: `bye`, then the connection ends. Idempotent.
    pub fn bye(&mut self) {
        if !std::mem::replace(&mut self.bye_sent, true) {
            super::clock().report(Up::Bye);
            // The writer ends the connection after the bye; the reader ends with it.
            std::thread::sleep(Duration::from_millis(50));
            let _ = self.stream.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.bye();
    }
}

fn set_verdict(s: &Shared, v: Verdict) {
    if let Ok(mut g) = s.verdict.lock()
        && g.is_none()
    {
        *g = Some(v);
        s.changed.notify_all();
    }
}

/// One server message, applied to the stage clock and the window.
fn apply(clock: &Clock, s: &Shared, m: Down) {
    match m {
        Down::Scene { fps, frames, ui, name } => {
            if let Ok(mut g) = s.scene.lock() {
                *g = Some((fps, frames, ui, name));
            }
        }
        Down::Arm(total) => {
            clock.total.store(total, Ordering::Release);
            clock.frame.store(0, Ordering::Release);
            clock.armed.store(true, Ordering::Release);
        }
        Down::Hero(step) => match clock.hero.lock() {
            Ok(mut q) => q.push_back(step),
            Err(_) => eprintln!("STAGE control: hero step {step:?} lost (the queue lock is poisoned)"),
        },
        Down::Disarm => clock.armed.store(false, Ordering::Release),
        Down::Done(v) => set_verdict(s, Ok(v)),
        Down::Fail(e) => {
            eprintln!("STAGE server failed: {e}");
            set_verdict(s, Err(e));
        }
        // The window's close: the normal teardown of its close button.
        Down::Close => {
            crate::stop::close_own_windows();
        }
    }
}
