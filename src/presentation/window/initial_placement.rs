use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::platform::windows::MonitorHandleExtWindows;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OuterRect {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
}

impl OuterRect {
    fn of(window: &Window) -> Option<Self> {
        Some(Self { position: window.outer_position().ok()?, size: window.outer_size() })
    }
}

fn work_area(window: &Window) -> Option<RECT> {
    monitor_rects(window).map(|(_, work)| work)
}

/// (monitor, work area) rectangles in physical pixels.
fn monitor_rects(window: &Window) -> Option<(RECT, RECT)> {
    let monitor = window.current_monitor().or_else(|| window.primary_monitor())?;
    let empty = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: empty,
        rcWork: empty,
        dwFlags: 0,
    };
    // The monitor belongs to the live window and info is writable for the duration of the call.
    let found = unsafe { GetMonitorInfoW(monitor.hmonitor(), &mut info) } != 0;
    found.then_some((info.rcMonitor, info.rcWork))
}

/// Headless frame dumps at the native size. When a dump folder is set
/// (`D2R_CLIENT_MOVE_SCRIPT_DUMP`, or the launcher's `D2R_CLIENT_FRAME_DUMP_DIR`) and `D2R_WINDOW_SIZE=WxH` names a client size that the decorated window cannot fit inside
/// the work area (for example, a 1920x1080 monitor with 1920x1008 usable pixels), the window drops its
/// decorations and covers the monitor at exactly WxH, so dumps are native instead of the 1680x945
/// work-area fit. Off: `D2R_DUMP_NATIVE=0` (back to the work-area fit).
pub(super) fn native_dump_size() -> Option<[u32; 2]> {
    if std::env::var("D2R_DUMP_NATIVE").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    if !dumping(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty())) {
        return None;
    }
    parse_window_size(&std::env::var("D2R_WINDOW_SIZE").ok()?)
}

/// Include every driver that writes swapchain PNGs so work-area fitting does not shrink the requested size.
/// For example, at 150% scaling the realm window's logical 1600x900 becomes 2400x1350 physical pixels and
/// may shrink to 1680x945 to fit the work area.
/// - connected-recorder: `D2R_CLIENT_NATIVE_SIZE` (tools/recorder/record.py) asks for the native size
///   without a dump folder, so the in-window recorder's video is 1920x1080.
const DUMP_ENVS: [&str; 8] = [
    crate::move_script::DUMP_ENV,
    "D2R_CLIENT_FRAME_DUMP_DIR",
    "D2R_HAND_DUMP",
    "D2R_CLIENT_ITEM_SCRIPT_DUMP",
    crate::cast_script::DUMP_ENV,
    crate::gold_script::DUMP_ENV,
    "D2R_REALM_LOOP",
    "D2R_CLIENT_NATIVE_SIZE",
];

fn dumping(set: impl Fn(&str) -> bool) -> bool {
    DUMP_ENVS.iter().any(|name| set(name))
}

fn parse_window_size(text: &str) -> Option<[u32; 2]> {
    let (w, h) = text.trim().split_once(['x', 'X'])?;
    let size = [w.trim().parse().ok()?, h.trim().parse().ok()?];
    (size[0] > 0 && size[1] > 0).then_some(size)
}

/// The borderless rectangle for a native dump: the monitor origin at `size`, if the monitor holds it.
fn native_dump_rect(size: [u32; 2], monitor: RECT) -> Option<OuterRect> {
    let width = u32::try_from(i64::from(monitor.right) - i64::from(monitor.left)).ok()?;
    let height = u32::try_from(i64::from(monitor.bottom) - i64::from(monitor.top)).ok()?;
    (size[0] <= width && size[1] <= height).then(|| OuterRect {
        position: PhysicalPosition::new(monitor.left, monitor.top),
        size: PhysicalSize::new(size[0], size[1]),
    })
}

fn fit_rect(outer: OuterRect, client: PhysicalSize<u32>, work: RECT) -> Option<OuterRect> {
    let frame_width = outer.size.width.checked_sub(client.width)?;
    let frame_height = outer.size.height.checked_sub(client.height)?;
    let work_width = u32::try_from(i64::from(work.right) - i64::from(work.left)).ok()?;
    let work_height = u32::try_from(i64::from(work.bottom) - i64::from(work.top)).ok()?;
    let max_width = work_width.checked_sub(frame_width)?;
    let max_height = work_height.checked_sub(frame_height)?;

    let width = u64::from(client.width);
    let height = u64::from(client.height);
    if width == 0 || height == 0 {
        return None;
    }
    let size = if client.width <= max_width && client.height <= max_height {
        client
    } else if u64::from(max_width) * height <= u64::from(max_height) * width {
        PhysicalSize::new(max_width, (u64::from(max_width) * height / width) as u32)
    } else {
        PhysicalSize::new((u64::from(max_height) * width / height) as u32, max_height)
    };
    if size.width == 0 || size.height == 0 {
        return None;
    }

    let width = size.width + frame_width;
    let height = size.height + frame_height;
    let last_x = i64::from(work.right) - i64::from(width);
    let last_y = i64::from(work.bottom) - i64::from(height);
    Some(OuterRect {
        position: PhysicalPosition::new(
            i64::from(outer.position.x).clamp(i64::from(work.left), last_x) as i32,
            i64::from(outer.position.y).clamp(i64::from(work.top), last_y) as i32,
        ),
        size: PhysicalSize::new(width, height),
    })
}

/// Fit the normal decorated window once, while it is hidden. Work area and window geometry are
/// physical pixels on the monitor Windows picked when creating the window.
pub(super) fn fit_window(window: &Window) {
    let Some(outer) = OuterRect::of(window) else { return };
    let Some((monitor, work)) = monitor_rects(window) else { return };
    let native = native_dump_size().and_then(|size| native_dump_rect(size, monitor));
    let fitted = match native {
        Some(rect) => {
            window.set_decorations(false);
            rect
        }
        None => {
            let Some(fitted) = fit_rect(outer, window.inner_size(), work) else { return };
            fitted
        }
    };
    if native.is_none() && fitted == outer {
        return;
    }
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
    let (Ok(width), Ok(height)) = (i32::try_from(fitted.size.width), i32::try_from(fitted.size.height)) else { return };
    // Set both dimensions and position together, so fitting cannot temporarily move the window to
    // an adjacent monitor with a different DPI. The borrowed handle remains valid during the call.
    unsafe {
        SetWindowPos(
            handle.hwnd.get(), 0, fitted.position.x, fitted.position.y, width, height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds([left, top, right, bottom]: [i32; 4]) -> RECT {
        RECT { left, top, right, bottom }
    }

    fn rect([x, y]: [i32; 2], [width, height]: [u32; 2]) -> OuterRect {
        OuterRect { position: PhysicalPosition::new(x, y), size: PhysicalSize::new(width, height) }
    }

    #[test]
    fn native_dump_covers_a_1920x1080_monitor() {
        assert_eq!(parse_window_size("1920x1080"), Some([1920, 1080]));
        assert_eq!(parse_window_size(" 1920 X 1080 "), Some([1920, 1080]));
        assert_eq!(parse_window_size("0x1080"), None);
        assert_eq!(parse_window_size("1920"), None);
        let monitor = bounds([0, 0, 1920, 1080]);
        assert_eq!(native_dump_rect([1920, 1080], monitor), Some(rect([0, 0], [1920, 1080])));
        assert_eq!(native_dump_rect([2560, 1440], monitor), None);
        let side = bounds([-1920, 0, 0, 1080]);
        assert_eq!(native_dump_rect([1920, 1080], side), Some(rect([-1920, 0], [1920, 1080])));
    }

    #[test]
    fn every_dump_driver_asks_for_the_native_size() {
        for name in ["D2R_REALM_LOOP", "D2R_CLIENT_MOVE_SCRIPT_DUMP", "D2R_CLIENT_FRAME_DUMP_DIR",
                     "D2R_HAND_DUMP", "D2R_CLIENT_ITEM_SCRIPT_DUMP", "D2R_CLIENT_CAST_SCRIPT_DUMP",
                     "D2R_CLIENT_GOLD_SCRIPT_DUMP"] {
            assert!(dumping(|n| n == name), "{name}");
        }
        assert!(!dumping(|n| n == "D2R_WINDOW_SIZE"));
        assert!(!dumping(|_| false));
        let original = rect([228, 228], [2400 + 22, 1350 + 56]);
        let fitted = fit_rect(original, PhysicalSize::new(2400, 1350), bounds([0, 0, 1920, 1008])).unwrap();
        assert_eq!(fitted.size, PhysicalSize::new(1692 + 22, 952 + 56));
        assert_eq!(native_dump_rect([1920, 1080], bounds([0, 0, 1920, 1080])), Some(rect([0, 0], [1920, 1080])));
    }

    #[test]
    fn fits_a_150_percent_work_area_with_decorations() {
        let original = rect([57, 41], [1942, 1136]);
        let fitted = fit_rect(original, PhysicalSize::new(1920, 1080), bounds([0, 0, 1920, 1008]));
        assert_eq!(fitted, Some(rect([57, 0], [1714, 1008])));
    }

    #[test]
    fn fitted_window_preserves_native_aspect_within_work_area() {
        let original = rect([228, 228], [1942, 1136]);
        let work = bounds([0, 0, 1920, 1008]);
        assert_eq!(
            fit_rect(original, PhysicalSize::new(1920, 1080), work),
            Some(rect([206, 0], [1714, 1008])),
        );
        let native_16_10 = rect([40, 40], [1920 + 16, 1200 + 39]);
        assert_eq!(
            fit_rect(native_16_10, PhysicalSize::new(1920, 1200), bounds([0, 0, 2560, 1540])),
            Some(native_16_10),
        );
        let scaled_16_10 = rect([40, 40], [2560 + 16, 1600 + 39]);
        assert_eq!(
            fit_rect(scaled_16_10, PhysicalSize::new(2560, 1600), bounds([0, 0, 2560, 1540])),
            Some(rect([40, 0], [2401 + 16, 1501 + 39])),
        );
        let native_4_3 = rect([40, 40], [1280 + 16, 960 + 39]);
        assert_eq!(
            fit_rect(native_4_3, PhysicalSize::new(1280, 960), bounds([0, 0, 1920, 1040])),
            Some(native_4_3),
        );
    }

    #[test]
    fn keeps_a_working_96_dpi_size_and_only_moves_an_offscreen_window() {
        let work = bounds([0, 0, 1920, 1008]);
        let client = PhysicalSize::new(1280, 720);
        let original = rect([80, 60], [1296, 759]);
        assert_eq!(fit_rect(original, client, work), Some(original));
        assert_eq!(
            fit_rect(rect([1500, 900], [1296, 759]), client, work),
            Some(rect([624, 249], [1296, 759])),
        );
    }

    #[test]
    fn fits_a_negative_origin_monitor_and_a_side_taskbar() {
        let client = PhysicalSize::new(1280, 720);
        let work = bounds([-1600, -860, 0, 0]);
        assert_eq!(
            fit_rect(rect([-1650, -950], [1296, 759]), client, work),
            Some(rect([-1600, -860], [1296, 759])),
        );
        let work = bounds([90, 0, 1600, 1500]);
        assert_eq!(
            fit_rect(rect([55, 900], [1942, 1136]), PhysicalSize::new(1920, 1080), work),
            Some(rect([90, 607], [1510, 893])),
        );
    }

    #[test]
    fn declines_invalid_frame_or_impossibly_small_work_area() {
        let client = PhysicalSize::new(1280, 720);
        assert_eq!(fit_rect(rect([0, 0], [1296, 759]), client, bounds([0, 0, 14, 38])), None);
        assert_eq!(fit_rect(rect([0, 0], [1279, 759]), client, bounds([0, 0, 1920, 1008])), None);
    }

    #[test]
    fn hidden_win32_window_fits_before_showing_on_this_desktop() {
        use winit::application::ApplicationHandler;
        use winit::dpi::LogicalSize;
        use winit::event::WindowEvent;
        use winit::event_loop::{ActiveEventLoop, EventLoop};
        use winit::platform::windows::EventLoopBuilderExtWindows;
        use winit::window::WindowId;

        struct Probe;

        impl ApplicationHandler for Probe {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                let window = event_loop.create_window(
                    Window::default_attributes().with_visible(false).with_inner_size(LogicalSize::new(1280, 720))
                ).unwrap();
                let before = OuterRect::of(&window).unwrap();
                let client = window.inner_size();
                let work = work_area(&window).unwrap();
                let expected = fit_rect(before, client, work).unwrap();
                fit_window(&window);
                let after = OuterRect::of(&window).unwrap();
                assert_eq!(after, expected);
                assert_eq!(window.is_visible(), Some(false));
                let inner = window.inner_size();
                assert_eq!(inner.width + before.size.width - client.width, after.size.width);
                assert_eq!(inner.height + before.size.height - client.height, after.size.height);
                eprintln!(
                    "scale {:.2}, work [{},{}..{},{}], before {before:?}, client {client:?}, after {after:?}, client {inner:?}",
                    window.scale_factor(), work.left, work.top, work.right, work.bottom,
                );
                event_loop.exit();
            }

            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        }

        EventLoop::builder().with_any_thread(true).build().unwrap().run_app(&mut Probe).unwrap();
    }
}
