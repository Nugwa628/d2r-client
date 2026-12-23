//! clientui round 9: the Loading Screen row's `corner` state in the play window: the game's loading logo group
//! in the game's own placement (small, bottom right), as the viewer draws it (`map-viewer/loadscreen.rs`,
//! `D2R_LOADSCREEN=corner`).
//!
//! - **Group** (SOURCE, the installed layout read at run time): `LoadingScreen` of
//!   `data/global/ui/layouts/titlescreenpanelhd.json`: `FullGlow`, `Logo`, `ResurrectedText`, `BottomFlames`, anchor
//!   (1, 1), scale 0.5, 20 fps. When the layout has no such group, the installed 3.3.93847 values
//!   (`loading_logo::fallback_widgets`, the viewer's rule).
//! - **Placement and frame clock**: `d2r_ui::loading_logo` (moved from the viewer unchanged): `rects_px` with
//!   `Placement::Corner`, `frame_at` from the time the logo first showed.
//! - **Drawing.** Straight-alpha "over" on the black frame, with the viewer's 250 ms fade-in (AUTHORED in the viewer).
//!   The black frame is an opaque quad over the whole window, drawn first: while the spawn gate holds, the
//!   world is drawn beneath and must not show, as under the loading panel.
//!   - The viewer box-filters a mip chain per frame. The client's UI renderer has no mips, so each frame is resampled
//!     once per window height on a helper thread (`cursor::resample`, area average over premultiplied colour) and
//!     drawn at its drawn size (AUTHORED, same aim: no shimmer when the group is drawn at a quarter of its size).
//!   - A sprite that cannot be read is left out (the viewer's rule); none readable: the black frame.
//!   - Nothing is read or resampled on the window thread: until the helpers are done, the black frame.
//! - **When.** While the play window shows a loading screen (the loading movie's condition, `intro::loading_frame`)
//!   and the row is `corner`. Neither the loading movie nor clientload's loading panel (`loadscreen`, the `fit`
//!   state since int) draws then.
//! - **Device.** Its UI renderer belongs to the window device of its epoch and goes with
//!   `Window::release_gpu` (the loading movie's rule).
//!
//! ON with the row; `D2R_CLIENT_LOADING_CORNER=0` shows the loop for `corner` again (the state before round 9).
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use d2r_ui::assets::{Assets, Sheet, SheetRef, SheetState};
use d2r_ui::draw::{DrawList, Tex};
use d2r_ui::gpu::Renderer;
use d2r_ui::loading_logo::{fallback_widgets, frame_at, rects_px, widgets_from_layout, Placement, Widget, LAYOUT};

pub const ENV: &str = "D2R_CLIENT_LOADING_CORNER";
/// The viewer's fade-in of the sprite logo (AUTHORED there, load).
pub const FADE_IN: Duration = Duration::from_millis(250);
/// Window heights whose resampled frames are kept (each costs a few MB at most; the texture cache keys sheets by
/// address, so a kept sheet is never freed while the session runs).
const HEIGHTS: usize = 4;

/// One widget with its installed sheet.
struct Part {
    widget: Widget,
    sheet: SheetRef,
}

/// The loading logo of the play window (module note).
#[derive(Default)]
pub struct CornerLogo {
    /// None: not read yet; Some(empty): nothing readable.
    parts: Option<Vec<Part>>,
    /// (output size, the parts' sheets at their drawn sizes)
    scaled: Vec<([u32; 2], Vec<SheetRef>)>,
    /// The output size a helper is resampling for, and where its sheets arrive.
    resampling: Option<([u32; 2], mpsc::Receiver<Vec<SheetRef>>)>,
    since: Option<Instant>,
    renderer: Option<(Renderer, wgpu::TextureFormat, u64)>,
}

/// The widgets of the installed layout, or the 3.3.93847 values (the viewer's rule).
pub fn widgets(assets: &Assets) -> Vec<Widget> {
    let file = LAYOUT.rsplit('/').next().unwrap_or(LAYOUT);
    match widgets_from_layout(&assets.layout(file)) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("d2r-client: loading logo {LAYOUT}: {e}; the 3.3.93847 group values are used");
            fallback_widgets()
        }
    }
}

/// The group's sprite names.
pub fn sheet_names(assets: &Assets) -> Vec<String> {
    widgets(assets).into_iter().map(|w| w.filename).collect()
}

/// The parts once every sprite is read or known unreadable; None while a helper is still on one.
fn parts(assets: &Assets) -> Option<Vec<Part>> {
    let widgets = widgets(assets);
    // Every sprite is asked for before any answer is judged, so one helper pass reads them all.
    let states: Vec<SheetState> = widgets.iter().map(|w| crate::loadscreen::request_sheet(assets, &w.filename)).collect();
    if states.iter().any(|s| matches!(s, SheetState::Reading)) {
        return None;
    }
    Some(widgets.into_iter().zip(states).filter_map(|(widget, state)| match state {
        SheetState::Ready(sheet) => Some(Part { widget, sheet }),
        _ => {
            eprintln!("d2r-client: loading logo {} ({}): not readable; not drawn", widget.name, widget.sprite_path());
            None
        }
    }).collect())
}

/// `sheet` with every frame resampled to `size` (module note).
pub fn scaled_sheet(sheet: &Sheet, size: [u32; 2]) -> Sheet {
    let [w, h] = [size[0].max(1), size[1].max(1)];
    let mut rgba = vec![0u8; (w * sheet.frames * h * 4) as usize];
    for f in 0..sheet.frames as usize {
        let frame = super::cursor::resample(sheet, f, [w, h]);
        for y in 0..h as usize {
            let dst = (y * (w * sheet.frames) as usize + f * w as usize) * 4;
            rgba[dst..dst + w as usize * 4].copy_from_slice(&frame[y * w as usize * 4..(y + 1) * w as usize * 4]);
        }
    }
    Sheet { name: format!("{}@{w}x{h}", sheet.name), frame_w: w, h, frames: sheet.frames, stride: w, strip_w: w * sheet.frames, rgba, frame_rects: Vec::new() }
}

/// The fade-in alpha `t` after the logo first showed.
pub fn fade(t: Duration) -> f32 {
    (t.as_secs_f32() / FADE_IN.as_secs_f32()).clamp(0., 1.)
}

impl CornerLogo {
    /// The quads of this frame: (sheet, source rect, destination rect, alpha); none until the group is ready.
    pub fn quads(&mut self, assets: &Assets, size: [u32; 2], now: Instant) -> Vec<(SheetRef, [f32; 4], [f32; 4], f32)> {
        if self.parts.is_none() {
            self.parts = parts(assets);
        }
        let Some(parts) = self.parts.as_ref() else { return vec![] };
        if parts.is_empty() {
            return vec![];
        }
        let widgets: Vec<Widget> = parts.iter().map(|p| p.widget.clone()).collect();
        let sizes: Vec<[u32; 2]> = parts.iter().map(|p| [p.sheet.frame_w, p.sheet.h]).collect();
        let rects = rects_px(&widgets, &sizes, size, Placement::Corner);
        let drawn = |r: &[f32; 4]| [r[2].round().max(1.) as u32, r[3].round().max(1.) as u32];
        if let Some((for_size, sheets)) = &self.resampling {
            match sheets.try_recv() {
                Ok(sheets) => {
                    self.scaled.push((*for_size, sheets));
                    self.resampling = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.resampling = None,
            }
        }
        let scaled = self.scaled.iter().find(|(s, _)| *s == size).map(|(_, v)| v);
        if scaled.is_none() && self.scaled.len() < HEIGHTS {
            if self.resampling.is_none() {
                let (tx, rx) = mpsc::channel();
                let jobs: Vec<(SheetRef, [u32; 2])> = parts.iter().zip(&rects).map(|(p, r)| (p.sheet.clone(), drawn(r))).collect();
                let helper = std::thread::Builder::new().name("loading logo resample".into()).spawn(move || {
                    let _ = tx.send(jobs.iter().map(|(sheet, size)| Arc::new(scaled_sheet(sheet, *size))).collect());
                });
                match helper {
                    Ok(_) => self.resampling = Some((size, rx)),
                    Err(e) => eprintln!("d2r-client: loading logo resample thread: {e}"),
                }
            }
            return vec![];
        }
        let since = *self.since.get_or_insert(now);
        let t = now.saturating_duration_since(since);
        let alpha = fade(t);
        parts
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let frame = frame_at(p.widget.fps, p.sheet.frames, t.as_secs_f64());
                // Beyond the kept heights the installed sheet is drawn scaled by the renderer.
                let sheet = scaled.map_or_else(|| p.sheet.clone(), |v| v[i].clone());
                let f = sheet.frame_rect(frame);
                (sheet, [f[0] as f32, f[1] as f32, f[2] as f32, f[3] as f32], rects[i], alpha)
            })
            .collect()
    }

    /// Blocks until the running resample is in.
    #[cfg(test)]
    pub fn finish_resample(&mut self) {
        if let Some((size, sheets)) = self.resampling.take() {
            self.scaled.push((size, sheets.recv().expect("resample helper")));
        }
    }

    /// The hidden logo: its clock restarts on the next show.
    pub fn hide(&mut self) {
        self.since = None;
    }

    /// Draws this frame's logo onto `target` (the HUD pass, under the HUD and the UI) from the overlay's game files.
    /// `epoch`: the window device's.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(&mut self, overlay: &d2r_ui::overlay::Overlay, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, format: wgpu::TextureFormat, epoch: u64, size: [u32; 2]) {
        let quads = self.quads(&overlay.assets, size, Instant::now());
        let mut list = DrawList::new();
        list.quad(Tex::White, [0., 0., 1., 1.], [0., 0., size[0] as f32, size[1] as f32], [0., 0., 0., 1.]); // the black frame
        for (sheet, src, dst, alpha) in quads {
            list.quad(Tex::Sheet(sheet), src, dst, [1., 1., 1., alpha]);
        }
        if !self.renderer.as_ref().is_some_and(|(_, f, e)| *f == format && *e == epoch) {
            self.renderer = Some((Renderer::with_epoch(device, queue, format, epoch), format, epoch));
        }
        let (renderer, _, _) = self.renderer.as_mut().expect("made above");
        renderer.encode(device, queue, encoder, target, &list, overlay.glyphs(), size[0], size[1]); // no glyph quads: the atlas is not uploaded
    }

    /// The window lets go of its device (`Window::release_gpu`): the renderer goes; the frames stay on the CPU.
    pub fn release_gpu(&mut self) {
        self.renderer = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corner_frames_are_resampled_to_their_drawn_size_and_fade_in() {
        let s = Sheet::solid("t", 8, 4, 3, [200, 100, 50, 255]);
        let d = scaled_sheet(&s, [4, 2]);
        assert_eq!((d.frame_w, d.h, d.frames, d.stride, d.strip_w, d.rgba.len()), (4, 2, 3, 4, 12, 12 * 2 * 4));
        assert!(d.rgba.chunks(4).all(|p| p == [200, 100, 50, 255]), "an opaque frame keeps its colour");
        assert_eq!(d.frame_rect(2), [8, 0, 4, 2]);
        assert_eq!((fade(Duration::ZERO), fade(Duration::from_millis(125)), fade(Duration::from_secs(1))), (0., 0.5, 1.));
    }

    #[test]
    fn the_logo_is_resampled_off_the_drawing_thread_and_shows_once_in() {
        let assets = Assets::synthetic(Default::default(), Vec::new(), Default::default());
        for name in sheet_names(&assets) {
            assets.insert_sheet(&name, Sheet::solid(&name, 64, 64, 2, [255; 4]));
        }
        let mut logo = CornerLogo::default();
        let now = Instant::now();
        assert!(logo.quads(&assets, [1920, 1080], now).is_empty(), "the black frame while the helper resamples");
        logo.finish_resample();
        let quads = logo.quads(&assets, [1920, 1080], now);
        assert_eq!(quads.len(), sheet_names(&assets).len());
        assert!(quads.iter().all(|q| q.0.name.contains('@')), "the resampled sheets");
    }

    #[test]
    fn the_corner_state_replaces_the_loop_in_the_hud_pass() {
        let hud = include_str!("../ui.rs");
        let at = hud.find("let corner = loading && !panel && intro::loading_on(&overlay.options.store) && intro::corner_on(&overlay.options.store);").expect("hud_pass");
        let movie = hud[at..].find("size, (world_drawn && !covered) || corner || panel);").expect("the loop stops for corner and the panel");
        let draw = hud[at..].find("w.corner.encode(overlay,").expect("the logo draws");
        assert!(movie < draw && draw < hud[at..].find("w.automap.frame(").unwrap(), "under the automap and the HUD");
        let release = hud.find("self.corner.release_gpu();").unwrap();
        assert!(release < hud.find("if !device_on()").unwrap(), "released with the loading movie's pass, always");
        assert!(include_str!("intro.rs").contains("s.get(ids::LOADING_SCREEN).as_str() == Some(\"corner\")"));
        assert!(include_str!("corner_logo.rs").contains("list.quad(Tex::White, [0., 0., 1., 1.], [0., 0., size[0] as f32, size[1] as f32], [0., 0., 0., 1.]);"), "the black frame first");
    }
}
