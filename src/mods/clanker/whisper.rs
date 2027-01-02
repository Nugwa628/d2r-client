//! Speech recognition on this computer with whisper.cpp: its optional downloads and its server process.
//!
//! Nothing is downloaded until the player asks for it. The programs come from the project's own GitHub release and
//! the models from Hugging Face; both are checked against fixed SHA-256 sums, other models against the sum that
//! Hugging Face states for them. Recordings stay on this computer.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::secret;
use super::settings::{Engine, Settings, directory};
use super::voice::Sound;

const RELEASE: &str = "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/";
const MODELS_REPO: &str = "ggerganov/whisper.cpp";
/// How a model file of whisper.cpp starts.
const MAGIC: &[u8; 4] = b"lmgg";
const SERVER: &str = if cfg!(windows) { "whisper-server.exe" } else { "whisper-server" };

pub struct Program {
    pub engine: Engine,
    folder: &'static str,
    archive: &'static str,
    /// Bytes of the download and on disk.
    pub size: u64,
    pub unpacked: u64,
    sha256: &'static str,
}

pub const PROGRAMS: [Program; 2] = [
    Program {
        engine: Engine::Processor, folder: "processor", archive: "whisper-bin-x64.zip", size: 9_200_000, unpacked: 23_000_000,
        sha256: "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b",
    },
    Program {
        engine: Engine::Nvidia, folder: "nvidia", archive: "whisper-bin-win-cuda-12.4.0-x64.zip", size: 735_600_000, unpacked: 1_300_000_000,
        sha256: "34f872ce724ca1ff0a4afca481853e5ee74250f8cb22153e499f953562846039",
    },
];

pub struct Model {
    pub file: &'static str,
    pub title: &'static str,
    pub note: &'static str,
    /// Megabytes, for the list and the progress.
    pub size: u64,
    sha256: &'static str,
}

const fn model(file: &'static str, title: &'static str, size: u64, note: &'static str, sha256: &'static str) -> Model {
    Model { file, title, note, size: size * 1_000_000, sha256 }
}

pub const MODELS: [Model; 9] = [
    model("ggml-tiny.bin", "Tiny", 78, "fastest, many mistakes", "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21"),
    model("ggml-base.bin", "Base", 148, "best for the processor", "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe"),
    model("ggml-small-q5_1.bin", "Small, compressed", 190, "slow on the processor", "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb"),
    model("ggml-small.bin", "Small", 488, "for a graphics card", "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"),
    model("ggml-medium-q5_0.bin", "Medium, compressed", 539, "for a graphics card", "19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f"),
    model("ggml-large-v3-turbo-q5_0.bin", "Large turbo, compressed", 574, "best for a graphics card", "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"),
    model("ggml-large-v3-turbo-q8_0.bin", "Large turbo, less compressed", 874, "for a graphics card", "317eb69c11673c9de1e1f0d459b253999804ec71ac4c23c17ecf5fbe24e259a1"),
    model("ggml-large-v3-turbo.bin", "Large turbo", 1625, "for a graphics card", "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69"),
    model("ggml-large-v3.bin", "Large", 3095, "for a graphics card", "64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2"),
];

/// A model file found in a Hugging Face repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    repo: String,
    revision: String,
    pub path: String,
    pub size: u64,
    sha256: String,
}

impl Remote {
    /// The file it is stored as. The repository is part of it: many call their file the same.
    pub fn file(&self) -> String {
        format!("{}_{}", self.repo, self.path).chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' }).collect()
    }
}

pub(super) fn home() -> Result<PathBuf, String> {
    Ok(directory().ok_or("no settings directory")?.join("whisper"))
}

// Downloads.

/// A running or failed download.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transfer {
    pub step: &'static str,
    pub done: u64,
    pub total: u64,
    pub failed: Option<String>,
    cancelled: bool,
}

#[derive(Default)]
struct Board {
    transfers: BTreeMap<String, Transfer>,
    found: Option<Result<Vec<Remote>, String>>,
    searching: bool,
}

fn board() -> MutexGuard<'static, Board> {
    static BOARD: Mutex<Board> = Mutex::new(Board { transfers: BTreeMap::new(), found: None, searching: false });
    BOARD.lock().unwrap_or_else(|e| e.into_inner())
}

/// The download of a program (by its folder) or model (by its file).
pub fn transfer(key: &str) -> Option<Transfer> {
    board().transfers.get(key).cloned()
}

pub fn transferring() -> bool {
    let b = board();
    b.searching || b.transfers.values().any(|t| t.failed.is_none())
}

pub fn cancel(key: &str) {
    if let Some(t) = board().transfers.get_mut(key) {
        t.cancelled = true;
    }
}

fn start(key: &str, total: u64, work: impl FnOnce(&str) -> Result<(), String> + Send + 'static) {
    {
        let mut b = board();
        if b.transfers.get(key).is_some_and(|t| t.failed.is_none()) {
            return;
        }
        b.transfers.insert(key.into(), Transfer { step: "Connecting", total, ..Default::default() });
    }
    let name = key.to_string();
    let spawned = std::thread::Builder::new().name("clanker download".into()).spawn(move || {
        let done = work(&name);
        let mut b = board();
        match done {
            Err(e) if !b.transfers.get(&name).is_some_and(|t| t.cancelled) => {
                b.transfers.entry(name).or_default().failed = Some(e);
            }
            _ => {
                b.transfers.remove(&name);
            }
        }
    });
    if spawned.is_err() {
        board().transfers.remove(key);
    }
}

fn step(key: &str, step: &'static str, done: u64) -> Result<(), String> {
    match board().transfers.get_mut(key) {
        Some(t) if t.cancelled => Err("cancelled".into()),
        Some(t) => {
            (t.step, t.done) = (step, done);
            Ok(())
        }
        None => Ok(()),
    }
}

/// A program that comes with Windows, by its full path, or the system's own elsewhere.
fn system_program(name: &str) -> Command {
    let mut command = if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        Command::new(Path::new(&root).join("System32").join(format!("{name}.exe")))
    } else {
        Command::new(name)
    };
    hide(&mut command);
    command
}

fn hide(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// curl with its token on the standard input, where no other program can read it. curl drops the header when a
/// download is redirected to another host.
fn curl(url: &str, arguments: &[&str], token: bool) -> Result<Child, String> {
    let mut command = system_program("curl");
    command
        .args(["--disable", "--silent", "--show-error", "--fail", "--location", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "20"])
        .args(["--speed-limit", "1000", "--speed-time", "60"])
        .args(arguments)
        .args(["--config", "-", "--", url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("curl does not start: {e}"))?;
    let mut input = child.stdin.take().expect("piped above");
    if token && let Some(t) = secret::token() {
        input.write_all(format!("header = \"Authorization: Bearer {t}\"\n").as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(child)
}

fn curl_error(text: &str) -> String {
    let text = text.trim();
    if text.contains(" 401") || text.contains(" 403") {
        "Hugging Face refuses this. Check the name, accept the model's terms on its page and enter your token.".into()
    } else if text.contains(" 404") {
        "This does not exist on Hugging Face.".into()
    } else {
        format!("The download failed: {}", text.lines().next_back().unwrap_or("no reason given"))
    }
}

fn read_small(url: &str, arguments: &[&str]) -> Result<Vec<u8>, String> {
    let out = curl(url, &[&["--max-time", "60", "--max-filesize", "20000000"], arguments].concat(), true)?.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(out.stdout) } else { Err(curl_error(&String::from_utf8_lossy(&out.stderr))) }
}

fn checksum(key: &str, path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let (mut hash, mut buffer, mut done) = (Sha256::new(), vec![0u8; 1 << 20], 0);
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        hash.update(&buffer[..n]);
        done += n as u64;
        step(key, "Checking", done)?;
    }
}

/// Downloads to `path` by way of a `.part` file, which a later try goes on with.
fn fetch(key: &str, url: &str, path: &Path, sha256: &str, token: bool) -> Result<(), String> {
    let folder = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let part = path.with_added_extension("part");
    let size = || std::fs::metadata(&part).map_or(0, |m| m.len());
    let finished = size() > 0 && checksum(key, &part)? == sha256;
    if !finished {
        let target = part.to_string_lossy().into_owned();
        let mut child = curl(url, &["--retry", "3", "--continue-at", "-", "--output", &target], token)?;
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
            if let Err(e) = step(key, "Downloading", size()) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&part);
                return Err(e);
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        if !status.success() {
            let mut text = String::new();
            let _ = child.stderr.take().map(|mut s| s.read_to_string(&mut text));
            return Err(curl_error(&text));
        }
        if checksum(key, &part)? != sha256 {
            let _ = std::fs::remove_file(&part);
            return Err("The downloaded file is damaged or was changed. It was deleted.".into());
        }
    }
    std::fs::rename(&part, path).map_err(|e| e.to_string())
}

impl Program {
    pub fn key(&self) -> &'static str {
        self.folder
    }

    fn server(&self) -> Option<PathBuf> {
        Some(home().ok()?.join(self.folder).join(SERVER))
    }

    pub fn installed(&self) -> bool {
        self.server().is_some_and(|p| p.is_file())
    }

    pub fn download(&'static self) {
        start(self.folder, self.size, move |key| {
            let home = home()?;
            let archive = home.join(self.archive);
            fetch(key, &format!("{RELEASE}{}", self.archive), &archive, self.sha256, false)?;
            step(key, "Unpacking", self.size)?;
            let staged = home.join(format!("{}.new", self.folder));
            let _ = std::fs::remove_dir_all(&staged);
            std::fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
            let out = system_program("tar")
                .arg("-xf")
                .arg(&archive)
                .arg("-C")
                .arg(&staged)
                .args(["--strip-components", "1", "Release/whisper-server.exe", "Release/*.dll"])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("tar does not start: {e}"))?;
            if !out.status.success() {
                return Err(format!("The archive cannot be unpacked: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            let folder = home.join(self.folder);
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::rename(&staged, &folder).map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&archive);
            Ok(())
        });
    }

    pub fn remove(&self) -> Result<(), String> {
        std::fs::remove_dir_all(home()?.join(self.folder)).map_err(|e| format!("It cannot be removed while it runs: {e}"))
    }
}

/// A graphics card that the NVIDIA program can use.
pub fn nvidia_present() -> bool {
    cfg!(windows) && std::env::var_os("SystemRoot").is_some_and(|r| Path::new(&r).join("System32").join("nvcuda.dll").is_file())
}

/// The path of a chosen model: a downloaded one by its file name, or any file by its full path.
pub fn model_path(name: &str) -> Option<PathBuf> {
    let given = Path::new(name);
    let path = if given.is_absolute() {
        given.to_path_buf()
    } else {
        home().ok()?.join("models").join(given.file_name().filter(|f| *f == given.as_os_str())?)
    };
    path.is_file().then_some(path)
}

/// Downloaded models that are not in [`MODELS`], with their sizes.
pub fn other_models() -> Vec<(String, u64)> {
    let Ok(home) = home() else { return Vec::new() };
    let mut found: Vec<_> = std::fs::read_dir(home.join("models"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?.len())))
        .filter(|f| f.0.ends_with(".bin") && MODELS.iter().all(|m| m.file != f.0))
        .collect();
    found.sort();
    found
}

pub fn download_model(m: &'static Model) {
    let url = format!("https://huggingface.co/{MODELS_REPO}/resolve/main/{}", m.file);
    start(m.file, m.size, move |key| fetch(key, &url, &home()?.join("models").join(m.file), m.sha256, false));
}

pub fn download_remote(r: &Remote) {
    let (r, file) = (r.clone(), r.file());
    start(&file.clone(), r.size, move |key| {
        let path: String = r.path.split('/').map(escape).collect::<Vec<_>>().join("/");
        let url = format!("https://huggingface.co/{}/resolve/{}/{path}", r.repo, escape(&r.revision));
        // The first bytes tell a model of whisper.cpp from the many other kinds of .bin files.
        if read_small(&url, &["--range", "0-3"])?.get(..4) != Some(MAGIC) {
            return Err("This is no whisper.cpp model. Look for a file named like ggml-small.bin.".into());
        }
        fetch(key, &url, &home()?.join("models").join(&file), &r.sha256, true)
    });
}

pub fn remove_model(file: &str) -> Result<(), String> {
    if Path::new(file).is_absolute() {
        return Err("A file of your own is not deleted here.".into());
    }
    std::fs::remove_file(model_path(file).ok_or("it is not downloaded")?).map_err(|e| format!("It cannot be removed while it runs: {e}"))
}

fn escape(part: &str) -> String {
    part.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Source {
    File(PathBuf),
    Repo { repo: String, revision: String, file: Option<String> },
}

/// A model file on disk, `owner/repository`, `owner/repository/file.bin` or a link to one of them on Hugging Face.
fn source(text: &str) -> Result<Source, String> {
    let text = text.trim().trim_matches('"');
    if Path::new(text).is_absolute() {
        return if Path::new(text).is_file() { Ok(Source::File(text.into())) } else { Err("This file does not exist.".into()) };
    }
    let rest = ["https://huggingface.co/", "https://hf.co/", "huggingface.co/", "hf.co/"].iter().find_map(|p| text.strip_prefix(p)).unwrap_or(text);
    let rest = rest.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
    let parts: Vec<&str> = rest.split('/').collect();
    let plain = |p: &&str| !p.is_empty() && !p.starts_with('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if text.contains("://") && rest == text || parts.len() < 2 || !parts[..2].iter().all(plain) {
        return Err("Enter owner/repository, a link to Hugging Face or the full path of a .bin file.".into());
    }
    let repo = parts[..2].join("/");
    let (revision, file) = match &parts[2..] {
        ["resolve" | "blob" | "tree", revision, file @ ..] => (revision.to_string(), file.join("/")),
        file => ("main".into(), file.join("/")),
    };
    Ok(Source::Repo { repo, revision, file: Some(file).filter(|f| !f.is_empty()) })
}

/// The model files in a repository's file list.
fn models_in(list: &Value, repo: &str, revision: &str, file: Option<&str>) -> Vec<Remote> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let path = f["path"].as_str()?;
            let sum = f["lfs"]["oid"].as_str().filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))?;
            (path.ends_with(".bin") && file.is_none_or(|wanted| path == wanted)).then(|| Remote {
                repo: repo.into(), revision: revision.into(), path: path.into(), size: f["size"].as_u64().unwrap_or(0), sha256: sum.to_ascii_lowercase(),
            })
        })
        .collect()
}

/// Looks up what the player typed. A file on disk is returned at once; the files of a repository follow in [`found`].
pub fn find(text: &str) -> Result<Option<PathBuf>, String> {
    let (repo, revision, file) = match source(text)? {
        Source::File(path) => {
            let mut start = [0u8; 4];
            let read = std::fs::File::open(&path).and_then(|mut f| f.read_exact(&mut start));
            return if read.is_ok() && &start == MAGIC { Ok(Some(path)) } else { Err("This is no whisper.cpp model.".into()) };
        }
        Source::Repo { repo, revision, file } => (repo, revision, file),
    };
    {
        let mut b = board();
        if b.searching {
            return Ok(None);
        }
        (b.searching, b.found) = (true, None);
    }
    let spawned = std::thread::Builder::new().name("clanker model search".into()).spawn(move || {
        let url = format!("https://huggingface.co/api/models/{repo}/tree/{}?recursive=true", escape(&revision));
        let found = read_small(&url, &[]).and_then(|bytes| {
            let list = serde_json::from_slice(&bytes).map_err(|_| "Hugging Face sent no file list.".to_string())?;
            let found = models_in(&list, &repo, &revision, file.as_deref());
            if found.is_empty() { Err("There is no .bin model in this repository.".into()) } else { Ok(found) }
        });
        let mut b = board();
        (b.searching, b.found) = (false, Some(found));
    });
    if let Err(e) = spawned {
        board().searching = false;
        return Err(e.to_string());
    }
    Ok(None)
}

pub fn found() -> Option<Result<Vec<Remote>, String>> {
    board().found.clone()
}

// Recognition.

/// What is missing before Whisper can be used.
pub fn missing(s: &Settings) -> Option<String> {
    if program(s).is_none() {
        return Some(if s.engine == Engine::Own { "Enter the path of whisper-server.".into() } else { "Download the Whisper program first.".into() });
    }
    model_path(&s.whisper_model).is_none().then(|| "Download a speech model and choose it.".into())
}

fn program(s: &Settings) -> Option<PathBuf> {
    match s.engine {
        Engine::Own => Some(PathBuf::from(&s.whisper_path)).filter(|p| p.is_absolute() && p.is_file()),
        engine => PROGRAMS.iter().find(|p| p.engine == engine)?.server().filter(|p| p.is_file()),
    }
}

/// A running whisper-server with one model. It listens on the loopback interface at a secret path.
pub struct Server {
    child: Child,
    port: u16,
    path: String,
    key: (PathBuf, PathBuf),
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    /// Takes the running server when it has the chosen program and model, else starts one. That takes seconds, and
    /// the very first start on a graphics card up to a minute, in which the driver compiles the program for it.
    pub fn ready(slot: &mut Option<Self>, s: &Settings, language: &str) -> Result<(), String> {
        if let Some(e) = missing(s) {
            return Err(e);
        }
        let key = (program(s).ok_or("no program")?, model_path(&s.whisper_model).ok_or("no model")?);
        if let Some(server) = slot && server.key == key && matches!(server.child.try_wait(), Ok(None)) {
            return Ok(());
        }
        *slot = None;
        // The port is free again when the server takes it.
        let port = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
        let path = format!("/{}", super::mcp::random_token());
        let threads = std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).clamp(2, 8));
        let mut command = Command::new(&key.0);
        command
            .arg("-m")
            .arg(&key.1)
            .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--request-path", &path, "-nt", "-t", &threads.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(folder) = key.0.parent() {
            command.current_dir(folder);
        }
        hide(&mut command);
        let child = command.spawn().map_err(|e| format!("Whisper does not start: {e}"))?;
        #[cfg(windows)]
        if let Err(e) = crate::stablepath::end_with_this_process(&child) {
            eprintln!("clanker: whisper-server is not bound to this process: {e}");
        }
        let mut server = Self { child, port, path, key };
        let end = Instant::now() + Duration::from_secs(90);
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            if let Ok(Some(status)) = server.child.try_wait() {
                return Err(format!("Whisper ended while it loaded the model ({status}). Is the memory large enough for it?"));
            }
            if Instant::now() > end {
                return Err("Whisper does not finish loading the model.".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        server.recognize(&super::voice::wav(&vec![0.0; super::voice::RATE as usize]), "", language, Duration::from_secs(240))?;
        *slot = Some(server);
        Ok(())
    }

    fn recognize(&self, wav: &[u8], names: &str, language: &str, wait: Duration) -> Result<String, String> {
        const BOUNDARY: &str = "clanker-4b1f6c02d7";
        let mut body = Vec::with_capacity(wav.len() + 1024);
        for (name, value) in [("response_format", "json"), ("temperature", "0.0"), ("language", language), ("prompt", names)] {
            body.extend(format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").bytes());
        }
        body.extend(format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"voice.wav\"\r\nContent-Type: audio/wav\r\n\r\n").bytes());
        body.extend(wav);
        body.extend(format!("\r\n--{BOUNDARY}--\r\n").bytes());
        let mut answer = Vec::new();
        let mut talk = || -> std::io::Result<()> {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port))?;
            stream.set_read_timeout(Some(wait))?;
            stream.write_all(
                format!(
                    "POST {}/inference HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Type: multipart/form-data; boundary={BOUNDARY}\r\nContent-Length: {}\r\n\r\n",
                    self.path, self.port, body.len()
                )
                .as_bytes(),
            )?;
            stream.write_all(&body)?;
            stream.take(1 << 20).read_to_end(&mut answer)?;
            Ok(())
        };
        talk().map_err(|e| format!("Whisper does not answer: {e}"))?;
        answer_text(&answer)
    }
}

/// The words in the server's reply.
fn answer_text(answer: &[u8]) -> Result<String, String> {
    let split = answer.windows(4).position(|w| w == b"\r\n\r\n").ok_or("Whisper sent no answer.")?;
    let head = String::from_utf8_lossy(&answer[..split]);
    let value: Value = serde_json::from_slice(&answer[split + 4..]).unwrap_or_default();
    if !head.starts_with("HTTP/1.1 200") {
        return Err(format!("Whisper: {}", value["error"].as_str().or(head.lines().next()).unwrap_or("refused")));
    }
    Ok(spoken(value["text"].as_str().ok_or("Whisper sent no text.")?))
}

/// Leaves out what Whisper notes about other sounds, such as `[BLANK_AUDIO]` or `(music)`.
fn spoken(text: &str) -> String {
    let (mut out, mut inside) = (String::new(), 0);
    for c in text.chars() {
        match c {
            '[' | '(' => inside += 1,
            ']' | ')' => inside = (inside - 1).max(0),
            '♪' | '*' => {}
            c if inside == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Recognizes a recording, again and again while it grows, and once more when it has ended.
pub fn listen(slot: &mut Option<Server>, s: &Settings, sound: &Sound, names: &str, live: &mut dyn FnMut(&str)) -> Result<String, String> {
    const STEP: f32 = 0.4;
    /// A slower computer writes the words only at the end, so that the last pass does not have to wait.
    const LIVE_LIMIT: Duration = Duration::from_millis(1500);
    let language = if s.language.is_empty() { "auto" } else { &s.language };
    Server::ready(slot, s, language)?;
    let server = slot.as_ref().ok_or("Whisper is not running")?;
    let (mut seen, mut took) = (0.0f32, Duration::ZERO);
    while !sound.ended() {
        let seconds = sound.seconds();
        if took > LIVE_LIMIT || seconds < 0.8 || seconds - seen < STEP {
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        seen = seconds;
        // So far there may be only silence.
        let Ok(wav) = sound.wav() else { continue };
        let begun = Instant::now();
        live(&server.recognize(&wav, names, language, Duration::from_secs(60))?);
        took = begun.elapsed();
    }
    server.recognize(&sound.wav()?, names, language, Duration::from_secs(120))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_sources_are_read_in_every_form() {
        let repo = |repo: &str, revision: &str, file: Option<&str>| Ok(Source::Repo { repo: repo.into(), revision: revision.into(), file: file.map(str::to_string) });
        assert_eq!(source(" owner/whisper-small "), repo("owner/whisper-small", "main", None));
        assert_eq!(source("owner/repo/sub/ggml-x.bin"), repo("owner/repo", "main", Some("sub/ggml-x.bin")));
        assert_eq!(source("https://huggingface.co/owner/repo/blob/v1/ggml-x.bin?download=true"), repo("owner/repo", "v1", Some("ggml-x.bin")));
        assert_eq!(source("https://huggingface.co/owner/repo/tree/main"), repo("owner/repo", "main", None));
        for bad in ["", "whisper", "https://example.com/owner/repo", "../..", "owner/re po", "owner/repo\" x"] {
            assert!(source(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_checkable_models_are_offered() {
        let sum = "AB".repeat(32);
        let list = json!([
            { "path": "ggml-a.bin", "size": 5, "lfs": { "oid": sum } }, { "path": "README.md", "size": 1 },
            { "path": "ggml-b.bin", "size": 5 }, { "path": "x/ggml-c.bin", "size": 7, "lfs": { "oid": sum } },
        ]);
        let found = models_in(&list, "o/r", "main", None);
        assert_eq!(found.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["ggml-a.bin", "x/ggml-c.bin"]);
        assert_eq!((found[1].file().as_str(), found[1].sha256.as_str()), ("o_r_x_ggml-c.bin", sum.to_lowercase().as_str()));
        assert_eq!(models_in(&list, "o/r", "main", Some("x/ggml-c.bin")).len(), 1);
    }

    #[test]
    fn answers_lose_the_notes_about_other_sounds() {
        let reply = |status: &str, body: &str| format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\r\n{body}").into_bytes();
        assert_eq!(answer_text(&reply("200 OK", r#"{"text":" Spawn ten\n Fallen. [BLANK_AUDIO] (music)"}"#)).unwrap(), "Spawn ten Fallen.");
        assert!(answer_text(&reply("400 Bad Request", r#"{"error":"no file"}"#)).unwrap_err().contains("no file"));
        assert!(answer_text(b"junk").is_err());
    }

    #[test]
    fn a_model_name_cannot_leave_its_folder() {
        for name in ["", "../settings.json", "a/b.bin", ".."] {
            assert!(model_path(name).is_none(), "{name}");
        }
    }

    /// The downloads work, a stopped one leaves nothing behind, and the downloaded program understands a recording.
    #[test]
    #[ignore = "downloads 90 MB"]
    fn whisper_is_downloaded_and_understands_speech() {
        use crate::mods::clanker::settings::{Engine, Settings, Speech};
        use crate::mods::clanker::{voice::Recording, whisper};
        use std::time::{Duration, Instant};
        let wait = |key: &str| {
            let begun = Instant::now();
            while let Some(t) = whisper::transfer(key) {
                if let Some(e) = t.failed {
                    return Err(e);
                }
                assert!(begun.elapsed() < Duration::from_secs(90), "{key} takes too long: {} of {}", t.done, t.total);
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        };
        let program = &whisper::PROGRAMS[0];
        program.download();
        wait(program.key()).unwrap();
        assert!(program.installed());
        let big = whisper::MODELS.iter().max_by_key(|m| m.size).unwrap();
        whisper::download_model(big);
        std::thread::sleep(Duration::from_millis(1500));
        whisper::cancel(big.file);
        wait(big.file).unwrap();
        assert!(whisper::model_path(big.file).is_none());
        // The same file through the search for other models.
        whisper::find("https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-tiny.bin").unwrap();
        while whisper::transferring() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let remote = whisper::found().unwrap().unwrap().remove(0);
        whisper::download_remote(&remote);
        wait(&remote.file()).unwrap();
        assert_eq!(whisper::other_models().len(), 1);

        let settings = Settings { speech: Speech::Whisper, engine: Engine::Processor, whisper_model: remote.file(), ..Default::default() };
        assert_eq!(whisper::missing(&settings), None);
        let recording = Recording::play(std::env::var_os("THEORYCRAFTER_SPOKEN").expect("THEORYCRAFTER_SPOKEN").into()).unwrap();
        let (mut server, mut live) = (None, Vec::new());
        let text = whisper::listen(&mut server, &settings, &recording.sound, "Diablo II.", &mut |t| live.push(t.to_string())).unwrap();
        println!("live: {live:#?}\nend: {text}");
        assert!(!live.is_empty() && text.to_lowercase().contains("monsters"), "{text}");
        drop(server);
        whisper::remove_model(&remote.file()).unwrap();
        program.remove().unwrap();
        let left: Vec<_> = std::fs::read_dir(whisper::home().unwrap()).unwrap().flatten().flat_map(|e| std::fs::read_dir(e.path()).into_iter().flatten().flatten().map(|f| f.path()).collect::<Vec<_>>()).collect();
        assert!(left.is_empty(), "{left:?}");
    }
}
