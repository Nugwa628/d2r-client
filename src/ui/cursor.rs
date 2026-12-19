//! clientui round 9: the original animated HD hand cursor in the connected client, and the pointer in its
//! recordings.
//!
//! **Art and sequence** come from `d2r_ui::hand_cursor`, which was moved unchanged from the viewer's Win32 cursor:
//! - the four installed clips `protate` / `ohand` / `orotate` / `ppress`, 16 frames each;
//! - the pointer animates while the mouse is in use;
//! - after 5 s without input the hand opens and idles;
//! - the next input rewinds the opening;
//! - a mouse button plays the press clip.
//!
//! The player confirmed the states and the idle delay; the 12 fps cadence is provisional (`UI.cursor-hands`).
//!
//! **Size.** The cursor is 128 lines tall at a 2160-line client (`hand_cursor::height_at`, 16..=256).
//! - The width and the hotspot are scaled with the viewer's rounding.
//! - The viewer has Windows scale the icon (`CreateIconFromResourceEx`). The client scales on the CPU, with an area
//!   average over premultiplied colour (AUTHORED), and hands the frame to winit as a custom cursor. A frame is built
//!   when it is first shown and kept per size.
//!
//! **When it shows.**
//! - While the window has focus. Without focus the system arrow returns, and the animation restarts on focus, as in
//!   the viewer.
//! - The art loads on a helper thread when the window first draws (the viewer's loader). Until then the system arrow
//!   shows.
//!
//! **Recordings.** The recorder draws the same frame at the pointer: [`HandCursor::capture`], in the recorded
//!   image's pixels.
//!
//! ON by default; `D2R_CLIENT_HAND_CURSOR=0` keeps the system arrow.
use std::collections::HashMap;
use std::sync::{Once, OnceLock};
use std::time::Instant;

use d2r_ui::assets::Sheet;
use d2r_ui::hand_cursor::{height_at, load, Animation, Art, CursorMode, FRAMES};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::{CustomCursor, Window};

pub const ENV: &str = "D2R_CLIENT_HAND_CURSOR";

static ART: OnceLock<Option<Vec<Art>>> = OnceLock::new();
static START: Once = Once::new();

fn art() -> Option<&'static [Art]> {
    START.call_once(|| {
        if let Err(e) = crate::worker_stack::builder("HD cursor art").spawn(|| {
            let _ = ART.set(load().map_err(|e| eprintln!("d2r-client: HD cursor art: {e}; the system arrow stays")).ok());
        }) {
            eprintln!("d2r-client: HD cursor loader: {e}");
        }
    });
    ART.get()?.as_deref()
}

/// Starts decoding the HD hand cursor art off the main thread once game files are active.
pub(crate) fn prewarm() {
    if super::switch_on(ENV) && d2r_assets::gamefiles::active().is_some() {
        let _ = art();
    }
}

/// The size of a `frame_w` x `h` frame drawn `height` lines tall and its hotspot (the viewer's rounding).
pub fn scaled(frame_w: u32, h: u32, hotspot: u32, height: i32) -> ([u32; 2], [u32; 2]) {
    let width = (height * frame_w as i32 + h as i32 / 2) / h as i32;
    let scale = |at: i32, native: u32, drawn: i32| (at * drawn + native as i32 / 2) / native as i32;
    let hx = scale((hotspot & 0xffff) as i32, frame_w, width).clamp(0, width - 1);
    let hy = scale((hotspot >> 16) as i32, h, height).clamp(0, height - 1);
    ([width as u32, height as u32], [hx as u32, hy as u32])
}

/// Frame `frame` of `sheet` resampled to `size`: area average over premultiplied colour, straight RGBA out (AUTHORED).
pub fn resample(sheet: &Sheet, frame: usize, size: [u32; 2]) -> Vec<u8> {
    let (sw, sh) = (sheet.frame_w as usize, sheet.h as usize);
    let (tw, th) = (size[0] as usize, size[1] as usize);
    let px = |x: usize, y: usize| {
        let i = (y * sheet.strip_w as usize + frame * sheet.stride as usize + x) * 4;
        let p = &sheet.rgba[i..i + 4];
        let a = f32::from(p[3]) / 255.;
        [f32::from(p[0]) * a, f32::from(p[1]) * a, f32::from(p[2]) * a, a]
    };
    let (fx, fy) = (sw as f32 / tw as f32, sh as f32 / th as f32);
    let mut out = vec![0u8; tw * th * 4];
    for ty in 0..th {
        let (y0, y1) = (ty as f32 * fy, (ty + 1) as f32 * fy);
        for tx in 0..tw {
            let (x0, x1) = (tx as f32 * fx, (tx + 1) as f32 * fx);
            let mut acc = [0f32; 4];
            let mut area = 0f32;
            let mut sy = y0.floor() as usize;
            while (sy as f32) < y1 && sy < sh {
                let wy = (y1.min(sy as f32 + 1.) - y0.max(sy as f32)).max(0.);
                let mut sx = x0.floor() as usize;
                while (sx as f32) < x1 && sx < sw {
                    let wx = (x1.min(sx as f32 + 1.) - x0.max(sx as f32)).max(0.);
                    let p = px(sx, sy);
                    for c in 0..4 {
                        acc[c] += p[c] * wx * wy;
                    }
                    area += wx * wy;
                    sx += 1;
                }
                sy += 1;
            }
            let a = if area > 0. { acc[3] / area } else { 0. };
            let o = (ty * tw + tx) * 4;
            if a > 0. {
                for c in 0..3 {
                    out[o + c] = (acc[c] / area / a).round().clamp(0., 255.) as u8; // acc: premultiplied 0..255
                }
            }
            out[o + 3] = (a * 255.).round().clamp(0., 255.) as u8;
        }
    }
    out
}

/// Frame inputs that decide the active custom cursor visual mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorContext {
    /// True when an overlay screen (Pause Menu, Options, Bestiary) or modal (Gold Drop, Notice, NPC Menu,
    /// Vendor Verify dialog) holds input; always restores the normal hand pointer.
    pub modal_or_overlay: bool,
    /// True when carrying an item on the server cursor or a panel's local carry.
    pub carrying_item: bool,
    /// True while the smith's single-item Repair cursor is active (pre-confirmation).
    pub vendor_repair: bool,
    /// Active item-targeting cursor frame from `S2C 0x3F` (e.g. `0` = Identify Scroll / Tome).
    pub identify_cursor: Option<u32>,
    /// True while an NPC vendor shop is open.
    pub vendor_open: bool,
    /// True when the open vendor allows selling (Trade / Repair, never Gamble).
    pub vendor_can_sell: bool,
    /// True while Ctrl is held for Ctrl+Left-Click vendor selling.
    pub ctrl_held: bool,
    /// True when hovering a sellable bag item while the vendor is open.
    pub vendor_hover_inventory: bool,
    /// True when hovering a store item while the vendor is open.
    pub vendor_hover_store: bool,
}

/// Resolves the active [`CursorMode`] in priority order:
/// 1. Overlay / modal -> `Hand` (always visible for menus and dialogs).
/// 2. Carried item -> `CarriedItem` (centered on hotspot).
/// 3. Vendor Repair -> `VendorRepair` (`buysell.sprite` frame 1).
/// 4. Identify Scroll/Tome targeting -> `Identify(frame)` (`buysell.sprite` frame 0).
/// 5. Vendor Sell (`Ctrl` over sellable bag item in non-Gamble store) -> `VendorSell` (`buysell.sprite` frame 3).
/// 6. Vendor Buy (hovering store item) -> `VendorBuy` (`buysell.sprite` frame 4).
/// 7. Normal gameplay -> `Hand`.
pub fn resolve_cursor_mode(ctx: CursorContext) -> CursorMode {
    if ctx.modal_or_overlay {
        return CursorMode::Hand;
    }
    if ctx.carrying_item {
        return CursorMode::CarriedItem;
    }
    if ctx.vendor_repair {
        return CursorMode::VendorRepair;
    }
    if let Some(frame) = ctx.identify_cursor {
        return CursorMode::Identify(frame);
    }
    if ctx.vendor_open {
        if ctx.vendor_can_sell && ctx.ctrl_held && ctx.vendor_hover_inventory {
            return CursorMode::VendorSell;
        }
        if ctx.vendor_hover_store {
            return CursorMode::VendorBuy;
        }
    }
    CursorMode::Hand
}

/// The window's hand cursor (module note).
pub struct HandCursor {
    animation: Animation,
    focused: bool,
    /// Active cursor visual mode (normal hand, carried item, repair, identify, sell, buy).
    mode: CursorMode,
    /// True while authentic Classic Legacy 2D mode is active: hides the OS pointer while focused
    /// so `d2r_ui::legacy_cursor::draw_legacy_cursor` renders the crisp nearest-filtered DC6 cursor.
    legacy_mode: bool,
    /// The frame draws a held item or special cursor in place of the pointer.
    item_pointer: bool,
    /// The visibility last given to the window.
    visible: bool,
    /// (clip, frame, height) last given to the window; None: the system arrow.
    shown: Option<(usize, usize, i32)>,
    inner_height: Option<u32>,
    cursors: HashMap<(usize, usize, i32), CustomCursor>,
}

impl Default for HandCursor {
    fn default() -> Self {
        Self {
            animation: Animation::new(Instant::now()),
            focused: true,
            mode: CursorMode::Hand,
            legacy_mode: false,
            item_pointer: false,
            visible: true,
            shown: None,
            inner_height: None,
            cursors: HashMap::new(),
        }
    }
}

/// The viewer's button bits (left 1, right 2, middle 4, back 8, forward 16).
fn button_bit(b: MouseButton) -> usize {
    match b {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
        MouseButton::Back => 8,
        MouseButton::Forward => 16,
        MouseButton::Other(_) => 0,
    }
}

impl HandCursor {
    /// Source frame of this window's existing hand animation, before native sizing.
    pub(crate) fn hand_pose(&self, now: Instant) -> (usize, usize) {
        self.animation.pose(now)
    }

    /// Public hand animation pose `(clip, frame)` for classic legacy cursor rendering.
    pub fn hand_pose_now(&self, now: Instant) -> (usize, usize) {
        self.animation.pose(now)
    }

    /// Switches instantaneously between HD OS custom cursor mode (`legacy = false`)
    /// and Classic Legacy 2D DC6 cursor mode (`legacy = true`).
    pub fn set_legacy_mode(&mut self, legacy: bool) {
        if self.legacy_mode != legacy {
            self.legacy_mode = legacy;
            // Force the next `update()` tick to re-apply the HD OS cursor cleanly when leaving legacy mode.
            self.shown = None;
        }
    }

    /// Returns `true` when Classic Legacy 2D cursor mode is active.
    pub fn is_legacy_mode(&self) -> bool {
        self.legacy_mode
    }

    /// One window event (window HOOK at the top of `window_event`), as the viewer's message handler reads its messages.
    pub fn observe(&mut self, event: &WindowEvent, now: Instant) {
        match event {
            WindowEvent::Focused(f) => {
                self.focused = *f;
                self.animation = Animation::new(now);
            }
            WindowEvent::Resized(size) if size.height > 0 => self.inner_height = Some(size.height),
            WindowEvent::ScaleFactorChanged { .. } => self.inner_height = None,
            WindowEvent::CursorMoved { .. } => self.animation.wake(now),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => self.animation.wake(now),
            WindowEvent::MouseWheel { .. } => self.animation.wake(now),
            WindowEvent::MouseInput { state, button, .. } => match button_bit(*button) {
                0 => self.animation.wake(now),
                bit => self.animation.button(now, bit, *state == ElementState::Pressed),
            },
            _ => {}
        }
    }

    pub fn set_inner_height(&mut self, height: u32) {
        if height > 0 {
            self.inner_height = Some(height);
        }
    }

    /// The frame draws an item in place of the ordinary pointer (the held item is the pointer while carried).
    pub fn set_item_pointer(&mut self, item_pointer: bool) {
        self.set_mode(if item_pointer { CursorMode::CarriedItem } else { CursorMode::Hand });
    }

    /// Sets the active cursor visual mode and updates whether the native pointer stays hidden.
    pub fn set_mode(&mut self, mode: CursorMode) {
        self.mode = mode;
        self.item_pointer = mode.hides_native_pointer();
    }

    /// Returns the active cursor visual mode.
    pub fn mode(&self) -> CursorMode {
        self.mode
    }

    /// Restores the normal animated hand cursor cleanly (e.g. on game leave, disconnect, or mode teardown).
    pub fn reset(&mut self, now: Instant) {
        self.mode = CursorMode::Hand;
        self.item_pointer = false;
        self.animation = Animation::new(now);
    }

    /// Whether the window shows a native OS pointer: hidden while focused and either
    /// carrying an item / special cursor or drawing the classic Legacy 2D DC6 cursor on the GPU.
    fn pointer_visible(&self) -> bool {
        if !self.focused {
            return true;
        }
        if self.item_pointer {
            return false;
        }
        !(self.legacy_mode && super::switch_on(ENV))
    }

    /// Once per event loop turn (window HOOK in `about_to_wait`): give the window the frame of `now`.
    pub fn update(&mut self, event_loop: &ActiveEventLoop, window: &Window, now: Instant) {
        let visible = self.pointer_visible();
        if visible != self.visible {
            window.set_cursor_visible(visible);
            self.visible = visible;
        }
        if !visible {
            return;
        }
        let want = if self.focused && super::switch_on(ENV) {
            art().map(|art| {
                let (clip, frame) = self.hand_pose(now);
                let height = *self.inner_height.get_or_insert_with(|| window.inner_size().height);
                (art, (clip, frame, height_at(height as i32)))
            })
        } else {
            None
        };
        let key = want.as_ref().map(|w| w.1);
        if key == self.shown {
            return;
        }
        match want {
            Some((art, key @ (clip, frame, height))) => {
                let cursor = match self.cursors.get(&key) {
                    Some(c) => c.clone(),
                    None => {
                        let a = &art[clip];
                        let (size, hot) = scaled(a.sheet.frame_w, a.sheet.h, a.hotspot, height);
                        let rgba = resample(&a.sheet, frame, size);
                        match CustomCursor::from_rgba(rgba, size[0] as u16, size[1] as u16, hot[0] as u16, hot[1] as u16) {
                            Ok(source) => {
                                let c = event_loop.create_custom_cursor(source);
                                if self.cursors.len() >= FRAMES * 4 * 2 {
                                    self.cursors.clear(); // a third window height: keep two sizes at most
                                }
                                self.cursors.insert(key, c.clone());
                                c
                            }
                            Err(e) => {
                                eprintln!("d2r-client: HD cursor frame {clip}/{frame} at {height} lines refused: {e}");
                                return;
                            }
                        }
                    }
                };
                window.set_cursor(cursor);
                self.shown = Some(key);
            }
            None => {
                window.set_cursor(winit::window::CursorIcon::Default);
                self.shown = None;
            }
        }
    }

    /// The recorder's pointer (`recorder::win32::Window::capture_cursor`, the viewer's `hand_cursor::capture`): the
    /// frame the window shows, at its shown size, with its hotspot at `at` (the pointer in the recorded image's
    /// pixels). None while the system arrow shows or the pointer is outside the image `size`.
    pub fn capture(&self, at: [f32; 2], size: [u32; 2]) -> Option<(&'static Sheet, u32, [i32; 4])> {
        self.capture_in(ART.get()?.as_deref()?, at, size)
    }

    /// [`Self::capture`] from the clips `art` (the process-wide loaded art, or a test's own).
    fn capture_in(&self, art: &'static [Art], at: [f32; 2], size: [u32; 2]) -> Option<(&'static Sheet, u32, [i32; 4])> {
        if self.item_pointer || self.legacy_mode {
            return None;
        }
        let (clip, frame, height) = self.shown?;
        let a = art.get(clip)?;
        if at[0] < 0. || at[1] < 0. || at[0] >= size[0] as f32 || at[1] >= size[1] as f32 {
            return None;
        }
        let (drawn, hot) = scaled(a.sheet.frame_w, a.sheet.h, a.hotspot, height);
        let rect = [at[0] as i32 - hot[0] as i32, at[1] as i32 - hot[1] as i32, drawn[0] as i32, drawn[1] as i32];
        Some((&a.sheet, frame as u32, rect))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::hand_cursor::FRAME;
    use winit::event::{DeviceId, MouseButton};

    /// A 138 x 128 strip of 16 frames: frame n is opaque grey n*16 in its left half, clear in its right half.
    fn strip() -> Sheet {
        let (w, h, n) = (138u32, 128u32, FRAMES as u32);
        let mut rgba = vec![0u8; (w * n * h * 4) as usize];
        for y in 0..h {
            for f in 0..n {
                for x in 0..w / 2 {
                    let i = ((y * w * n + f * w + x) * 4) as usize;
                    rgba[i..i + 4].copy_from_slice(&[(f * 16) as u8, (f * 16) as u8, (f * 16) as u8, 255]);
                }
            }
        }
        Sheet { name: "test".into(), frame_w: w, h, frames: n, stride: w, strip_w: w * n, rgba, frame_rects: Vec::new() }
    }

    #[test]
    fn hand_frames_scale_with_the_viewer_rounding() {
        // 2160 lines: native size and hotspot; 1080 lines: half, rounded as the viewer rounds its icon and hotspot.
        assert_eq!(scaled(138, 128, 10 | (5 << 16), height_at(2160)), ([138, 128], [10, 5]));
        assert_eq!(scaled(138, 128, 10 | (5 << 16), height_at(1080)), ([69, 64], [5, 3]));
        // the hotspot stays inside the drawn frame
        assert_eq!(scaled(138, 128, 137 | (127 << 16), 16), ([17, 16], [16, 15]));
    }

    #[test]
    fn hand_frames_resample_by_area_without_dark_fringes() {
        let s = strip();
        let out = resample(&s, 3, [69, 64]);
        assert_eq!(out.len(), 69 * 64 * 4);
        // left half opaque grey 48, right half clear, the column across the edge half covered in the same grey
        assert_eq!(&out[..4], &[48, 48, 48, 255]);
        assert_eq!(out[(68) * 4 + 3], 0);
        let edge = &out[34 * 4..34 * 4 + 4];
        assert_eq!((edge[0], edge[3]), (48, 128), "straight colour keeps the grey, coverage halves");
        assert_eq!(resample(&s, 0, [138, 128])[..4], [0, 0, 0, 255]);
    }

    #[test]
    fn hand_cursor_follows_the_window_events_and_feeds_the_recorder() {
        let start = Instant::now();
        let mut c = HandCursor::default();
        let device = DeviceId::dummy();
        c.observe(&WindowEvent::MouseInput { device_id: device, state: ElementState::Pressed, button: MouseButton::Left }, start);
        assert_eq!(c.animation.pose(start + FRAME * 2), (3, 2), "a press plays the press clip");
        c.observe(&WindowEvent::MouseInput { device_id: device, state: ElementState::Released, button: MouseButton::Left }, start + FRAME * 3);
        assert_eq!(c.animation.pose(start + FRAME * 16).0, 0, "the press finishes, then the pointer");
        c.observe(&WindowEvent::Focused(false), start + FRAME * 20);
        assert!(!c.focused);
        assert_eq!(c.animation.pose(start + FRAME * 20), (0, 0), "focus restarts the animation");
        // the recorder's rect: the shown frame and size, its hotspot at the pointer
        // (the test's own clips, not the process-wide `ART`: whichever test or loader sets that first keeps it)
        let art: &'static [Art] = Vec::leak((0..4).map(|_| Art { sheet: strip(), hotspot: 10 | (5 << 16) }).collect());
        assert!(c.capture_in(art, [100., 100.], [1920, 1080]).is_none(), "nothing shown: no pointer");
        c.shown = Some((0, 7, 64));
        let hot = scaled(138, 128, art[0].hotspot, 64).1;
        let (_, frame, rect) = c.capture_in(art, [100., 100.], [1920, 1080]).unwrap();
        assert_eq!((frame, rect), (7, [100 - hot[0] as i32, 100 - hot[1] as i32, 69, 64]));
        assert!(c.capture_in(art, [-1., -1.], [1920, 1080]).is_none(), "the pointer left the window");
        c.set_item_pointer(true);
        assert!(c.capture_in(art, [100., 100.], [1920, 1080]).is_none(), "the item replaces the hand in a recording");
        assert!(c.pointer_visible(), "an unfocused window keeps the system pointer");
        c.observe(&WindowEvent::Focused(true), start + FRAME * 21);
        assert!(!c.pointer_visible(), "a focused window hides the pointer while an item is carried");
        c.set_item_pointer(false);
        assert_eq!(c.capture_in(art, [100., 100.], [1920, 1080]).unwrap().1, 7);
        assert!(c.pointer_visible());
    }

    #[test]
    fn cursor_mode_transitions_and_teardown_restore_hand_pointer() {
        let start = Instant::now();
        let mut c = HandCursor::default();
        assert_eq!(c.mode(), CursorMode::Hand);
        assert!(c.pointer_visible());

        // Normal gameplay -> Hand.
        let base = CursorContext::default();
        assert_eq!(resolve_cursor_mode(base), CursorMode::Hand);

        // Vendor Buy while hovering store item.
        let buy = CursorContext { vendor_open: true, vendor_hover_store: true, ..base };
        assert_eq!(resolve_cursor_mode(buy), CursorMode::VendorBuy);
        c.set_mode(resolve_cursor_mode(buy));
        assert!(!c.pointer_visible());

        // Vendor Sell while holding Ctrl over sellable bag item (not Gamble).
        let sell = CursorContext {
            vendor_open: true,
            vendor_can_sell: true,
            ctrl_held: true,
            vendor_hover_inventory: true,
            ..base
        };
        assert_eq!(resolve_cursor_mode(sell), CursorMode::VendorSell);
        // Gamble store never switches to Sell cursor.
        assert_eq!(resolve_cursor_mode(CursorContext { vendor_can_sell: false, ..sell }), CursorMode::Hand);

        // Identify scroll/tome overrides store hover.
        let identify = CursorContext { identify_cursor: Some(0), ..buy };
        assert_eq!(resolve_cursor_mode(identify), CursorMode::Identify(0));

        // Vendor Repair overrides Identify and store hover.
        let repair = CursorContext { vendor_repair: true, ..identify };
        assert_eq!(resolve_cursor_mode(repair), CursorMode::VendorRepair);

        // Carried item overrides Repair/Identify/Vendor.
        let carry = CursorContext { carrying_item: true, ..repair };
        assert_eq!(resolve_cursor_mode(carry), CursorMode::CarriedItem);

        // Overlay or modal (Pause, Options, Confirmation Dialog) always restores Hand.
        let modal = CursorContext { modal_or_overlay: true, ..carry };
        assert_eq!(resolve_cursor_mode(modal), CursorMode::Hand);

        // Game leave / disconnect teardown restores Hand, pointer visibility, and clears held buttons.
        c.observe(
            &WindowEvent::MouseInput { device_id: DeviceId::dummy(), state: ElementState::Pressed, button: MouseButton::Left },
            start,
        );
        c.set_mode(CursorMode::VendorRepair);
        assert!(!c.pointer_visible());
        c.reset(start + FRAME * 5);
        assert_eq!(c.mode(), CursorMode::Hand);
        assert!(c.pointer_visible());
        assert_eq!(c.hand_pose(start + FRAME * 5), (0, 0), "teardown clears held press animation");
    }

    #[test]
    fn legacy_cursor_mode_switches_os_pointer_visibility_and_preserves_hd_restore() {
        let start = Instant::now();
        let mut c = HandCursor::default();
        assert!(!c.is_legacy_mode());
        assert!(c.pointer_visible());

        // Switching to Legacy mode hides the native OS cursor while focused (GPU draws classic DC6 cursor)
        c.shown = Some((0, 3, 64));
        c.set_legacy_mode(true);
        assert!(c.is_legacy_mode());
        assert_eq!(c.shown, None, "mode flip invalidates cached OS cursor handle");
        assert!(!c.pointer_visible(), "focused legacy mode delegates cursor drawing to GPU DC6 pass");

        // Unfocusing always restores the native OS pointer
        c.observe(&WindowEvent::Focused(false), start);
        assert!(c.pointer_visible());
        c.observe(&WindowEvent::Focused(true), start + FRAME);
        assert!(!c.pointer_visible());

        // Switching back to HD mode immediately restores native pointer visibility
        c.set_legacy_mode(false);
        assert!(!c.is_legacy_mode());
        assert!(c.pointer_visible());
        assert_eq!(c.hand_pose_now(start + FRAME), c.hand_pose(start + FRAME));
    }

    #[test]
    fn cursor_caches_inner_height_from_resize_events() {
        let now = Instant::now();
        let mut c = HandCursor::default();
        assert_eq!(c.inner_height, None);
        c.observe(&WindowEvent::Resized(winit::dpi::PhysicalSize::new(1920, 1080)), now);
        assert_eq!(c.inner_height, Some(1080));
        c.observe(&WindowEvent::Resized(winit::dpi::PhysicalSize::new(0, 0)), now);
        assert_eq!(c.inner_height, Some(1080));
        c.observe(&WindowEvent::Resized(winit::dpi::PhysicalSize::new(1280, 720)), now);
        assert_eq!(c.inner_height, Some(720));
        c.set_inner_height(0);
        assert_eq!(c.inner_height, Some(720));
        c.set_inner_height(1440);
        assert_eq!(c.inner_height, Some(1440));
    }
}
