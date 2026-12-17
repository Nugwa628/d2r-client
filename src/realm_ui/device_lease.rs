//! The realm event loop is the lifetime owner. Scene borrowers carry only a generation and Arc clones.

use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Owner<G> {
    Realm(u64),
    Game(G),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase<G> {
    Realm(u64),
    ClosingRealm { realm: u64, game: G },
    FreeForGame(G),
    Game(G),
    ReadyForRealm(G),
    Sealed,
}

pub(super) struct SceneUse<D, R, G> {
    pub device: Arc<D>,
    pub immutable: Arc<R>,
    pub owner: Owner<G>,
}

/// Implement only for the renderer's checked close receipt. A SceneUse is not a close receipt.
pub(super) trait CertifiedClose<D, R, G> {
    fn retired_owner(&self) -> Owner<G>;
    fn device(&self) -> &Arc<D>;
    fn immutable(&self) -> &Arc<R>;
}

pub(super) struct AppDevice<D, R, G> {
    device: Arc<D>,
    immutable: Arc<R>,
    phase: Phase<G>,
    realm: u64,
    last_game: Option<G>,
    pending_renderer: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl<D, R, G: Copy + Ord> AppDevice<D, R, G> {
    pub(super) fn new(device: Arc<D>, immutable: Arc<R>) -> Self {
        Self { device, immutable, phase: Phase::Realm(1), realm: 1, last_game: None, pending_renderer: None }
    }

    pub(super) fn realm(&self) -> Result<SceneUse<D, R, G>, &'static str> {
        match self.phase {
            Phase::Realm(generation) => Ok(self.borrow(Owner::Realm(generation))),
            _ => Err("realm renderer is outside its surface generation"),
        }
    }

    pub(super) fn start_handoff(&mut self, game: G) -> Result<Owner<G>, &'static str> {
        match self.phase {
            Phase::Realm(realm) if self.last_game.is_none_or(|last| game > last) => {
                self.revoke_unclaimed_renderer();
                self.phase = Phase::ClosingRealm { realm, game };
                self.last_game = Some(game);
                Ok(Owner::Realm(realm))
            }
            _ => Err("renderer handoff is already active or the game generation is stale"),
        }
    }

    /// The caller has dropped the realm surface and consumed the renderer's positive close receipt.
    pub(super) fn realm_closed(&mut self, game: G, receipt: &impl CertifiedClose<D, R, G>) -> Result<(), &'static str> {
        if let Phase::ClosingRealm { realm, game: pending } = self.phase
            && pending == game && self.matches(receipt, Owner::Realm(realm))
        {
            self.phase = Phase::FreeForGame(game);
            return Ok(());
        }
        Err("renderer close belongs to a different realm generation or device")
    }

    pub(super) fn attach_game(&mut self, game: G) -> Result<SceneUse<D, R, G>, &'static str> {
        if self.phase != Phase::FreeForGame(game) {
            return Err("game renderer requires the matching certified realm close");
        }
        self.phase = Phase::Game(game);
        Ok(self.borrow(Owner::Game(game)))
    }

    /// The caller has checked the presenter's joined close and released surface for this game.
    pub(super) fn game_closed(&mut self, game: G, receipt: &impl CertifiedClose<D, R, G>) -> Result<(), &'static str> {
        if self.phase != Phase::Game(game) || !self.matches(receipt, Owner::Game(game)) {
            return Err("renderer close belongs to a different game generation or device");
        }
        self.revoke_unclaimed_renderer();
        self.phase = Phase::ReadyForRealm(game);
        Ok(())
    }

    /// Covers pre-attach failure after a certified realm close. An attempted attach must prove its cleanup.
    pub(super) fn game_never_attached(&mut self, game: G) -> Result<(), &'static str> {
        if self.phase != Phase::FreeForGame(game) {
            return Err("the game renderer already borrowed the device or the realm has not closed");
        }
        self.phase = Phase::ReadyForRealm(game);
        Ok(())
    }

    /// The caller has joined the network owner and consumed this game's matching realm return acknowledgement.
    pub(super) fn reopen_realm(&mut self, game: G) -> Result<SceneUse<D, R, G>, &'static str> {
        if self.phase != Phase::ReadyForRealm(game) {
            return Err("realm surface requires the matching certified game close");
        }
        self.realm = self.realm.checked_add(1).ok_or("realm renderer generation exhausted")?;
        self.phase = Phase::Realm(self.realm);
        self.realm()
    }

    pub(super) fn seal(&mut self) {
        self.revoke_unclaimed_renderer();
        self.phase = Phase::Sealed;
    }

    pub(super) fn finish_realm(&mut self, receipt: &impl CertifiedClose<D, R, G>) -> Result<(), &'static str> {
        if let Phase::Realm(realm) = self.phase
            && self.matches(receipt, Owner::Realm(realm))
        {
            self.seal();
            return Ok(());
        }
        Err("final close belongs to a different realm generation or device")
    }

    fn borrow(&self, owner: Owner<G>) -> SceneUse<D, R, G> {
        SceneUse { device: self.device.clone(), immutable: self.immutable.clone(), owner }
    }

    fn matches(&self, receipt: &impl CertifiedClose<D, R, G>, owner: Owner<G>) -> bool {
        receipt.retired_owner() == owner && Arc::ptr_eq(receipt.device(), &self.device)
            && Arc::ptr_eq(receipt.immutable(), &self.immutable)
    }
}

impl<D,R,G> AppDevice<D,R,G> {
    fn revoke_unclaimed_renderer(&mut self) {
        if let Some(cancel) = self.pending_renderer.take() { cancel(); }
    }
}
impl<D,R,G> Drop for AppDevice<D,R,G> {
    fn drop(&mut self) { self.revoke_unclaimed_renderer(); }
}
#[cfg(d2r_world_host)]
impl<G: Copy + Ord>
    AppDevice<
        d2r_render::world_host::app_device::AppGpu,
        d2r_render::world_host::app_device::ImmutableRetention,
        G,
    >
{
    /// Event-loop side only, before moving the ticket into the Stage or world opener.
    pub(super) fn reserve_renderer(
        &mut self,
        borrowed: &SceneUse<
            d2r_render::world_host::app_device::AppGpu,
            d2r_render::world_host::app_device::ImmutableRetention,
            G,
        >,
    ) -> Result<d2r_render::world_host::app_device::SceneTicket, String> {
        use d2r_render::world_host::app_device::Host;
        if !Arc::ptr_eq(&self.device, &borrowed.device)
            || !Arc::ptr_eq(&self.immutable, &borrowed.immutable)
        {
            return Err("foreign outer renderer borrow".into());
        }
        let role = match (self.phase, borrowed.owner) {
            (Phase::Realm(a), Owner::Realm(b)) if a == b => Host::Stage,
            (Phase::Game(a), Owner::Game(b)) if a == b => Host::World,
            _ => return Err("renderer request belongs to a stale outer phase".into()),
        };
        let ticket = self.device.reserve(&self.immutable, role)?;
        let cancel = ticket.cancellation();
        self.pending_renderer = Some(Box::new(move || cancel.revoke_unclaimed()));
        Ok(ticket)
    }
}
