//! The end of a world frame on the submit thread (`d2r_render::world_host::frame_end`): the world's last commands, the
//! UI and the present follow there while this thread starts the next frame. On by default on Linux and Windows; `D2R_FRAME_END=0` off, `=1` on.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use d2r_render::world_host::frame_end;

/// Input to present of the last presented frame.
static LATENCY_NS: AtomicU64 = AtomicU64::new(0);

const DEFAULT_ON: bool = cfg!(any(target_os = "linux", windows));

fn on_for(frame_end: Option<&str>, segment_submit: Option<&str>, default_on: bool) -> bool {
    let asked = match frame_end.map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => default_on,
    };
    asked && segment_submit.map(str::trim) != Some("0")
}

/// Whether frames may end late. The first call installs the queue guard; every calling thread, a window thread, is marked.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    thread_local! {
        static MARK: frame_end::Lane = frame_end::Lane::enter();
    }
    let on = *ON.get_or_init(|| {
        let on = on_for(std::env::var("D2R_FRAME_END").ok().as_deref(), std::env::var("D2R_SEGMENT_SUBMIT").ok().as_deref(), DEFAULT_ON);
        if on {
            wgpu::set_before_queue_use(frame_end::before_queue_use);
            println!("d2r-client presentation: frames end on the submit thread (D2R_FRAME_END=0: on the window thread)");
        }
        on
    });
    if on {
        MARK.with(|_| ());
    }
    on
}

/// Failures on request, for test builds: `D2R_FRAME_END_FAULT=acquire:N` fails every 40th acquire from the Nth on, each
/// time in another way; `slow:N` makes them take 400 ms; `submit:N` panics on the submit thread at the Nth hand-over.
#[cfg(feature = "frame-end-faults")]
pub(super) mod faults {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn due(kind: &str, count: &AtomicU64) -> Option<u64> {
        static ASKED: OnceLock<Option<(String, u64)>> = OnceLock::new();
        let asked = ASKED.get_or_init(|| {
            let v = std::env::var("D2R_FRAME_END_FAULT").ok()?;
            let (kind, n) = v.split_once(':').expect("D2R_FRAME_END_FAULT=acquire:N, slow:N or submit:N");
            Some((kind.to_owned(), n.parse().expect("D2R_FRAME_END_FAULT: a number")))
        });
        let (_, from) = asked.as_ref().filter(|(k, _)| k == kind)?;
        count.fetch_add(1, Ordering::Relaxed).checked_sub(*from)
    }
    pub(in crate::presentation::window) fn acquire() -> Option<wgpu::CurrentSurfaceTexture> {
        use wgpu::CurrentSurfaceTexture as T;
        static COUNT: AtomicU64 = AtomicU64::new(0);
        static SLOW: AtomicU64 = AtomicU64::new(0);
        if due("slow", &SLOW).is_some_and(|since| since % 40 == 0) {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        let since = due("acquire", &COUNT).filter(|since| since % 40 == 0)?;
        let failure = match since / 40 % 5 {
            0 => T::Outdated,
            1 => T::Lost,
            2 => T::Timeout,
            3 => T::Occluded,
            _ => T::Validation,
        };
        println!("d2r-client fault: acquire fails: {failure:?}");
        Some(failure)
    }
    pub(in crate::presentation::window) fn submit() {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        assert!(due("submit", &COUNT) != Some(0), "fault: the submit thread is lost");
    }
}

/// A frame whose input was read at `input` is presented now.
pub(super) fn presented(input: Instant) {
    LATENCY_NS.store(input.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// Input to present of the last presented frame, in ms.
pub(super) fn latency_ms() -> f32 {
    LATENCY_NS.load(Ordering::Relaxed) as f32 / 1e6
}

#[cfg(test)]
mod tests {
    #[test]
    fn follows_the_default_unless_switched_and_needs_the_submit_thread() {
        for default_on in [false, true] {
            assert_eq!(super::on_for(None, None, default_on), default_on);
            assert_eq!(super::on_for(Some(""), None, default_on), default_on);
            assert!(super::on_for(Some("1"), None, default_on));
            assert!(!super::on_for(Some("0"), None, default_on));
            assert!(!super::on_for(Some("1"), Some("0"), default_on));
        }
    }
}
