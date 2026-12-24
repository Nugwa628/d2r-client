//! The client's own lines (stdout, stderr) written to a log file by a thread instead of the printing one.
//!
//! A launcher gives the client a file for both streams, and a print is then a write to the disk: on a busy disk the frame
//! thread waited 50-950 ms in it. [`start`] puts a pipe in front of each stream that is a regular file (a terminal or a pipe
//! stays as it is); one thread empties the pipe into memory, another writes the lines to the file in their order. Both
//! streams share one pipe when they are the same file. [`finish`] gives the streams their file back and returns once
//! every line printed before is written. `D2R_ASYNC_OUTPUT=0`: off.

use std::fs::File;
use std::io::{BufRead, BufReader, PipeWriter, Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

/// Longest wait of [`finish`] for a disk that does not answer.
const FINISH_WAIT: Duration = Duration::from_secs(5);
/// The line [`finish`] sends through a pipe to learn that everything before it is written.
const MARK: &[u8] = b"\0d2r-client output flush\n";

/// Lines read from a pipe and not yet in their file, for the crash handler.
static PENDING: AtomicUsize = AtomicUsize::new(0);

enum Item {
    Line(Vec<u8>),
    Flush,
}

/// One pipe in front of a file.
struct Channel {
    file: File,
    pipe: PipeWriter,
    flushed: mpsc::Receiver<()>,
}

impl Channel {
    fn new(file: File) -> std::io::Result<Self> {
        let (reader, pipe) = std::io::pipe()?;
        let flushed = pump(reader, file.try_clone()?)?;
        Ok(Self { file, pipe, flushed })
    }

    /// Whether every line sent before is written.
    fn flush(&mut self) -> bool {
        self.pipe.write_all(MARK).is_ok() && self.flushed.recv_timeout(FINISH_WAIT).is_ok()
    }
}

/// Moves the lines of `source` to `sink` on two threads; the receiver hears of each [`MARK`] once all before it is written.
fn pump(source: impl Read + Send + 'static, mut sink: impl Write + Send + 'static) -> std::io::Result<mpsc::Receiver<()>> {
    let (lines, queue) = mpsc::channel();
    let (flushed, heard) = mpsc::channel();
    std::thread::Builder::new().name("log-write".into()).spawn(move || {
        for item in queue {
            match item {
                Item::Line(line) => {
                    let _ = sink.write_all(&line); // a full disk loses log lines, as a print does
                    PENDING.fetch_sub(1, Ordering::AcqRel);
                }
                Item::Flush => {
                    let _ = flushed.send(());
                }
            }
        }
    })?;
    std::thread::Builder::new().name("log-read".into()).spawn(move || {
        let mut source = BufReader::with_capacity(64 * 1024, source);
        loop {
            let mut line = Vec::new();
            if !matches!(source.read_until(b'\n', &mut line), Ok(n) if n > 0) {
                break;
            }
            let mark = line.ends_with(MARK);
            if mark {
                line.truncate(line.len() - MARK.len());
            }
            if !line.is_empty() {
                PENDING.fetch_add(1, Ordering::AcqRel);
                if lines.send(Item::Line(line)).is_err() {
                    break;
                }
            }
            if mark && lines.send(Item::Flush).is_err() {
                break;
            }
        }
    })?;
    Ok(heard)
}

/// The channel index of stdout and stderr, and the channels.
struct Active {
    streams: [Option<usize>; 2],
    channels: Vec<Channel>,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

fn active() -> std::sync::MutexGuard<'static, Option<Active>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Puts the pipes in place; a refusal leaves the streams as they are.
pub fn start() {
    if std::env::var("D2R_ASYNC_OUTPUT").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    let mut active = active();
    if active.is_some() {
        return;
    }
    let mut next = Active { streams: [None, None], channels: Vec::new() };
    for stream in 0..2 {
        let Some(file) = sys::regular_file(stream) else { continue };
        let known = next.channels.iter().position(|c| sys::same_file(&c.file, &file));
        let channel = match known {
            Some(i) => i,
            None => match Channel::new(file) {
                Ok(c) => {
                    next.channels.push(c);
                    next.channels.len() - 1
                }
                Err(e) => {
                    eprintln!("d2r-client output: stream {} stays direct ({e})", stream + 1);
                    continue;
                }
            },
        };
        if sys::set(stream, &next.channels[channel].pipe, &next.channels[channel].file) {
            next.streams[stream] = Some(channel);
        }
    }
    if !next.channels.is_empty() {
        *active = Some(next);
    }
}

/// Gives the streams their files back and waits until every line printed before is written.
pub fn finish() {
    let Some(mut done) = active().take() else { return };
    let _ = std::io::stdout().flush();
    for (stream, channel) in done.streams.iter().enumerate() {
        if let Some(c) = channel.map(|i| &done.channels[i]) {
            sys::restore(stream, &c.file);
        }
    }
    let written = done.channels.iter_mut().all(Channel::flush);
    // Another thread may still be printing through a handle it read before: the pipes stay open to the process end.
    std::mem::forget(done);
    if !written {
        eprintln!("d2r-client output: the log file did not take every line within {} s", FINISH_WAIT.as_secs());
    }
}

/// [`finish`] when dropped.
pub struct AtExit;

impl Drop for AtExit {
    fn drop(&mut self) {
        finish();
    }
}

/// The stderr of a child process: the file itself, so that the child does not depend on this process.
pub fn child_stderr() -> Stdio {
    let active = active();
    let file = active.as_ref().and_then(|a| a.channels[a.streams[1]?].file.try_clone().ok());
    file.map_or_else(Stdio::inherit, Stdio::from)
}

/// For the signal handler: direct streams again, and up to 0.2 s for the lines under way. Async-signal-safe.
#[cfg(unix)]
pub fn restore_in_signal() {
    if !sys::restore_all() {
        return;
    }
    for _ in 0..10 {
        // SAFETY: `nanosleep` is async-signal-safe and gets a valid interval.
        unsafe { libc::nanosleep(&libc::timespec { tv_sec: 0, tv_nsec: 20_000_000 }, std::ptr::null_mut()) };
        if PENDING.load(Ordering::Acquire) == 0 {
            break;
        }
    }
}

#[cfg(unix)]
mod sys {
    use std::fs::File;
    use std::io::PipeWriter;
    use std::os::fd::{AsFd, AsRawFd};
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicI32, Ordering};

    /// The file descriptor behind each redirected stream, for the signal handler; -1: direct.
    static FILES: [AtomicI32; 2] = [AtomicI32::new(-1), AtomicI32::new(-1)];

    pub fn regular_file(stream: usize) -> Option<File> {
        let fd = if stream == 0 { std::io::stdout().as_fd().try_clone_to_owned() } else { std::io::stderr().as_fd().try_clone_to_owned() };
        let file = File::from(fd.ok()?);
        file.metadata().ok()?.is_file().then_some(file)
    }

    pub fn same_file(a: &File, b: &File) -> bool {
        matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino())
    }

    fn point(stream: usize, fd: i32) -> bool {
        // SAFETY: both descriptors are open; `dup2` replaces the stream's atomically.
        unsafe { libc::dup2(fd, stream as i32 + 1) >= 0 }
    }

    pub fn set(stream: usize, pipe: &PipeWriter, file: &File) -> bool {
        let set = point(stream, pipe.as_raw_fd());
        if set {
            FILES[stream].store(file.as_raw_fd(), Ordering::Release);
        }
        set
    }

    pub fn restore(stream: usize, file: &File) {
        FILES[stream].store(-1, Ordering::Release);
        point(stream, file.as_raw_fd());
    }

    pub fn restore_all() -> bool {
        let mut any = false;
        for (stream, file) in FILES.iter().enumerate() {
            let fd = file.swap(-1, Ordering::AcqRel);
            any |= fd >= 0 && point(stream, fd);
        }
        any
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::File;
    use std::io::PipeWriter;
    use std::os::windows::io::{AsHandle, AsRawHandle, RawHandle};
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, FILE_TYPE_DISK, GetFileInformationByHandle, GetFileType};
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};

    pub fn regular_file(stream: usize) -> Option<File> {
        let handle = if stream == 0 { std::io::stdout().as_handle().try_clone_to_owned() } else { std::io::stderr().as_handle().try_clone_to_owned() };
        let file = File::from(handle.ok()?);
        // SAFETY: `file` owns an open handle.
        (unsafe { GetFileType(file.as_raw_handle() as _) } == FILE_TYPE_DISK).then_some(file)
    }

    fn id(file: &File) -> Option<(u32, u32, u32)> {
        // SAFETY: an all-zero value is valid for this plain structure.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open and `info` outlives the call.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } != 0;
        ok.then_some((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
    }

    pub fn same_file(a: &File, b: &File) -> bool {
        id(a).is_some_and(|a| Some(a) == id(b))
    }

    fn point(stream: usize, handle: RawHandle) -> bool {
        // SAFETY: the handle stays open to the process end (`finish` keeps file and pipe).
        unsafe { SetStdHandle(if stream == 0 { STD_OUTPUT_HANDLE } else { STD_ERROR_HANDLE }, handle as _) != 0 }
    }

    pub fn set(stream: usize, pipe: &PipeWriter, _file: &File) -> bool {
        point(stream, pipe.as_raw_handle())
    }

    pub fn restore(stream: usize, file: &File) {
        point(stream, file.as_raw_handle());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A file that takes nothing until the gate opens.
    struct Stuck(Arc<Mutex<Vec<u8>>>, mpsc::Receiver<()>);
    impl Write for Stuck {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let _ = self.1.recv();
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_print_does_not_wait_for_a_stuck_file() {
        let (reader, mut pipe) = std::io::pipe().unwrap();
        let (gate, closed) = mpsc::channel();
        let file = Arc::new(Mutex::new(Vec::new()));
        let flushed = pump(reader, Stuck(file.clone(), closed)).unwrap();
        let line = [b'x'; 1024];
        let mut all = Vec::new();
        for _ in 0..1024 {
            pipe.write_all(&line).unwrap(); // 1 MiB: more than a pipe holds
            pipe.write_all(b"\n").unwrap();
            all.extend_from_slice(&line);
            all.push(b'\n');
        }
        pipe.write_all(b"no line end").unwrap();
        pipe.write_all(MARK).unwrap();
        assert!(file.lock().unwrap().is_empty());
        assert!(flushed.try_recv().is_err());
        drop(gate);
        flushed.recv_timeout(Duration::from_secs(20)).unwrap();
        all.extend_from_slice(b"no line end");
        assert!(*file.lock().unwrap() == all);
    }

    #[test]
    fn a_process_keeps_every_line_in_order_to_its_end() {
        const CHILD: &str = "D2R_ASYNC_OUTPUT_TEST_CHILD";
        const NAME: &str = "diag::async_output::tests::a_process_keeps_every_line_in_order_to_its_end";
        if std::env::var_os(CHILD).is_some() {
            start();
            assert!(active().as_ref().is_some_and(|a| a.channels.len() == 1 && a.streams == [Some(0), Some(0)]));
            for i in 0..2000 {
                let _ = writeln!(std::io::stdout(), "\nline {} out", 2 * i);
                let _ = writeln!(std::io::stderr(), "line {} err", 2 * i + 1);
            }
            finish();
            let _ = writeln!(std::io::stderr(), "line 4000 direct");
            std::process::exit(0);
        }
        let path = std::env::temp_dir().join(format!("d2r-async-output-{}.log", std::process::id()));
        let file = File::create(&path).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(CHILD, "1")
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .status()
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(status.success(), "{text}");
        let seen: Vec<usize> = text.lines().filter_map(|l| l.strip_prefix("line ")?.split(' ').next()?.parse().ok()).collect();
        assert_eq!(seen, (0..=4000).collect::<Vec<_>>());
        assert!(!text.contains('\0'));
    }
}
