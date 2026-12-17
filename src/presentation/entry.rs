//! crates/client-split: the presentation entry points that open the window (moved unchanged from presentation.rs).
//! The window (presentation/window.rs) is in the bin and `Presenter` in the library, so `attach`, `run` and
//! `spawn` are the extension trait `PresenterWindow`; the bin's `presentation` module re-exports this file.

use std::sync::Arc;

use super::window;
#[cfg(d2r_world_host)]
use super::Wake;
use super::{channel, err, offline_snapshot, Config, PresentationError, Presenter};

/// The test launcher allows the unattended mouse hand (`window::hand`).
pub fn arm_hand() {
    window::hand::arm();
}

#[cfg(d2r_world_host)]
pub(crate) fn arm_realm_hand(script: &str, prefix: &str) {
    window::hand::reset_script(script, prefix);
}

#[cfg(all(windows, feature = "world"))]
pub(crate) use super::window::fit_initial_window;

#[cfg(d2r_world_host)]
pub(crate) use super::window::attached::{AttachedGame, RenderEvent, RenderNotice, RenderStop, native_close_ends_process};

/// The window side of [`Presenter`]: open the window, run it on its own thread or attach it to the realm's.
pub(crate) trait PresenterWindow {
    #[cfg(d2r_world_host)]
    fn attach<G: Copy + Eq>(
        self,
        config: Config,
        link: crate::realm_link::GameLink,
        window: Arc<winit::window::Window>,
        proxy: winit::event_loop::EventLoopProxy<Wake>,
        generation: G,
    ) -> Result<AttachedGame<G>, PresentationError>;
    fn run(self, config: Config) -> Result<(), PresentationError>;
    #[cfg(not(target_os = "macos"))]
    fn spawn(self, config: Config) -> std::io::Result<std::thread::JoinHandle<Result<(), PresentationError>>>;
}

impl PresenterWindow for Presenter {
    /// Attach after the realm released its surface and stage, using its event loop and window.
    #[cfg(d2r_world_host)]
    fn attach<G: Copy + Eq>(
        self,
        config: Config,
        link: crate::realm_link::GameLink,
        window: Arc<winit::window::Window>,
        proxy: winit::event_loop::EventLoopProxy<Wake>,
        generation: G,
    ) -> Result<AttachedGame<G>, PresentationError> {
        AttachedGame::attach(self, config, link, window, proxy, generation)
    }

    /// Open the window and run until the user closes it or the network side ends. Blocks the calling thread.
    fn run(self, config: Config) -> Result<(), PresentationError> {
        window::run(self.shared, self.actions, config, false)
    }

    /// Run the window on its own thread (Windows, X11 and Wayland allow an event loop off the main thread).
    #[cfg(not(target_os = "macos"))]
    fn spawn(self, config: Config) -> std::io::Result<std::thread::JoinHandle<Result<(), PresentationError>>> {
        crate::worker_stack::builder("d2r-client presentation")
            .spawn(move || window::run(self.shared, self.actions, config, true))
    }
}

/// Offline visual check: the window with [`offline_snapshot`] and no server. Actions are printed to stderr; the
/// window stays open until the user closes it.
pub fn run_offline(config: Config) -> Result<(), PresentationError> {
    let (publisher, presenter, actions) = channel();
    publisher.publish(offline_snapshot());
    let printer = std::thread::Builder::new()
        .name("d2r-client offline actions".into())
        .spawn(move || {
            while let Some(action) = actions.recv() {
                eprintln!("d2r-client offline: {action:?}");
            }
        })
        .map_err(err("offline action thread"))?;
    let result = presenter.run(config);
    drop(publisher);
    let _ = printer.join();
    result
}
