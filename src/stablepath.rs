//! The client runs from one path on every start, whatever folder it was unpacked into.
//!
//! Windows keeps the graphics driver's compiled pipeline states per program path. A client started from a
//! new folder compiled every pipeline again. GPU results (connected first join, level 1 character, the same
//! day and host): from a never-used folder the loading screen ended after 9.0 to 16.1 s with 57 to 79 s of
//! driver compile time summed over the threads; from a never-used folder started through a directory
//! junction that an earlier run had used, after 4.8 and 5.2 s with 0.01 and 0.06 s. Other program bytes at a used path stayed
//! fast (4.8 s), a used folder reached through a new junction path was slow again (7.9 s): the path as the
//! process was started decides, not the folder behind it and not the program's bytes.
//!
//! At the start the program makes `%LOCALAPPDATA%\d2r-client\app` a junction to its own folder, starts itself
//! again through it with the same arguments, waits and returns that process's exit code. Nothing is copied:
//! the files beside the program are reached through the junction. It runs in place (as before) when the
//! junction cannot be made, when a client from another folder runs through it, on a network share, and
//! with `D2R_STABLE_PATH=0`.
//!
//! The two processes end together ([`run_bound`]): the client is in a job that ends it when the first process
//! ends, a kill included, and the first process waits on the client's process and ends when it has ended.
use std::ffi::{OsStr, OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

pub(crate) const CHILD: &str = "D2R_STABLE_CHILD";
const ORIGINAL: &str = "D2R_STABLE_ORIGINAL_EXE";
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(device: *mut c_void, code: u32, input: *const c_void, input_size: u32, output: *mut c_void, output_size: u32, returned: *mut u32, overlapped: *mut c_void) -> i32;
}

/// The mount point reparse data for a junction to `target` (an absolute drive path without the `\\?\` prefix).
fn reparse_data(target: &OsStr) -> Option<Vec<u8>> {
    let print: Vec<u16> = target.encode_wide().collect();
    let substitute: Vec<u16> = OsStr::new(r"\??\").encode_wide().chain(print.iter().copied()).collect();
    let (s, p) = (substitute.len() * 2, print.len() * 2);
    let data = 8 + s + 2 + p + 2;
    if data + 8 > 16 * 1024 {
        return None;
    }
    let mut out = Vec::with_capacity(8 + data);
    out.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    for v in [data, 0, 0, s, s + 2, p] {
        out.extend((v as u16).to_le_bytes());
    }
    for unit in substitute.iter().chain([0u16].iter()).chain(print.iter()).chain([0u16].iter()) {
        out.extend(unit.to_le_bytes());
    }
    Some(out)
}

/// `path` without the `\\?\` prefix `canonicalize` gives; `None` for a network share or a device path.
fn drive_path(path: &Path) -> Option<OsString> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let prefix: Vec<u16> = OsStr::new(r"\\?\").encode_wide().collect();
    let rest = wide.strip_prefix(&prefix[..]).unwrap_or(&wide);
    let drive = rest.len() >= 3 && rest[1] == b':' as u16 && rest[2] == b'\\' as u16 && (rest[0] as u8 as char).is_ascii_alphabetic() && rest[0] < 128;
    drive.then(|| OsString::from_wide(rest))
}

/// Makes the empty folder `link` a junction to `target`.
fn make_junction(link: &Path, target: &OsStr) -> std::io::Result<()> {
    let data = reparse_data(target).ok_or_else(|| std::io::Error::other("the folder's path is too long for a junction"))?;
    std::fs::create_dir(link)?;
    let set = || -> std::io::Result<()> {
        let dir = std::fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(link)?;
        let mut returned = 0u32;
        // SAFETY: a live directory handle, an input buffer of the stated size, no output buffer, no overlapped use.
        let ok = unsafe { DeviceIoControl(dir.as_raw_handle().cast(), FSCTL_SET_REPARSE_POINT, data.as_ptr().cast(), data.len() as u32, std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut()) };
        if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    };
    set().inspect_err(|_| {
        let _ = std::fs::remove_dir(link);
    })
}

/// Walk from the drive down, keeping each ordinary component open until
/// the caller has checked the final identity. Never resolve a supplied link.
fn pin_plain(path: &Path, file: bool) -> Option<Vec<std::fs::File>> {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let mut pins = Vec::new();
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(part)
            .ok()?;
        let meta = handle.metadata().ok()?;
        let regular = if file && part == path { meta.is_file() } else { meta.is_dir() };
        if !regular || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
        pins.push(handle);
    }
    Some(pins)
}

/// Normalize only the real parent's executable. A verbatim drive path
/// must also be an ordinary spelling once the prefix is removed.
fn physical_program(exe: &Path) -> Option<PathBuf> {
    let path = PathBuf::from(drive_path(exe)?);
    if !crate::save_path::ordinary(&path) || path.to_str()?.contains('/') {
        return None;
    }
    let _pins = pin_plain(&path, true)?;
    let physical = PathBuf::from(drive_path(&path.canonicalize().ok()?)?);
    crate::save_path::ordinary(&physical).then_some(physical)
}

/// The path to start the program through, or why it runs in place (`Ok(None)`: it runs through it already).
fn stable_program(exe: &Path) -> Result<Option<PathBuf>, String> {
    let (dir, name) = (exe.parent().ok_or("the program has no folder")?, exe.file_name().ok_or("the program has no name")?);
    let local = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).ok_or("LOCALAPPDATA is not set")?;
    let link = PathBuf::from(local).join("d2r-client").join("app"); // was D2RES\app
    if dir == link {
        return Ok(None);
    }
    let program = link.join(name);
    if !crate::save_path::ordinary(&program) {
        return Err("unsupported stable program path".into());
    }
    let parent = link.parent().ok_or("missing stable folder")?;
    let _base = pin_plain(parent.parent().ok_or("missing local folder")?, false).ok_or("unsafe local folder")?;
    if let Err(e) = std::fs::symlink_metadata(parent)
        && e.kind() == std::io::ErrorKind::NotFound
    {
        std::fs::create_dir(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let _parent = pin_plain(parent, false).ok_or("unsafe stable folder")?;
    let real = std::fs::canonicalize(dir).map_err(|e| format!("the program's folder: {e}"))?;
    let target = drive_path(&real).ok_or("the program's folder is not on a local drive")?;
    let points_here = |link: &Path| std::fs::canonicalize(link).is_ok_and(|to| to == real);
    if !points_here(&link) {
        if std::fs::symlink_metadata(&link).is_ok() {
            // A client of another folder that still runs through the junction keeps it: the files beside its
            // program are looked up through it. A running program cannot be opened for writing.
            match std::fs::OpenOptions::new().write(true).open(link.join(name)) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(format!("a client of another folder runs through {}", link.display())),
            }
            // Removes the junction, never the folder behind it; a real folder with content stays (an error).
            std::fs::remove_dir(&link).map_err(|e| format!("{} is not replaced: {e}", link.display()))?;
        }
        make_junction(&link, &target).map_err(|e| format!("no junction at {}: {e}", link.display()))?;
        if !points_here(&link) {
            let _ = std::fs::remove_dir(&link);
            return Err(format!("the junction at {} does not lead to {}", link.display(), real.display()));
        }
    }
    // A matching target alone does not establish that the roster can recover it.
    recover_program(&program, exe).ok_or("cannot verify the stable program path")?;
    Ok(Some(program))
}

/// Recover only the executable behind our own launch junction. Neither a
/// child marker nor an inherited path can select a different save location.
pub fn original_program(exe: &Path) -> Option<PathBuf> {
    if std::env::var_os(CHILD)?.as_os_str() != "1" {
        return None;
    }
    recover_program(exe, Path::new(&std::env::var_os(ORIGINAL)?))
}

fn recover_program(exe: &Path, original: &Path) -> Option<PathBuf> {
    let link = exe.parent()?;
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    if link != local.join("d2r-client").join("app")
        || !crate::save_path::ordinary(exe)
        || !crate::save_path::ordinary(original)
        || exe.file_name()? != original.file_name()?
    {
        return None;
    }
    let _parents = pin_plain(link.parent()?, false)?;
    let _original = pin_plain(original, true)?;
    let handle = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(1)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)
        .ok()?;
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    let mut data = [0u8; 16 * 1024];
    let mut returned = 0;
    // SAFETY: the live link handle and writable output buffer cover the call.
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle().cast(),
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            data.as_mut_ptr().cast(),
            data.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || !data.starts_with(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes()) {
        return None;
    }
    // Check the direct target before following the one permitted junction.
    let expected = reparse_data(original.parent()?.as_os_str())?;
    if data.get(..returned as usize)? != expected.as_slice() {
        return None;
    }
    let physical = PathBuf::from(drive_path(&exe.canonicalize().ok()?)?);
    (physical.as_os_str() == original.as_os_str()).then_some(physical)
}

/// Called first in `main`. Returns when this process is the one that runs the client; otherwise the client
/// ran in a process started through the stable path and this one ends with its exit code.
pub fn enter() {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let plain = matches!(first.as_deref().and_then(OsStr::to_str), None | Some("--version" | "--help"));
    if plain || std::env::var_os(CHILD).is_some() || std::env::var_os("D2R_STABLE_PATH").is_some_and(|v| v == "0") {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(original) = physical_program(&exe) else {
        eprintln!("d2r-client stablepath: running in place (unsupported original program path)");
        return;
    };
    let program = match stable_program(&original) {
        Ok(Some(program)) => program,
        Ok(None) => return,
        Err(why) => {
            eprintln!("d2r-client stablepath: running in place ({why}); pipelines the driver compiled for other folders are not reused");
            return;
        }
    };
    // Standard input, output and error are inherited; the working folder and the environment stay.
    let mut command = std::process::Command::new(&program);
    command
        .args(first)
        .args(args)
        .env(CHILD, "1")
        .env(ORIGINAL, original);
    match run_bound(command) {
        Ok(code) if crate::gpu_loss::notice(code).is_some() => {
            crate::gpu_loss::show(code);
            std::process::exit(1)
        }
        Ok(code) => std::process::exit(code),
        Err(e) => eprintln!("d2r-client stablepath: running in place ({} did not start: {e})", program.display()),
    }
}

const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
const JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK: u32 = 0x1000;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
const INFINITE: u32 = u32::MAX;
const WAIT_TIMEOUT: u32 = 258;
const STILL_ACTIVE: u32 = 259;

/// JOBOBJECT_EXTENDED_LIMIT_INFORMATION (basic limits, I/O counters, memory limits and peaks).
#[repr(C)]
#[derive(Default)]
struct JobLimits {
    per_process_user_time: i64,
    per_job_user_time: i64,
    limit_flags: u32,
    minimum_working_set: usize,
    maximum_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
    io: [u64; 6],
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, size: u32) -> i32;
    fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
    fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
    fn Thread32First(snapshot: *mut c_void, entry: *mut ThreadEntry) -> i32;
    fn Thread32Next(snapshot: *mut c_void, entry: *mut ThreadEntry) -> i32;
    fn OpenThread(access: u32, inherit: i32, thread: u32) -> *mut c_void;
    fn GetThreadPriority(thread: *mut c_void) -> i32;
    fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

/// THREADENTRY32.
#[repr(C)]
struct ThreadEntry {
    size: u32,
    usage: u32,
    thread: u32,
    process: u32,
    base_priority: i32,
    delta_priority: i32,
    flags: u32,
}

/// Raises the threads of process `pid` that are below normal priority to normal; returns how many.
/// The end of a client process is run by whichever of its threads exits last. The D3D runtime's background
/// threads run at idle priority, and on a busy host such a thread got so little time that a client killed from
/// outside stayed for 12 to 28 s (GPU results, runs k1) and one for 220 s (run b53-Wf2). The client raises them
/// itself when it exits in order (`exit`); this covers a client that was killed.
fn raise_rundown(pid: u32) -> usize {
    const SNAPTHREAD: u32 = 4;
    const SET_AND_QUERY_LIMITED: u32 = 0x0400 | 0x0800;
    const ERROR_RETURN: i32 = 0x7FFF_FFFF;
    let mut raised = 0;
    // SAFETY: Toolhelp and thread priority calls; every handle is closed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(SNAPTHREAD, 0);
        if snap.is_null() || snap as isize == -1 {
            return 0;
        }
        let mut e = ThreadEntry { size: std::mem::size_of::<ThreadEntry>() as u32, usage: 0, thread: 0, process: 0, base_priority: 0, delta_priority: 0, flags: 0 };
        let mut ok = Thread32First(snap, &mut e);
        while ok != 0 {
            if e.process == pid {
                let h = OpenThread(SET_AND_QUERY_LIMITED, 0, e.thread);
                if !h.is_null() {
                    let priority = GetThreadPriority(h);
                    if priority != ERROR_RETURN && priority < 0 && SetThreadPriority(h, 0) != 0 {
                        raised += 1;
                    }
                    CloseHandle(h);
                }
            }
            ok = Thread32Next(snap, &mut e);
        }
        CloseHandle(snap);
    }
    raised
}

/// The running client's process handle, for [`console_event`].
static CLIENT: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Console events reach this process and the client alike, and the client decides what they mean. Ctrl+C and
/// Ctrl+Break leave this process running; it ends with the client. A closed console, a logoff or a shutdown
/// waits here for the client's own end (Windows bounds that wait), so this process's end does not cut it short.
unsafe extern "system" fn console_event(kind: u32) -> i32 {
    if kind > 1 {
        let client = CLIENT.load(std::sync::atomic::Ordering::SeqCst);
        if !client.is_null() {
            // SAFETY: the handle of the child this process keeps open until it exits.
            unsafe { WaitForSingleObject(client, INFINITE) };
        }
        return 0;
    }
    1
}

/// A job that ends its processes when its last handle closes. Only this process holds the handle, so the job
/// closes when this process ends, however it ends. Processes the client starts itself are not added to the job
/// (they end as they did when the client ran in place). The handle stays open for the life of this process.
fn kill_on_close_job() -> std::io::Result<*mut c_void> {
    // SAFETY: an unnamed job with default security; the limits structure has the documented layout and size.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let limits = JobLimits { limit_flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, ..Default::default() };
        if SetInformationJobObject(job, JOB_OBJECT_EXTENDED_LIMIT_INFORMATION, (&raw const limits).cast(), std::mem::size_of::<JobLimits>() as u32) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }
}

/// Ends a child process together with this one, however this one ends.
pub fn end_with_this_process(child: &std::process::Child) -> std::io::Result<()> {
    static JOB: std::sync::OnceLock<Result<usize, i32>> = std::sync::OnceLock::new();
    let job = JOB.get_or_init(|| kill_on_close_job().map(|job| job as usize).map_err(|e| e.raw_os_error().unwrap_or(0)));
    let job = job.map_err(std::io::Error::from_raw_os_error)?;
    // SAFETY: the job made above, which stays open, and the live child's process handle.
    if unsafe { AssignProcessToJobObject(job as *mut c_void, child.as_raw_handle().cast()) } == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// Starts the client, waits for its end and returns its exit code. The two processes end together: the client
/// is in a job that ends it when this process ends (a kill of this process included), and this process returns
/// as soon as the client's process has ended, whatever ended it. `Err`: the client did not start.
fn run_bound(mut command: std::process::Command) -> std::io::Result<i32> {
    let job = kill_on_close_job();
    let mut child = command.spawn()?;
    let bound = job.and_then(|job| {
        // SAFETY: the job made above and the live child's process handle.
        if unsafe { AssignProcessToJobObject(job, child.as_raw_handle().cast()) } == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    });
    if let Err(e) = bound {
        eprintln!("d2r-client stablepath: the client (pid {}) is not bound to this process ({e}); ending this process alone leaves it running", child.id());
    }
    CLIENT.store(child.as_raw_handle().cast(), std::sync::atomic::Ordering::SeqCst);
    // SAFETY: a handler of the documented signature; it reads one atomic and waits on the child's handle.
    unsafe { SetConsoleCtrlHandler(Some(console_event), 1) };
    // Waits on the process object: it is signalled when the client's process has ended, for any reason.
    // The exit code is set when the end begins; what remains of the process then gets normal priority.
    let (handle, mut raised) = (child.as_raw_handle().cast::<c_void>(), false);
    // SAFETY: the live child's process handle.
    while unsafe { WaitForSingleObject(handle, 100) } == WAIT_TIMEOUT {
        let mut code = STILL_ACTIVE;
        // SAFETY: as above; `code` is a valid output.
        if !raised && unsafe { GetExitCodeProcess(handle, &mut code) } != 0 && code != STILL_ACTIVE {
            raised = true;
            let n = raise_rundown(child.id());
            eprintln!("d2r-client stablepath: the client's process is ending (code {code}); {n} of its threads raised to normal priority for the end");
        }
    }
    let status = child.wait();
    CLIENT.store(std::ptr::null_mut(), std::sync::atomic::Ordering::SeqCst);
    Ok(status.ok().and_then(|s| s.code()).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reparse_data_layout() {
        let data = reparse_data(OsStr::new(r"C:\a")).unwrap();
        // tag, data length, reserved, substitute offset and length, print offset and length
        assert_eq!(&data[..4], &IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        let u16_at = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
        let (s, p) = (8 * 2, 4 * 2); // `\??\C:\a`, `C:\a`
        assert_eq!(u16_at(4) as usize, 8 + s + 2 + p + 2);
        assert_eq!(data.len(), 8 + u16_at(4) as usize);
        assert_eq!((u16_at(8), u16_at(10) as usize, u16_at(12) as usize, u16_at(14) as usize), (0, s, s + 2, p));
        let text = |from: usize, bytes: usize| String::from_utf16(&data[16 + from..16 + from + bytes].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap();
        assert_eq!(text(0, s), r"\??\C:\a");
        assert_eq!(text(s + 2, p), r"C:\a");
        assert_eq!(&data[16 + s..16 + s + 2], &[0, 0]);
        assert_eq!(&data[data.len() - 2..], &[0, 0]);
    }

    /// One test at a time uses [`run_bound`] (it notes its client in a static).
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A long-running console program that exits by itself.
    fn sleeper(seconds: u32) -> std::process::Command {
        let mut c = std::process::Command::new("ping");
        c.args(["-n", &(seconds + 1).to_string(), "127.0.0.1"]).stdout(std::process::Stdio::null());
        c
    }

    #[test]
    fn job_limits_layout() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<JobLimits>(), 144);
    }

    #[test]
    fn exit_code_is_forwarded() {
        let _one = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let mut c = std::process::Command::new("cmd");
        c.args(["/c", "exit 37"]);
        assert_eq!(run_bound(c).unwrap(), 37);
        assert!(run_bound(std::process::Command::new(r"C:\no such folder\no-program.exe")).is_err());
    }

    /// The waiting process returns when its client is killed from outside.
    #[test]
    fn a_killed_client_ends_the_wait() {
        let _one = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let t = std::time::Instant::now();
        let waiter = std::thread::spawn(|| run_bound(sleeper(30)).unwrap());
        let client = loop {
            let c = CLIENT.load(std::sync::atomic::Ordering::SeqCst);
            if !c.is_null() {
                break c;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
        }
        // SAFETY: the live child's handle.
        assert_ne!(unsafe { TerminateProcess(client, 5) }, 0);
        assert_eq!(waiter.join().unwrap(), 5);
        assert!(t.elapsed().as_secs() < 10);
    }

    /// Closing the job's last handle (what the end of the waiting process does) ends the client.
    #[test]
    fn closing_the_job_ends_its_process() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CloseHandle(handle: *mut c_void) -> i32;
        }
        let job = kill_on_close_job().unwrap();
        let mut child = sleeper(30).spawn().unwrap();
        // SAFETY: the job made above and the live child's handle.
        assert_ne!(unsafe { AssignProcessToJobObject(job, child.as_raw_handle().cast()) }, 0);
        assert!(child.try_wait().unwrap().is_none(), "still running while the job is open");
        let t = std::time::Instant::now();
        // SAFETY: the job handle, closed once.
        unsafe { CloseHandle(job) };
        child.wait().unwrap();
        assert!(t.elapsed().as_secs() < 5, "ended by the job, long before its own end");
    }

    #[test]
    fn drive_paths_only() {
        assert_eq!(drive_path(Path::new(r"\\?\C:\games\d2r")), Some(OsString::from(r"C:\games\d2r")));
        assert_eq!(drive_path(Path::new(r"D:\x")), Some(OsString::from(r"D:\x")));
        assert_eq!(drive_path(Path::new(r"\\?\UNC\server\share\x")), None);
        assert_eq!(drive_path(Path::new(r"\\server\share\x")), None);
    }

    #[test]
    fn junction_leads_to_its_target_and_is_removed_alone() {
        let base = std::env::temp_dir().join(format!("stablepath-test-{}", std::process::id()));
        let (target, link) = (base.join("unpacked folder & (1)"), base.join("app"));
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("beside.txt"), b"x").unwrap();
        let real = std::fs::canonicalize(&target).unwrap();
        make_junction(&link, &drive_path(&real).unwrap()).unwrap();
        assert_eq!(std::fs::canonicalize(&link).unwrap(), real);
        assert_eq!(std::fs::read(link.join("beside.txt")).unwrap(), b"x");
        std::fs::remove_dir(&link).unwrap();
        assert!(target.join("beside.txt").is_file(), "removing the junction keeps the folder behind it");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
