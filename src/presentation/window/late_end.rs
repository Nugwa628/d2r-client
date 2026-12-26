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

/// Whether frames may end late. The first call on the window thread installs the queue guard and marks the thread.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = on_for(std::env::var("D2R_FRAME_END").ok().as_deref(), std::env::var("D2R_SEGMENT_SUBMIT").ok().as_deref(), DEFAULT_ON);
        if on {
            wgpu::set_before_queue_use(frame_end::before_queue_use);
            std::mem::forget(frame_end::Lane::enter());
            println!("d2r-client presentation: frames end on the submit thread (D2R_FRAME_END=0: on the window thread)");
        }
        on
    })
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
