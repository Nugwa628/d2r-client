//! Bridge from the typed 0x11 slots to the active world host's synchronous draw phase.

use d2r_render::world_frame::unit_overlay::{OverlayPose, StagedOverlays, StagedOverlayOwner};

use super::{OverlayAsset, OverlayCommand, OverlaySlots, OverlayHost, OverlayRecipient, SkillOwner};

impl OverlaySlots<u64> {
    /// The current assignment is from the same world snapshot used to stage the hero.
    pub fn render_overlays(
        &mut self,
        commands: impl IntoIterator<Item = OverlayCommand>,
        draw: &mut dyn StagedOverlays,
        assignment: Option<SkillOwner>,
        conflicts: &dyn Fn(OverlayRecipient, OverlayAsset) -> bool,
    ) {
        self.overlay_frame(commands, &mut Frame { draw, assignment, conflicts });
    }
}

struct Frame<'a> {
    draw: &'a mut dyn StagedOverlays,
    assignment: Option<SkillOwner>,
    conflicts: &'a dyn Fn(OverlayRecipient, OverlayAsset) -> bool,
}

impl OverlayHost for Frame<'_> {
    type Anchor = OverlayPose;
    type Instance = u64;

    fn overlay_anchor(&self, owner: OverlayRecipient) -> Option<OverlayPose> {
        let owner = match owner {
            OverlayRecipient::Local { id, assignment } if self.assignment == Some(assignment) => StagedOverlayOwner::Local(id),
            OverlayRecipient::Local { .. } => return None,
            OverlayRecipient::OtherPlayer { id, generation } => StagedOverlayOwner::Other { id, generation },
            OverlayRecipient::Monster { id, spawn } => StagedOverlayOwner::Monster { id, spawn },
            OverlayRecipient::Object { .. } => return None, // Overhead text only
        };
        self.draw.overlay_pose(owner)
    }

    fn overlay_ready(&self, owner: OverlayRecipient, asset: OverlayAsset) -> bool {
        !(self.conflicts)(owner, asset) && self.draw.overlay_ready(asset.id)
    }

    fn overlay_playing(&self, serial: u64) -> bool { self.draw.overlay_playing(serial) }
    fn start_overlay(&mut self, _owner: OverlayRecipient, asset: OverlayAsset, anchor: &OverlayPose) -> Option<u64> {
        self.draw.start_overlay(asset.id, *anchor)
    }
    fn start_aura_overlay(&mut self, owner: OverlayRecipient, asset: OverlayAsset, anchor: &OverlayPose, aura: Option<u16>) -> Option<u64> {
        // aura-turn 1212: a linked hold names its owner and state, so the engine draws it only in its aura turn.
        let staged = match owner {
            OverlayRecipient::Local { id, .. } => Some(StagedOverlayOwner::Local(id)),
            OverlayRecipient::OtherPlayer { id, generation } => Some(StagedOverlayOwner::Other { id, generation }),
            OverlayRecipient::Monster { id, spawn } => Some(StagedOverlayOwner::Monster { id, spawn }),
            OverlayRecipient::Object { .. } => None,
        };
        self.draw.start_aura_overlay(asset.id, *anchor, aura.zip(staged).map(|(state, owner)| (owner, state)))
    }
    fn follow_overlay(&mut self, serial: u64, anchor: &OverlayPose) { self.draw.follow_overlay(serial, *anchor); }
    fn cut_overlay(&mut self, serial: u64) { self.draw.cut_overlay(serial); }
}
