//! The client's own lines (stdout, stderr) written to a log file by a thread instead of the printing one.
//!
//! A launcher gives the client a file for both streams, and a print is then a write to the disk: on a busy disk the frame
//! thread waited 50-950 ms in it. [`start`] puts a pipe in front of each stream that is a regular file (a terminal or a pipe
//! stays as it is); one thread empties the pipe into memory, another writes the lines to the file in their order. Both
//! streams share one pipe when they are the same file. [`finish`] gives the streams their file back and returns once
//! every line printed before is written; [`crash`] does the same for the crash handlers and [`flush`] only waits.
//! `D2R_ASYNC_OUTPUT=0`: off.

use std::fs::File;
use std::io::{BufRead, BufReader, PipeWriter, Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

/// Longest wait of [`finish`] for a disk that does not answer.
const FINISH_WAIT: Duration = Duration::from_secs(5);
/// The same for a process that crashes.
const CRASH_WAIT: Duration = Duration::from_secs(2);
/// The line [`flush`] sends through a pipe to learn that everything before it is written.
const MARK: &[u8] = b"\0d2r-client output flush\n";

/// A stream without a pipe in [`FILES`] and [`PIPES`].
const NONE: isize = -1;
/// The raw file behind each redirected stream, taken once by whoever restores it.
static FILES: [AtomicIsize; 2] = [AtomicIsize::new(NONE), AtomicIsize::new(NONE)];
/// The raw pipe of each redirected stream; open to the process end.
static PIPES: [AtomicIsize; 2] = [AtomicIsize::new(NONE), AtomicIsize::new(NONE)];
/// [`MARK`]s sent, and those with everything before them written.
static SENT: AtomicUsize = AtomicUsize::new(0);
static FLUSHED: AtomicUsize = AtomicUsize::new(0);

enum Item {
    Line(Vec<u8>),
    Flush,
}

/// One pipe in front of a file.
struct Channel {
    file: File,
    pipe: PipeWriter,
}

impl Channel {
    fn new(file: File) -> std::io::Result<Self> {
        let (reader, pipe) = std::io::pipe()?;
        pump(reader, file.try_clone()?, &FLUSHED)?;
        Ok(Self { file, pipe })
    }
}

/// Moves the lines of `source` to `sink` on two threads; `flushed` counts each [`MARK`] once all before it is written.
fn pump(source: impl Read + Send + 'static, mut sink: impl Write + Send + 'static, flushed: &'static AtomicUsize) -> std::io::Result<()> {
    let (lines, queue) = mpsc::channel();
    std::thread::Builder::new().name("log-write".into()).spawn(move || {
        for item in queue {
            match item {
                Item::Line(line) => {
                    let _ = sink.write_all(&line); // a full disk loses log lines, as a print does
                }
                Item::Flush => {
                    flushed.fetch_add(1, Ordering::AcqRel);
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
            if !line.is_empty() && lines.send(Item::Line(line)).is_err() {
                break;
            }
            if mark && lines.send(Item::Flush).is_err() {
                break;
            }
        }
    })?;
    Ok(())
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
        let (pipe, file) = (sys::raw(&next.channels[channel].pipe), sys::raw(&next.channels[channel].file));
        if sys::point(stream, pipe) {
            FILES[stream].store(file, Ordering::Release);
            PIPES[stream].store(pipe, Ordering::Release);
            next.streams[stream] = Some(channel);
        }
    }
    if !next.channels.is_empty() {
        *active = Some(next);
    }
}

/// Gives the streams their files back and waits until every line printed before is written.
pub fn finish() {
    let Some(done) = active().take() else { return };
    let _ = std::io::stdout().flush();
    restore();
    let written = flush(FINISH_WAIT);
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

/// Gives the streams their files back; false when they already have them.
fn restore() -> bool {
    let mut any = false;
    for (stream, file) in FILES.iter().enumerate() {
        let file = file.swap(NONE, Ordering::AcqRel);
        any |= file != NONE && sys::point(stream, file);
    }
    any
}

/// Whether every line printed before is written within `limit`; the streams keep their pipes. Async-signal-safe on Unix.
pub fn flush(limit: Duration) -> bool {
    let pipes = [PIPES[0].load(Ordering::Acquire), PIPES[1].load(Ordering::Acquire)];
    for (stream, &pipe) in pipes.iter().enumerate() {
        if pipe == NONE || (stream == 1 && pipe == pipes[0]) {
            continue;
        }
        SENT.fetch_add(1, Ordering::AcqRel);
        if !sys::mark(pipe) {
            SENT.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
    }
    let sent = SENT.load(Ordering::Acquire);
    let end = Instant::now() + limit;
    while FLUSHED.load(Ordering::Acquire) < sent {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// [`flush`] for a panic or a hang report, after which the process may end without [`finish`].
pub fn flush_report() {
    flush(CRASH_WAIT);
}

/// For the crash handlers: direct streams again, once every line printed before is written. Async-signal-safe on Unix.
pub fn crash() {
    if restore() {
        flush(CRASH_WAIT);
    }
}

#[cfg(unix)]
mod sys {
    use std::fs::File;
    use std::os::fd::{AsFd, AsRawFd};
    use std::os::unix::fs::MetadataExt;

    pub fn raw(handle: &impl AsRawFd) -> isize {
        handle.as_raw_fd() as isize
    }

    pub fn regular_file(stream: usize) -> Option<File> {
        let fd = if stream == 0 { std::io::stdout().as_fd().try_clone_to_owned() } else { std::io::stderr().as_fd().try_clone_to_owned() };
        let file = File::from(fd.ok()?);
        file.metadata().ok()?.is_file().then_some(file)
    }

    pub fn same_file(a: &File, b: &File) -> bool {
        matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino())
    }

    pub fn point(stream: usize, fd: isize) -> bool {
        // SAFETY: both descriptors are open; `dup2` replaces the stream's atomically.
        unsafe { libc::dup2(fd as i32, stream as i32 + 1) >= 0 }
    }

    /// Sends the mark unless the pipe stays full (its reader is gone or stuck).
    pub fn mark(pipe: isize) -> bool {
        let mut ready = libc::pollfd { fd: pipe as i32, events: libc::POLLOUT, revents: 0 };
        // SAFETY: the pipe stays open to the process end, the buffers are valid; both calls are async-signal-safe.
        unsafe {
            libc::poll(&mut ready, 1, super::CRASH_WAIT.as_millis() as i32) == 1
                && libc::write(pipe as i32, super::MARK.as_ptr().cast(), super::MARK.len()) == super::MARK.len() as isize
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::File;
    use std::io::Write;
    use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, FILE_TYPE_DISK, GetFileInformationByHandle, GetFileType};
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};

    pub fn raw(handle: &impl AsRawHandle) -> isize {
        handle.as_raw_handle() as isize
    }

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

    pub fn point(stream: usize, handle: isize) -> bool {
        // SAFETY: the handle stays open to the process end (`finish` keeps file and pipe).
        unsafe { SetStdHandle(if stream == 0 { STD_OUTPUT_HANDLE } else { STD_ERROR_HANDLE }, handle as _) != 0 }
    }

    /// Sends the mark from a thread of its own: a write to a full pipe waits without limit.
    pub fn mark(pipe: isize) -> bool {
        let send = move || {
            // SAFETY: the pipe stays open to the process end and `ManuallyDrop` leaves it open.
            let mut pipe = std::mem::ManuallyDrop::new(unsafe { File::from_raw_handle(pipe as _) });
            let _ = pipe.write_all(super::MARK);
        };
        std::thread::Builder::new().name("log-mark".into()).spawn(send).is_ok()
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
        static FLUSHED: AtomicUsize = AtomicUsize::new(0);
        pump(reader, Stuck(file.clone(), closed), &FLUSHED).unwrap();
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
        assert_eq!(FLUSHED.load(Ordering::Acquire), 0);
        drop(gate);
        let end = Instant::now() + Duration::from_secs(20);
        while FLUSHED.load(Ordering::Acquire) == 0 {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
        all.extend_from_slice(b"no line end");
        assert!(*file.lock().unwrap() == all);
    }

    const CHILD: &str = "D2R_ASYNC_OUTPUT_TEST_CHILD";

    /// The child of a test: asynchronous output and 4000 lines on both streams in turn.
    fn print_lines() {
        start();
        assert!(active().as_ref().is_some_and(|a| a.channels.len() == 1 && a.streams == [Some(0), Some(0)]));
        for i in 0..2000 {
            let _ = writeln!(std::io::stdout(), "\nline {} out", 2 * i);
            let _ = writeln!(std::io::stderr(), "line {} err", 2 * i + 1);
        }
    }

    /// Runs the test `name` as a child with one file for both streams: its end, the numbers of its lines, its output.
    fn child(name: &str) -> (std::process::ExitStatus, Vec<usize>, String) {
        let path = std::env::temp_dir().join(format!("d2r-async-output-{name}-{}.log", std::process::id()));
        let file = File::create(&path).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("diag::async_output::tests::{name}"), "--nocapture"])
            .env(CHILD, "1")
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .status()
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(!text.contains('\0'));
        let seen = text.lines().filter_map(|l| l.strip_prefix("line ")?.split(' ').next()?.parse().ok()).collect();
        (status, seen, text)
    }

    #[test]
    fn a_process_keeps_every_line_in_order_to_its_end() {
        if std::env::var_os(CHILD).is_some() {
            print_lines();
            finish();
            let _ = writeln!(std::io::stderr(), "line 4000 direct");
            std::process::exit(0);
        }
        let (status, seen, text) = child("a_process_keeps_every_line_in_order_to_its_end");
        assert!(status.success(), "{text}");
        assert_eq!(seen, (0..=4000).collect::<Vec<_>>());
    }

    #[test]
    fn a_hard_fault_keeps_every_line_before_its_report() {
        if std::env::var_os(CHILD).is_some() {
            crate::diag::os_crash::install();
            print_lines();
            // SAFETY: none; the write to an unmapped page is the fault under test.
            unsafe { std::ptr::write_volatile(std::hint::black_box(8usize) as *mut u32, 1) };
            std::process::exit(0);
        }
        let (status, seen, text) = child("a_hard_fault_keeps_every_line_before_its_report");
        assert!(!status.success(), "{text}");
        assert_eq!(seen, (0..4000).collect::<Vec<_>>());
        assert!(text.find("d2r-client fatal ") > text.find("line 3999 "), "{text}");
    }
}
