//! The Viewer tab's start-up movie rows for the connected client, played by cinema's VP8 player
//! (`d2r_cinema::Player`, `gpu::MoviePass`; installed files only, nothing bundled).
//!
//! - `viewer.intro_video` (default on): the realm window (`d2r-client realm`) opens with the game's start-up logo movie,
//!   `data/hd/global/video/logoanim.webm` and `data/hd/local/video/logoanim.flac`. Fit the entire frame
//!   to the window. A key or left click skips to the first realm screen (tentative input rule).
//! - `viewer.loading_screen` (fit, the default): the play window shows the title-screen loop
//!   `data/hd/global/video/logoloop.webm` (SOURCE: silent, the title-screen loop, logo) while the world host has
//!   not drawn a world (the join, an act load), fitted as above, under the UI; `off` keeps the black frame. `corner`
//!   draws the game's logo group in its own placement instead of the loop ([`super::corner_logo`]).
//!   Only in the world host build (feature `world`); without it the window never draws a world.
//! - The viewer joins logoanim into logoloop during its own start-up loading; the client's realm screens come between
//!   the two, so each plays on its own (AUTHORED).
//! - Either movie missing or undecodable: black, one console line (the viewer falls back to its sprite logo).
//! - The movie pass follows the window device (fix's rule for the HUD pass): a window moves onto another device
//!   (the play window's `Gfx::with_world` when a world opens and back on a level change; realm's
//!   `Gfx::with_stage` when the 3D stage opens). Each device is another wgpu instance whose objects are looked up by
//!   id in its own registry, so a pass made on the previous device would bind whatever object of the new one has the
//!   same id. [`Movie::encode`] takes the window device's epoch and makes the pass again when it changed; the play
//!   window passes `presentation::window::Gfx::device_epoch` (through the HUD state), the realm window its UI
//!   renderer's `d2r_ui::gpu::Renderer::device_epoch` (a renderer per window device). The window drops the
//!   pass whenever it lets go of a device ([`Movie::release_device_pass`]); an ended movie drops it too.
//!
//! `D2R_CLIENT_INTRO=0` turns both off.
use std::time::Instant;

use d2r_cinema::gpu::MoviePass;
use d2r_cinema::Player;
use d2r_ui::options::store::{self, viewer::ids};

/// The off switch (module note).
pub const ENV: &str = "D2R_CLIENT_INTRO";
/// The start-up movie and its sound (SOURCE, module note).
pub const LOGO_ANIM: (&str, &str) = ("data/hd/global/video/logoanim.webm", "data/hd/local/video/logoanim.flac");
/// The title-screen loop (SOURCE, silent).
pub const LOGO_LOOP: &str = "data/hd/global/video/logoloop.webm";

/// What a window plays (module note).
pub struct Movie {
    player: Option<Player>,
    /// the pass, its target format and the window device epoch it was made on (module note)
    pass: Option<(MoviePass, wgpu::TextureFormat, u64)>,
    last: Option<Instant>,
    /// the movie could not be played: not opened again in this window
    failed: bool,
}

impl Default for Movie {
    fn default() -> Self {
        Self::none()
    }
}

impl Movie {
    /// The pass goes with its device;
    /// the player (decoder, clock, sound) stays.
    pub fn release_gpu(&mut self) {
        self.pass = None;
    }

    fn new(player: Option<Player>) -> Self {
        Self { player, pass: None, last: None, failed: false }
    }

    /// Nothing to play.
    pub fn none() -> Self {
        Self::new(None)
    }

    /// Whether a movie plays (or waits for its first picture).
    pub fn active(&self) -> bool {
        self.player.is_some()
    }

    /// Ends the movie and its sound (the pass goes with it).
    pub fn stop(&mut self) {
        if let Some(mut p) = self.player.take() {
            p.sound.stop();
        }
        self.last = None;
        self.pass = None;
    }

    /// The window lets go of its device (module note): the pass goes before the device's handles.
    pub fn release_device_pass(&mut self) {
        self.pass = None;
    }

    /// The window device epoch the pass was made on (None: no pass).
    pub fn pass_epoch(&self) -> Option<u64> {
        self.pass.as_ref().map(|p| p.2)
    }

    /// Steps the player clock and returns true while the movie should render a frame.
    fn advance(&mut self) -> bool {
        let Some(p) = self.player.as_mut() else { return false };
        let now = Instant::now();
        let dt = self.last.map_or(0., |t| (now - t).as_secs_f32().min(0.25));
        self.last = Some(now);
        let playing = p.step(dt);
        if let Some(e) = p.movie.error() {
            println!("d2r-client movie: {e} (black instead)");
            self.failed = true;
        }
        if !playing || self.failed {
            self.stop();
            return false;
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_stepped(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, format: wgpu::TextureFormat, epoch: u64, [w, h]: [u32; 2]) {
        let Some(p) = self.player.as_mut() else { return };
        if !pass_fits(self.pass.as_ref().map(|p| (p.1, p.2)), format, epoch) {
            self.pass = Some((MoviePass::new(device, format), format, epoch));
        }
        let view = p.view(w, h);
        if let Some((pass, ..)) = self.pass.as_mut() {
            pass.encode(device, queue, encoder, target, view.as_ref(), w, h);
        }
    }

    /// Steps the clock and draws the picture (black until the first one) into `target`, cleared.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, format: wgpu::TextureFormat, epoch: u64, [w, h]: [u32; 2]) -> bool {
        if !self.advance() {
            return false;
        }
        self.encode_stepped(device, queue, encoder, target, format, epoch, [w, h]);
        true
    }
}

/// Whether a pass made for `(format, epoch)` (None: no pass) serves a frame of `format` on window device `epoch`
/// (module note; fix's `pass_stale`).
pub fn pass_fits(made: Option<(wgpu::TextureFormat, u64)>, format: wgpu::TextureFormat, epoch: u64) -> bool {
    made.is_some_and(|(f, e)| f == format && !super::hud::pass_stale(e, epoch))
}

fn store_value(s: &store::Shared, f: impl Fn(&store::Store) -> bool) -> bool {
    s.read().is_ok_and(|s| f(&s))
}

/// Whether the start-up movie plays (the row and the switch).
pub fn intro_on(s: &store::Shared) -> bool {
    super::switch_on(ENV) && store_value(s, |s| s.get_bool(ids::INTRO_VIDEO))
}

/// Whether the loading movie plays (the row, the switch and the world host build).
pub fn loading_on(s: &store::Shared) -> bool {
    cfg!(feature = "world") && super::switch_on(ENV) && store_value(s, |s| s.get(ids::LOADING_SCREEN).as_str() != Some("off"))
}

/// Whether the Loading Screen row is `corner` and the corner logo is not switched off ([`super::corner_logo`]).
pub fn corner_on(s: &store::Shared) -> bool {
    super::switch_on(super::corner_logo::ENV) && store_value(s, |s| s.get(ids::LOADING_SCREEN).as_str() == Some("corner"))
}

/// The realm window's start-up movie (module note).
pub fn start_intro(s: &store::Shared) -> Movie {
    Movie::new(intro_on(s).then(|| Player::open(LOGO_ANIM.0, Some(LOGO_ANIM.1), 0, false)))
}

/// Steps the realm start-up movie before swapchain acquire; returns false once skipped or finished.
pub fn realm_advance(m: &mut Movie, skip: bool) -> bool {
    if !m.active() {
        return false;
    }
    if skip {
        m.stop();
        return false;
    }
    m.advance()
}

/// Encodes and submits the already-stepped realm start-up movie into `swap`.
pub fn realm_encode(m: &mut Movie, device: &wgpu::Device, queue: &wgpu::Queue, swap: &wgpu::Texture, format: wgpu::TextureFormat, epoch: u64) {
    let view = swap.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("clientui intro") });
    m.encode_stepped(device, queue, &mut encoder, &view, format, epoch, [swap.width(), swap.height()]);
    queue.submit([encoder.finish()]);
}

/// Steps and encodes the realm start-up movie into `swap`; returns false once skipped or finished.
#[allow(clippy::too_many_arguments, dead_code)]
pub fn realm_frame(m: &mut Movie, device: &wgpu::Device, queue: &wgpu::Queue, swap: &wgpu::Texture, format: wgpu::TextureFormat, epoch: u64, skip: bool) -> bool {
    if !realm_advance(m, skip) {
        return false;
    }
    realm_encode(m, device, queue, swap, format, epoch);
    true
}

/// The play window's loading movie (module note), in the HUD pass before the HUD: plays while no world is drawn.
/// `epoch`: the window device's (`Gfx::device_epoch`).
#[allow(clippy::too_many_arguments)]
pub fn loading_frame(m: &mut Movie, s: &store::Shared, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, format: wgpu::TextureFormat, epoch: u64, size: [u32; 2], world_drawn: bool) {
    if world_drawn || !loading_on(s) {
        m.stop();
        return;
    }
    if !m.active() && !m.failed {
        m.player = Some(Player::open(LOGO_LOOP, None, 0, true));
    }
    m.encode(device, queue, encoder, target, format, epoch, size);
}
