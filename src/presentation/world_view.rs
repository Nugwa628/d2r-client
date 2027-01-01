//! world_view (presentation-client, monster step 6): the drawn bounds of one engine world frame turned into the
//! window's pick candidates ([`WorldPicks`]), for the ordinary NPC, stash and monster selection path.
//!
//! The engine world frame host (`d2r_render::world_frame::WorldFrameHost`, driven by `window::world_host`
//! with the `world` feature) reports, after each frame, the screen boxes of the external units it drew
//! (`external_bounds`: supplier key, `[x, y, w, h]` output pixels, y down). This module is the CPU half of that path
//! and has no engine dependency, so it is built and tested in every client build:
//! - [`actor_of_supplier`]: the inverse of the engine's `server_key(spawn, server_id)` key
//!   (`(spawn << 32) | server_id`, below the renderer's external bit 62), back to the client's exact instance key
//!   (`monster_view::ActorKey`);
//! - [`drawn_units`]: the boxes as `world_feed::DrawnBounds`;
//! - [`frame_picks`]: grassref's `world_pointer::world_picks` over those bounds and the published
//!   `PointerSnapshot` (live actors with monstats2 selection, the eligible stash);
//! - [`ObjectSupply`]: the window's half of the server objects in the session's one inbox.
//!
//! # One inbox (units and server objects)
//!
//! The session has one `world_feed::CommandInbox`. Play's pointer producer appends, per publish, its unit commands and
//! then the stash binding's host pairs (`UnitCommand::Object`, `stash_pick::ObjectCommand::host_command`). The inbox
//! drops what the window has not taken when an act load's `Reset` arrives; the engine has no object reset. So
//! [`ObjectSupply::split`] keeps the keys the host was given and, at each `Reset`, removes all of them in that place of
//! the order. A removal of a key the host never got (its spawn was trimmed) is not passed on. The frame's object boxes
//! are kept only for keys the host holds ([`ObjectSupply::drawn`]): after a despawn or a reused GUID (the old key's
//! removal, then a new key) the old key is never a candidate, even if a box for it is still reported.
//!
//! # Scaled window (perf H4)
//!
//! With a world open, the swap chain keeps the open extent (`WorldOpenOptions::extent`) when the window is resized, and
//! the presentation stretches it over the client area: the patched wgpu-hal DX12 swap chain is created with
//! `DXGI_SCALING_STRETCH` (SOURCE), so each axis scales on its own, with no letterbox. [`frame_cursor`] maps the
//! window's cursor into frame pixels, where the UI, its covered rectangles and the drawn world boxes all live, so the
//! press, the hover and the title read one coordinate space. A cursor that left the window (`[-1, -1]`) stays outside.
//!
//! # Matching frame (grassref rule)
//!
//! The window builds the candidates right after the frame that draws the world and uses them only for that frame's
//! press and hover. `None` bounds (no host, a frame not shown) give no candidates: no fallback box.
//!
//! # Camera
//!
//! The window includes side-panel pan in the focus. Projected host rectangles, including the neutral bounds of
//! deliberately hidden doors, are already in frame pixels. Applying the focus or zoom to them again would shift hits.

use std::sync::Arc;

use d2r_ui::draw::Rect;
use d2_gs::monsters::ServerUnitId;

use std::collections::BTreeSet;

use super::WorldPicks;
use crate::monster_view::{ActorKey, GameplayView, ViewPan};
use crate::stash_pick::{drawn_from_supplier, HostObjectCommand};
use crate::world_feed::{DrawnBounds, UnitCommand};
use crate::world_pointer::{world_picks_with_roots, DrawnWorld, PointerSnapshot};

/// Window pixels -> rendered-frame pixels for a frame of `frame` pixels stretched over a client area of `client`
/// pixels (module note). The identity when the sizes agree; a zero client area (minimized) leaves the cursor as it is.
pub fn frame_cursor(cursor: [f32; 2], client: [u32; 2], frame: [u32; 2]) -> [f32; 2] {
    if client[0] == 0 || client[1] == 0 || client == frame {
        return cursor;
    }
    [cursor[0] * frame[0] as f32 / client[0] as f32, cursor[1] * frame[1] as f32 / client[1] as f32]
}

/// The server object keys one world host holds (module note "One inbox"). One per open host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObjectSupply {
    held: BTreeSet<u64>,
}

impl ObjectSupply {
    /// One drained inbox batch, in order: the unit commands for the unit store (`Reset` included) and the object pairs
    /// for `ServerObjectHost::object_command`. A `Reset` first removes every held key (ascending key order); a
    /// removal of a key not held is dropped; a supply is passed on and held.
    pub fn split(&mut self, commands: Vec<UnitCommand>) -> (Vec<UnitCommand>, Vec<HostObjectCommand>) {
        let (mut units, mut objects) = (Vec::new(), Vec::new());
        for command in commands {
            match command {
                UnitCommand::Object((key, Some(object))) => {
                    self.held.insert(key);
                    objects.push((key, Some(object)));
                }
                UnitCommand::Object((key, None)) => {
                    if self.held.remove(&key) {
                        objects.push((key, None));
                    }
                }
                UnitCommand::Reset(identity) => {
                    objects.extend(std::mem::take(&mut self.held).into_iter().map(|key| (key, None)));
                    units.push(UnitCommand::Reset(identity));
                }
                unit => units.push(unit),
            }
        }
        (units, objects)
    }

    /// The host's object boxes of this frame, only for keys it holds.
    pub fn drawn(&self, bounds: Vec<(u64, [f32; 4])>) -> Vec<(u64, [f32; 4])> {
        bounds.into_iter().filter(|(key, _)| self.held.contains(key)).collect()
    }

    /// Apply the same despawn and reset boundary to the separate interaction geometry.
    pub fn hidden_doors(&self, mut rows: Vec<HiddenDoorBounds>) -> Vec<HiddenDoorBounds> {
        rows.retain(|(key, ..)| self.held.contains(key));
        rows
    }

    /// Keys the host holds.
    pub fn held(&self) -> usize {
        self.held.len()
    }
}

/// Supplier key, record, shown mode, and projected neutral bounds in output pixels.
pub type HiddenDoorBounds = (u64, u16, u8, [f32; 4]);

fn visible_door_rect([x, y, w, h]: [f32; 4], size: [f32; 2]) -> Option<Rect> {
    let (right, bottom) = (x + w, y + h);
    if ![x, y, right, bottom, size[0], size[1]].iter().all(|v| v.is_finite()) {
        return None;
    }
    let (left, top) = (x.max(0.), y.max(0.));
    let (width, height) = (right.min(size[0]) - left, bottom.min(size[1]) - top);
    (width > 0. && height > 0.).then(|| Rect::new(left, top, width, height))
}

/// What one world frame drew, by supplier key (`[x, y, w, h]`, output pixels, y down).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameBounds {
    /// Copied resident Harrogath host frame for the physical press observer.
    pub waypoint_frame: Option<u64>,
    /// Server monsters (`WorldFrameHost::external_bounds`).
    pub units: Vec<(u64, [f32; 4])>,
    /// Classic name anchors of the same drawn server monsters
    /// (`WorldFrameHost::external_name_anchors`), for the town NPC hover label.
    pub name_anchors: Vec<(u64, [f32; 2])>,
    /// Server objects (`ServerObjectHost::object_bounds`, grassref: a server object on a placed preset from
    /// the regular instance, any other from the engine's own set), kept for held keys only ([`ObjectSupply::drawn`]).
    pub objects: Vec<(u64, [f32; 4])>,
    /// Only deliberately hidden, fully accounted-for doors. These are never reported as real draws.
    pub hidden_doors: Vec<HiddenDoorBounds>,
    /// Object roots from the same frame and suppliers as the raw object boxes.
    pub object_roots: Vec<(u64, [f32; 2])>,
    /// Bank instance root from the same frame and supplier as its object box.
    pub stash_root: Option<(u64, [f32; 2])>,
    /// Server ground items (automap `crate::ground_pick::GroundKey::supplier_key`: item id and live item spawn).
    /// Empty until a renderer draws ground items (UNRESOLVED there), so no ground item is picked from a world frame yet.
    pub items: Vec<(u64, [f32; 4])>,
    /// Supplier key and arrival of each active ground drop clip in this frame.
    pub item_flights: Vec<(u64, u64)>,
    /// Other player units by server unit id (`WorldFrameHost::other_bounds`, engine
    /// `others::Others::bounds`), for the window's player press only (`move_input::player_under`).
    pub players: Vec<(u32, [f32; 4])>,
    /// Indices into this redraw's immutable overhead rows and their projected actor roots.
    #[cfg(feature = "world")]
    pub overhead_points: Vec<(usize, [f32; 2])>,
}

// Refines conservative GPU-posed object boxes to exact CPU-posed screen rects when cursor/selection needs them.
pub fn exact_objects(
    objects: &mut Vec<(u64, [f32; 4])>,
    offered: impl Fn(u64) -> bool,
    classic: impl Fn(u64) -> bool,
    cursors: &[[f32; 2]],
    all: bool,
    exact: impl Fn(u64) -> Option<Option<[f32; 4]>>,
) {
    objects.retain_mut(|(key, r)| {
        let near = || cursors.iter().any(|c| Rect::new(r[0], r[1], r[2], r[3]).contains(*c));
        if !offered(*key) || !(all || classic(*key) || near()) {
            return true;
        }
        match exact(*key) {
            Some(Some(own)) => *r = own,
            Some(None) => return false,
            None => {}
        }
        true
    });
}

/// The client instance key of an engine supplier key (`server_key`). `None` for a key no server unit gives
/// (the external bit or above, or a spawn of 2^30 and above).
pub fn actor_of_supplier(key: u64) -> Option<ActorKey> {
    (key >> 62 == 0 && key >> 32 < 1 << 30).then(|| ActorKey { id: ServerUnitId(key as u32), spawn: (key >> 32) as u32 })
}

/// The drawn unit boxes by instance. A key no server unit gives, a non-finite box or an empty one is left out.
pub fn drawn_units(bounds: &[(u64, [f32; 4])]) -> DrawnBounds {
    bounds
        .iter()
        .filter(|(_, r)| r.iter().all(|v| v.is_finite()) && r[2] > 0. && r[3] > 0.)
        .filter_map(|&(k, r)| Some((actor_of_supplier(k)?, Rect::new(r[0], r[1], r[2], r[3]))))
        .collect()
}

/// The candidates of the frame whose bounds are `bounds`, for an output of `size` pixels. `None` without the
/// pointer snapshot, without a drawn frame, or before the player is placed.
pub fn frame_picks(pointer: Option<&PointerSnapshot>, bounds: Option<&FrameBounds>, size: [f32; 2]) -> Option<Arc<WorldPicks>> {
    frame_picks_at(pointer, bounds, size, None)
}

/// [`frame_picks`] with the camera at `focus` (the frame's predicted player focus,
/// `play::movement::MovementView::focus`), so the picks use the camera the world frame was drawn with.
pub fn frame_picks_at(pointer: Option<&PointerSnapshot>, bounds: Option<&FrameBounds>, size: [f32; 2], focus: Option<[f32; 2]>) -> Option<Arc<WorldPicks>> {
    frame_picks_from(&Default::default(),pointer,bounds,size,focus)
}
pub fn frame_picks_from(input: &crate::world_pointer::ObjectInput, pointer: Option<&PointerSnapshot>, bounds: Option<&FrameBounds>, size: [f32; 2], focus: Option<[f32; 2]>) -> Option<Arc<WorldPicks>> {
    let (pointer, bounds) = (pointer?, bounds?);
    let mut view = pointer.view(size, ViewPan::Closed)?;
    if let Some(f) = focus {
        view.focus = f;
    }
    let units = drawn_units(&bounds.units);
    #[allow(unused_mut)]
    let mut objects = drawn_from_supplier(&bounds.objects);
    if crate::portal_pick::enabled() { crate::portal_pick::extend_drawn(&input.frame(), pointer, &view, &mut objects); } // Warp / portal click areas
    if !bounds.hidden_doors.is_empty() && input.live() && view.focus.iter().all(|v| v.is_finite()) {
        for &(supplier, record, mode, area) in &bounds.hidden_doors {
            let Some(key) = crate::stash_pick::ObjectKey::from_supplier_key(supplier) else { continue };
            if objects.contains_key(&key) || pointer.hidden_doors.get(&key) != Some(&(record, mode))
                || bounds.hidden_doors.iter().filter(|row| row.0 == supplier).count() != 1
            {
                continue;
            }
            // The producer can have advanced since this frame was staged.
            #[cfg(feature = "world")]
            if let Some(source) = &input.0 && source.mode(supplier).map(|m| m.0) != Some(mode) {
                continue;
            }
            if let Some(rect) = visible_door_rect(area, size) {
                objects.insert(key, crate::stash_pick::DrawnObject::Screen(rect));
            }
        }
    }
    let picks = world_picks_with_roots(pointer, &view, DrawnWorld { units: &units, objects: &objects }, &bounds.object_roots).map(Arc::new);
    stash_pick_log(pointer, &objects, &view, picks.as_deref());
    picks
}

/// With `D2R_STASH_PICK_LOG=1`, every 2 s while a stash is offered,
/// one line with the offered stash keys, their drawn box in this frame (none: no hover, no click) and the pick box.
fn stash_pick_log(pointer: &PointerSnapshot, drawn: &crate::stash_pick::ObjectDrawnBounds, view: &GameplayView, picks: Option<&WorldPicks>) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    if !*ON.get_or_init(|| std::env::var("D2R_STASH_PICK_LOG").is_ok_and(|v| v.trim() == "1")) {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    if now.saturating_sub(LAST.load(Ordering::Relaxed)) < 2000 {
        return;
    }
    for o in &pointer.objects {
        let rect = drawn.get(&o.key).and_then(|b| b.screen_rect(view));
        let pick = picks.and_then(|p| p.objects.iter().find(|c| c.key == o.key)).map(|c| c.rect);
        let at = view.project(o.subtile, 0.);
        eprintln!("stashpick offered {:?} at subtile {:?} (screen {at:?}): drawn box {rect:?}, pick box {pick:?}, {} drawn object boxes", o.key, o.subtile, drawn.len());
        LAST.store(now, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    //! AUTHORED fixtures: supplier keys in the engine's `server_key` layout, screen boxes standing in for one
    //! frame's drawn bounds, and a pointer snapshot with one selectable unit.
    use super::*;
    use crate::stash_pick::{ObjectKey, PickableObject};
    use d2r_ui::monster_target::iso_depth;
    use crate::world_pointer::{operate_target, PointerUnit};
    use d2_gs::d2gs::Position;

    const KEY: ActorKey = ActorKey { id: ServerUnitId(0x1122_3344), spawn: 7 };

    #[test]
    fn only_potentially_visible_box_is_refined() {
        let (large, own) = ([100., 100., 200., 200.], [150., 150., 50., 50.]);
        let asked = std::cell::RefCell::new(vec![]);
        let run = |cursor: [f32; 2], classic: u64, all: bool, answer: Option<Option<[f32; 4]>>| {
            asked.borrow_mut().clear();
            let mut objects = vec![(1, large), (2, large), (3, [900., 0., 10., 10.])];
            exact_objects(&mut objects, |k| k != 2, |k| k == classic, &[cursor], all, |k| {
                asked.borrow_mut().push(k);
                answer
            });
            (objects, asked.borrow().clone())
        };
        let same = vec![(1, large), (2, large), (3, [900., 0., 10., 10.])];
        assert_eq!(run([5., 5.], 0, false, Some(Some(own))), (same.clone(), vec![]), "pointer elsewhere");
        assert_eq!(run([110., 110.], 0, false, Some(Some(own))), (vec![(1, own), same[1], same[2]], vec![1]));
        assert_eq!(run([110., 110.], 0, false, None), (same.clone(), vec![1]), "already exact");
        assert_eq!(run([110., 110.], 0, false, Some(None)), (same[1..].to_vec(), vec![1]), "off-screen");
        assert_eq!(run([5., 5.], 3, false, None).1, vec![3]);
        assert_eq!(run([5., 5.], 0, true, None).1, vec![1, 3]);
    }

    #[test]
    fn supplier_keys_round_trip_and_refuse_foreign_ranges() {
        assert_eq!(actor_of_supplier((7u64 << 32) | 0x1122_3344), Some(KEY));
        assert_eq!(actor_of_supplier(1 << 62), None, "the renderer's external bit");
        assert_eq!(actor_of_supplier((1u64 << 30) << 32), None, "spawn 2^30");
        let drawn = drawn_units(&[((7u64 << 32) | 0x1122_3344, [10., 20., 30., 40.]), (5, [0., 0., 0., 10.]), (6, [f32::NAN, 0., 1., 1.])]);
        assert_eq!(drawn.len(), 1);
        assert_eq!(drawn[&KEY], Rect::new(10., 20., 30., 40.));
    }

    #[test]
    fn scaled_window_maps_the_cursor_into_the_drawn_frame() {
        // AUTHORED: a world opened at 1280 x 720, the window later resized to 1920 x 1080 (swap stretched).
        let (frame, client) = ([1280, 720], [1920, 1080]);
        assert_eq!(frame_cursor([960., 540.], client, frame), [640., 360.]);
        assert_eq!(frame_cursor([1919., 0.], client, frame)[0], 1919. * 1280. / 1920.);
        // Same size, a minimized window, a cursor that left: unchanged / still outside.
        assert_eq!(frame_cursor([5., 6.], frame, frame), [5., 6.]);
        assert_eq!(frame_cursor([5., 6.], [0, 0], frame), [5., 6.]);
        assert!(frame_cursor([-1., -1.], client, frame).iter().all(|&v| v < 0.));
        // A unit drawn at frame pixels (600, 300, 80, 120) is hit by the window pixel that shows it, not by the same
        // numbers in window pixels.
        let unit = PointerUnit { key: KEY, depth: 1., hoverable: true,  corpse: false, allied_pet: false, owned_pet_assignment: None, pet: false, interact: true, title: None };
        let pointer = PointerSnapshot { player: Some(Position { x: 5000, y: 5100 }), units: vec![unit], objects: Vec::new(), ..Default::default() };
        let bounds = FrameBounds { units: vec![((7u64 << 32) | 0x1122_3344, [600., 300., 80., 120.])], objects: Vec::new(), object_roots: Vec::new(), stash_root: None, items: Vec::new(), players: Vec::new(), ..Default::default() };
        let picks = frame_picks(Some(&pointer), Some(&bounds), [1280., 720.]).unwrap();
        let hit = |window: [f32; 2]| crate::stash_pick::pick_world(picks.monsters.iter().copied(), picks.objects.iter().copied(), frame_cursor(window, client, frame));
        assert_eq!(hit([960., 540.]), Some(crate::stash_pick::WorldPick::Monster(KEY)), "window (960, 540) = frame (640, 360)");
        assert_eq!(hit([640., 360.]), None, "frame (426.7, 240): outside the box");
    }

    /// AUTHORED host pair of the stash (record 267 and the installed definition path, as grassref's fixture).
    fn stash(key: ObjectKey) -> UnitCommand {
        UnitCommand::Object((key.supplier_key().unwrap(), Some((267, "data/hd/objects/chests/bank.json".to_owned(), [10000., 10200.]))))
    }
    fn removal(key: ObjectKey) -> UnitCommand {
        UnitCommand::Object((key.supplier_key().unwrap(), None))
    }

    #[test]
    fn one_inbox_keeps_object_order_across_resets_and_unit_removals() {
        let key = |generation: u32| ObjectKey { guid: 9, generation };
        let (k1, k2, k3, k4) = (key(1), key(2), key(3), key(4));
        let sup = |k: ObjectKey| k.supplier_key().unwrap();
        let identity = crate::world_feed::WorldIdentity { act: 1, area: 40, seed: 3 };
        let (play, window) = { let i = crate::world_feed::CommandInbox::default(); (i.clone(), i) };
        let mut supply = ObjectSupply::default();
        // A unit removal and the first stash spawn of one publish: each to its own store, in order.
        play.append(vec![UnitCommand::Despawn(KEY), stash(k1)]);
        let (units, objects) = supply.split(window.drain());
        assert_eq!(units, [UnitCommand::Despawn(KEY)]);
        assert_eq!(objects.iter().map(|(k, o)| (*k, o.is_some())).collect::<Vec<_>>(), [(sup(k1), true)]);
        // A repeated 0x51 / reused GUID: the old key's removal, then the new key.
        play.append(vec![removal(k1), stash(k2)]);
        let (_, objects) = supply.split(window.drain());
        assert_eq!(objects.iter().map(|(k, o)| (*k, o.is_some())).collect::<Vec<_>>(), [(sup(k1), false), (sup(k2), true)]);
        // A spawn the window never took, then an act load: the inbox trims at the Reset; the host still loses k2 (the
        // window's reset), the removals of keys it never got are not passed on, the next act's stash follows.
        play.append(vec![removal(k2), stash(k3)]);
        play.append(vec![UnitCommand::Reset(Some(identity)), removal(k2), removal(k3), stash(k4)]);
        let (units, objects) = supply.split(window.drain());
        assert_eq!(units, [UnitCommand::Reset(Some(identity))]);
        assert_eq!(objects.iter().map(|(k, o)| (*k, o.is_some())).collect::<Vec<_>>(), [(sup(k2), false), (sup(k4), true)]);
        assert_eq!(supply.held(), 1);
        // Leaving the game: the last stash goes with the Reset.
        play.append(vec![UnitCommand::Reset(None)]);
        let (_, objects) = supply.split(window.drain());
        assert_eq!(objects, [(sup(k4), None)]);
        assert_eq!(supply.held(), 0);
    }

    #[test]
    fn stash_despawn_and_reused_id_in_the_click_path() {
        // AUTHORED: player and stash at subtile (5000, 5100), a box around the screen focus, one press point in it.
        let (k1, k2) = (ObjectKey { guid: 9, generation: 1 }, ObjectKey { guid: 9, generation: 2 });
        let place = [5000., 5100.];
        let offered = |k: ObjectKey| PointerSnapshot { player: Some(Position { x: 5000, y: 5100 }), units: Vec::new(), objects: vec![PickableObject { key: k, subtile: place, depth: iso_depth(place) }], ..Default::default() };
        let rect = [900., 420., 120., 120.];
        let cursor = [960., 500.];
        let mut supply = ObjectSupply::default();
        let press = |supply: &ObjectSupply, pointer: &PointerSnapshot, reported: Vec<(u64, [f32; 4])>| {
            let bounds = FrameBounds { units: Vec::new(), objects: supply.drawn(reported), object_roots: Vec::new(), stash_root: None, items: Vec::new(), players: Vec::new(), ..Default::default() };
            frame_picks(Some(pointer), Some(&bounds), [1920., 1080.]).and_then(|p| operate_target(&p, cursor))
        };
        let box_of = |k: ObjectKey| (k.supplier_key().unwrap(), rect);
        supply.split(vec![stash(k1)]);
        assert_eq!(press(&supply, &offered(k1), vec![box_of(k1)]), Some(k1));
        // Reused GUID (removal of k1, then k2) in one drain.
        supply.split(vec![removal(k1), stash(k2)]);
        // The published snapshot can lag the inbox by a frame: k1 is still offered, but the host no longer holds it,
        // so even a box still reported for k1 is no candidate, and k2's box is not offered: nothing is pressed.
        assert_eq!(press(&supply, &offered(k1), vec![box_of(k1)]), None, "stale key");
        assert_eq!(press(&supply, &offered(k1), vec![box_of(k2)]), None, "new box, old snapshot");
        // The snapshot catches up: the press names k2, never k1.
        assert_eq!(press(&supply, &offered(k2), vec![box_of(k1), box_of(k2)]), Some(k2));
        // Despawn (0x0A) without reuse: no box survives, nothing is pressed.
        supply.split(vec![removal(k2)]);
        assert_eq!(press(&supply, &offered(k2), vec![box_of(k2)]), None, "despawned");
    }

    #[test]
    fn hidden_door_requires_one_matching_visible_projection_and_yields_to_a_real_draw() {
        let key = ObjectKey { guid: 9, generation: crate::door_pick::GENERATION_BASE + 1 };
        let supplier = key.supplier_key().unwrap();
        let subtile = [5000., 5100.];
        let pointer = PointerSnapshot {
            player: Some(Position { x: 5000, y: 5100 }),
            objects: vec![PickableObject { key, subtile, depth: iso_depth(subtile) }],
            hidden_doors: [(key, (16, 2))].into(),
            ..Default::default()
        };
        let size = [1920., 1080.];
        let picks = |bounds: &FrameBounds| frame_picks_at(Some(&pointer), Some(bounds), size, Some([5007., 5093.])).unwrap();
        let rect = [940., 320., 120., 200.];
        let row = (supplier, 16, 2, rect);
        let mut frame = FrameBounds::default();
        assert!(picks(&frame).objects.is_empty(), "no report for a rejected or streaming owner");
        for invalid in [
            (supplier, 24, 2, rect), (supplier, 16, 5, rect), (supplier, 16, 0, rect),
            (supplier + (1 << 32), 16, 2, rect), (9, 16, 2, rect), (supplier | (1 << 62), 16, 2, rect),
            (supplier, 16, 2, [f32::NAN, 1., 1., 1.]), (supplier, 16, 2, [1., 1., f32::INFINITY, 1.]),
            (supplier, 16, 2, [1., 1., 0., 5.]), (supplier, 16, 2, [1., 1., 5., -1.]),
            (supplier, 16, 2, [-100., 40., 100., 10.]), (supplier, 16, 2, [10., 1080., 20., 10.]),
        ] {
            frame.hidden_doors = vec![invalid];
            assert!(picks(&frame).objects.is_empty(), "{invalid:?}");
        }
        frame.hidden_doors = vec![row, row];
        assert!(picks(&frame).objects.is_empty(), "ambiguous owner");
        frame.hidden_doors = vec![row];
        let cursor = frame_cursor([500., 200.], [960, 540], [1920, 1080]);
        assert_eq!(operate_target(&picks(&frame), cursor), Some(key), "panel shift already in host pixels");
        let mut occluded = (*picks(&frame)).clone();
        occluded.monsters.push(d2r_ui::monster_target::PickCandidate {
            key: KEY, rect: Rect::new(970., 350., 90., 100.), depth: iso_depth(subtile) + 1., selectable: true,
        });
        assert_eq!(operate_target(&occluded, cursor), None, "nearer monster wins");
        assert!(frame.objects.is_empty() && frame.object_roots.is_empty());
        frame.hidden_doors[0].3 = [-30., 10., 90., 100.];
        assert_eq!(picks(&frame).objects[0].rect, Rect::new(0., 10., 60., 100.));
        assert_eq!(operate_target(&picks(&frame), cursor), None, "no retained screen pixels");
        frame.hidden_doors = vec![row];
        frame.objects.push((supplier, [1100., 340., 40., 100.]));
        assert_eq!(operate_target(&picks(&frame), cursor), None, "never union a real box with neutral geometry");
        assert_eq!(operate_target(&picks(&frame), [1110., 390.]), Some(key));
        let mut supply = ObjectSupply::default();
        assert!(supply.hidden_doors(vec![row]).is_empty());
        supply.split(vec![UnitCommand::Object((supplier, Some((16, "door.json".into(), [1., 2.]))))]);
        assert_eq!(supply.hidden_doors(vec![row]), [row]);
        supply.split(vec![UnitCommand::Reset(None)]);
        assert!(supply.hidden_doors(vec![row]).is_empty());
    }

    #[test]
    fn picks_need_a_drawn_frame_and_a_placed_player() {
        let unit = PointerUnit { key: KEY, depth: 1., hoverable: true,  corpse: false, allied_pet: false, owned_pet_assignment: None, pet: false, interact: true, title: None };
        let pointer = PointerSnapshot { player: Some(Position { x: 5000, y: 5100 }), units: vec![unit], objects: Vec::new(), ..Default::default() };
        let bounds = FrameBounds { units: vec![((7u64 << 32) | 0x1122_3344, [100., 100., 50., 80.])], objects: Vec::new(), object_roots: Vec::new(), stash_root: None, items: Vec::new(), players: Vec::new(), ..Default::default() };
        let picks = frame_picks(Some(&pointer), Some(&bounds), [1920., 1080.]).unwrap();
        assert_eq!(picks.monsters.len(), 1);
        assert_eq!(picks.monsters[0].rect, Rect::new(100., 100., 50., 80.));
        assert!(picks.objects.is_empty());
        // No frame drawn, no snapshot, no player: nothing to pick.
        assert_eq!(frame_picks(Some(&pointer), None, [1920., 1080.]), None);
        assert_eq!(frame_picks(None, Some(&bounds), [1920., 1080.]), None);
        let unplaced = PointerSnapshot { player: None, ..pointer.clone() };
        assert_eq!(frame_picks(Some(&unplaced), Some(&bounds), [1920., 1080.]), None);
        // A drawn unit the snapshot does not offer is no candidate.
        let other = FrameBounds { units: vec![((8u64 << 32) | 0x1122_3344, [100., 100., 50., 80.])], objects: Vec::new(), object_roots: Vec::new(), stash_root: None, items: Vec::new(), players: Vec::new(), ..Default::default() };
        assert!(frame_picks(Some(&pointer), Some(&other), [1920., 1080.]).unwrap().monsters.is_empty());
    }
}
