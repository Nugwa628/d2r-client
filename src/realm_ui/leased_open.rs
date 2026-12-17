//! Event-loop reservation and worker-side consumption of the renderer's real tickets.
use super::device_lease::{AppDevice, Owner, SceneUse};
use super::window_session::SessionId;
use d2r_render::world_frame::WorldOpenOptions;
use d2r_render::world_host::app_device::{AppGpu, CancelScene, ImmutableRetention, SceneTicket};
use d2r_render::world_host::client::WorldScene;
use d2r_render::world_host::frontend::{FrontendScene, StageSpec};
use std::path::PathBuf;

pub(super) type Lease = AppDevice<AppGpu, ImmutableRetention, SessionId>;
pub(super) type Borrow = SceneUse<AppGpu, ImmutableRetention, SessionId>;

pub(super) struct StageOpen(SceneTicket);
pub(crate) struct WorldOpen {
    ticket: Option<SceneTicket>,
    revoke: Option<CancelScene>,
    source: std::sync::Arc<d2r_render::world_host::object_state::Inputs>,
}

impl Drop for WorldOpen {
    fn drop(&mut self) {
        if let Some(revoke) = self.revoke.take() {
            revoke.revoke_unclaimed();
        }
    }
}

/// Reserve once as StageState leaves Idle, on the loop that owns this Realm generation.
pub(super) fn stage(lease: &mut Lease, scene: &Borrow) -> Result<StageOpen, String> {
    if !matches!(scene.owner, Owner::Realm(_)) {
        return Err("a Stage cannot use a gameplay scene reservation".into());
    }
    lease.reserve_renderer(scene).map(StageOpen)
}

/// Reserve on the owning event loop after the previous live world closer has been consumed.
pub(super) fn world(lease: &mut Lease, scene: &Borrow, session: SessionId, input: &crate::world_pointer::ObjectInput) -> Result<WorldOpen, String> {
    if scene.owner != Owner::Game(session) {
        return Err("a world request is outside the presenter's game generation".into());
    }
    let source = input.0.as_ref().ok_or("the current world has no object-input owner")?.clone();
    let ticket = lease.reserve_renderer(scene)?;
    let revoke = Some(ticket.cancellation());
    Ok(WorldOpen { ticket: Some(ticket), revoke, source })
}

impl StageOpen {
    pub(super) fn cancellation(&self) -> CancelScene { self.0.cancellation() }

    pub(super) fn open(self, root: PathBuf, extent: [u32; 2], specs: &[StageSpec]) -> Result<FrontendScene, String> {
        FrontendScene::open_leased(root, crate::presentation::WORLD_BACKEND, extent, specs, self.0)
    }
}

impl WorldOpen {
    pub(crate) fn open(mut self, request: WorldOpenOptions, confirmed_class: Option<u8>) -> Result<WorldScene, String> {
        request.check()?;
        let ticket = self.ticket.take().expect("world opener owns the ticket");
        WorldScene::open_leased(request, confirmed_class, ticket, self.source.clone())
    }
}
