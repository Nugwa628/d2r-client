//! world_host (presentation-client, monster step 6; feature `world`): the engine world frame under the HUD.
//!
//! The window drives one `d2r_render::world_frame::WorldFrameHost` (monster owns the engine side):
//! 1. **Open** ([`App::attach_world`]), once the snapshot carries the server's world (`Snapshot::world_identity`, the
//!    `0x03` act load), the player's confirmed placement and level, and the confirmed difficulty. The request
//!    is [`open_request`]; the constructor is
//!    [`open_host`]: `WorldScene::open` plus `install_monsters` with the engine's approved kinds (monster's
//!    body). The open is the viewer's whole start (tens of seconds). It runs on its own thread (clientload,
//!    `WorldSlot::Opening`): the window keeps its own device, pumps its events and draws the HUD over the cleared
//!    frame until the thread ends (`D2R_CLIENT_OPEN_THREAD=0`: the earlier blocking open after one `Due` frame).
//!    A refused open is logged and not retried for the same world.
//! 2. **Device.** The client's own surface and device are dropped first (one swap chain per window), then the window
//!    is rebuilt on the host's device ([`Gfx::with_world`]): the surface from the host's instance, configured from
//!    `display_hdr::host_present(caps, None, host.presentation(), extent)` (plus `COPY_DST` for the copy route,
//!    perf H5), and the ui renderer on the host's device. The world and the UI share one device and one queue.
//! 3. **Each redraw** ([`Gfx::world_frame`]), before the UI logic, continuously while the world is open (the next
//!    redraw is requested at once, vsync-paced):
//!    - the matching world's inbox batch is drained once and split in order (`world_view::ObjectSupply`): unit commands into
//!      [`feed_units`], server objects into the host's `object_command` (grassref `ServerObjectHost`);
//!    - `set_focus` from the server player's HD ground position (`world_feed::ground_hd` of the published position);
//!    - `frame(present)` every redraw: the present callback records the finished scene texture into the swap image by
//!      the plan's route when the sizes match (perf H5, `display_capture::FramePresenter`: a copy for the same
//!      format, a BGRA store-order draw, or the exposure draw of a linear frame on an SDR swap); the host submits its
//!      encoder before `frame` returns;
//!    - residency is measured by that frame (monster hook 2): while `!resident()` the frame is not used, the UI
//!      clears over the copy (the original load screen art is UNRESOLVED);
//!    - then `external_bounds()` and `object_bounds()` of that frame become the window's pick candidates
//!      (`super::super::world_view`), used only for this frame's press and hover;
//!    - the UI is recorded into the window's own encoder with `LoadOp::Load` over the copied world, submitted after
//!      the host's, then the window presents.
//!
//! # Units and server objects: one inbox, one actor set per session
//!
//! Play creates one `world_feed::CommandInbox` when the client is built with `world` and gives one handle to its
//! single `world_pointer::PointerProducer` (whose `WorldFeed` holds the session's only `ActorSync`, and whose stash
//! binding issues the object keys) and one to the window (`Config::world_units`). Each publish appends the unit
//! commands, then the stash object's host pairs (`world_feed::UnitCommand::Object`), in one append. The window drains
//! it once per frame while a world is open:
//! - unit commands go to [`feed_units`] (monster: `WorldFrameHost::feed_units` through
//!   `world_feed::host_commands`);
//! - object pairs go unchanged to `ServerObjectHost::object_command` (grassref; `WorldScene` implements
//!   it), right after the units and before the focus, so a removal never waits on a loading or unplaced frame;
//! - order: the inbox drops what the window has not taken when an act load's `Reset` arrives
//!   (`CommandInbox::append`); the host has no object reset, so at each `Reset` the window removes every object key
//!   it gave the host (`world_view::ObjectSupply::split`). A removal of a key the host never got is not passed on;
//! - a despawned or reused stash GUID is the old key's removal, then a new key; the frame's object boxes are kept
//!   only for keys the host holds (`ObjectSupply::drawn`), so a stale key never becomes a candidate.
//!
//! Before the open the commands stay queued; after a refused open they are dropped.
//!
//! # Level changes (monster HOOK, level lifecycle)
//!
//! When the server confirms another world (`0x03` act load: a new `WorldIdentity`) while one is open, [`App::attach_world`]
//! builds the next request with [`open_request`] at the open extent and asks `world_frame::level_change`:
//! - `Same` (same open inputs): the world stays;
//! - `Refused` (root, extent or backend changed, or no world opens the request): logged once, the world stays;
//! - `Reopen` ([`App::reopen_world`]): the window's surface, renderer and device handles and the present plan's
//!   resources go first, then `WorldFrameHost::close_world` (monster: drain, producers stopped, scene with its
//!   held units, server objects and ground items dropped, process plan forgotten), then the window is rebuilt on its
//!   own device (`Gfx::new`) in the loading state (`WorldSlot::Due`), and the ordinary open runs at the next redraw
//!   with the act seed, the confirmed player level, difficulty and the process extent.
//!
//! The producer can queue the new world's `Reset` and assignments before the new snapshot reaches the window.
//! `CommandInbox::drain_for_world` preserves that batch for the matching host. The new host starts with a fresh
//! unit store and `ObjectSupply`. `FrameBounds` require the host to match the snapshot and its frame to be shown.
//! A level d2r-map does not generate is refused by the open (`Failed`, logged), with no geometry inferred.
//!
//! # Not here (owners)
//!
//! - **Unit drawing.** Facing comes only from a walk destination; a monster that never walked is held (monster,
//!   `UnitStage::held`, UNRESOLVED).
//! - **Close.** `WorldFrameHost::close_world` (monster) at a level change; at exit the host is dropped with the
//!   window.
//! - **HDR.** No `display_hdr::host_request` is made, so the presentation is always `Sdr` (perf adds the
//!   request before [`open_host`] when the stored HDR setting is wired).
//!
//! # UNRESOLVED
//!
//! - **Resize.** `WorldOpenOptions::extent` is fixed for the process. perf HOOK (H4): the swap chain stays at that
//!   extent (`display_hdr::host_present`). On DX12, DXGI scales it to a resized client area, as in the viewer's live
//!   window. A Vulkan window is fixed. The window maps its cursor into frame pixels (`world_view::frame_cursor`,
//!   stretch scaling), so the UI, the picks and the title stay in one space after a resize. A surface the plan refuses
//!   (no route for the formats, missing copy or render usage) shows the UI only; each frame's present re-checks
//!   format and extent (`FramePresenter::present`: `present_route`, `present_extent_ok`). Still a stretch, not the original's resolution change (UNRESOLVED: live re-extent).
//! - **Level changes.** A reopen is the viewer's whole start again (tens of seconds, loading state); whether the
//!   original client keeps any world state across an act load is UNRESOLVED. A hybrid world has no close (engine).
//! - **Adapter.** The trait gives no adapter, so the surface capabilities come from the host instance's adapter that
//!   is compatible with the surface; it must be the world device's GPU (checked by name and backend, else an error).
//! - **Side-panel pan.** The trait takes none; the world is drawn unpanned (`world_view` note).

use std::path::PathBuf;
use std::sync::Arc;

use d2r_render::display_hdr;

/// PNG frames of the presented world for the cast script.
mod frame_dump;
#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/world_host/_hook_world_host.rs"));
mod next_map_hint;
/// The first reveal of an opened world on a complete frame.
mod reveal;
pub(super) use frame_dump::{ask as ask_frame_dump, dump_pending, finish_ui, record_ui}; // Hover frames with the UI
/// The Bestiary render view on this world's scene.
pub(super) mod bestiary;
#[cfg(test)]
mod terror_deadline;
use d2r_render::ground_actors::{GroundItemInput, GroundWorldHost};
use d2r_render::world_frame::{level_change, LevelChange, WorldFrameHost, WorldOpenOptions};
use d2_gs::{area_state::RoomMessage, d2gs::Position};
use winit::window::Window;

use super::super::world_view::{FrameBounds, ObjectSupply};
use super::super::npc_body_frame as diag;
use d2r_render::map_cows::external_body::{FrameTicket, Readout};
use d2r_render::world_frame::ExternalBodyFrame;
use super::{err, App, Gfx, PresentationError};
use crate::world_feed::{CommandInbox, UnitCommand, WorldIdentity};

/// The client world host opens the generated scene with `WorldScene::open` and its built-in check, then the
/// monster renderer for the engine's human-approved kinds (`APPROVED_KINDS`, the only kind list with an approval)
/// with the engine's draw cap as the ring (`DRAW_UNITS_MAX`). Both are monster proposals; a server class ->
/// kind mapping from the `world_feed` catalog is UNRESOLVED. A failed monster load is logged and the world still opens.
/// The host is held with all of its traits (`GroundWorldHost` = `WorldFrameHost + ServerObjectHost +
/// GroundItemHost`, perf HOOK).
///
/// `prime` (the player's act HD ground position, threaded open only) runs the host's frames on the
/// open thread, with the frame image discarded, until its terrain is resident under that position (or
/// `PRIME_LIMIT`). The pipelines and windows the first frames create are then made on this thread, not in
/// window-thread frames (a first start of a new build on a PC: 6-7 s single frames on the window thread).
/// `D2R_CLIENT_PRIME_ON_OPEN=0`: no priming here, the window's frames prime as before.
fn on_health_error(msg: &str) {
    use d2r_client_core::diag::{self, Category, Level};
    let clean = msg.replace(['\r', '\n'], " ");
    diag::emit_stderr(Category::Gpu, Level::Error, &format!("906HEALTH {clean}"));
    if diag::perf_log::is_enabled() {
        diag::perf_log::write_line(format!(
            "{} +{}ms EVENT 906HEALTH {clean}",
            diag::utc_iso_now(),
            diag::uptime_ms(),
        ));
    }
}

fn install_health_hook() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        d2r_render::world_host::scene::Health::set_hook(on_health_error);
    });
}

const PORTAL_ANOMALY_MAX_SUBTILES: f32 = 25.0;

fn portal_in_visible_frustum(pos: [f32; 2], focus: [f32; 2], vp: &[f32; 16]) -> bool {
    let inv_subtile = 1.0 / d2r_game::units::HD_UNITS_PER_SUBTILE;
    let dx_sub = (pos[0] - focus[0]) * inv_subtile;
    let dz_sub = (pos[1] - focus[1]) * inv_subtile;
    if dx_sub * dx_sub + dz_sub * dz_sub > PORTAL_ANOMALY_MAX_SUBTILES * PORTAL_ANOMALY_MAX_SUBTILES {
        return false;
    }
    let [px, py, pz, pw] = d2r_render::map_viewer::transform([pos[0], 0.0, pos[1], 1.0], vp);
    if ![px, py, pz, pw].into_iter().all(f32::is_finite) || pw <= 0.0 || pz < 0.0 || pz > pw {
        return false;
    }
    let [fx, fy, _, fw] = d2r_render::map_viewer::transform([focus[0], 0.0, focus[1], 1.0], vp);
    if ![fx, fy, fw].into_iter().all(f32::is_finite) || fw <= 0.0 {
        return false;
    }
    let ndc_x = px / pw - fx / fw;
    let ndc_y = py / pw - fy / fw;
    ndc_x.abs() <= 0.95 && ndc_y.abs() <= 0.95
}

fn emit_perf_event(tag: &str, detail: &str) {
    use d2r_client_core::diag;
    if diag::perf_log::is_enabled() {
        let clean = detail.replace(['\r', '\n'], " ");
        diag::perf_log::write_line(format!(
            "{} +{}ms EVENT {tag} {clean}",
            diag::utc_iso_now(),
            diag::uptime_ms(),
        ));
    }
}

#[cfg(d2r_world_host)]
fn open_host(open: WorldOpenOptions, prime: Option<Prime>, inputs: crate::world_pointer::ObjectInput,
    ticket: Option<crate::realm_ui::game_lease::WorldTicket>,
) -> Result<Box<dyn GroundWorldHost + Send>, String> {
    use d2r_render::world_host::client::WorldScene;
    install_health_hook();
    // The confirmed hero's avatar loads beside the scene build
    let class = prime.as_ref().and_then(|p| p.hero).map(|h| h.class);
    // Start loading Held + Items beside Scene::new (~2.6 s earlier than priming)
    // so dress_avatar completes before first resident terrain frame (`D2R_EQUIP_AHEAD=0` off).
    if let Some(c) = class {
        WorldScene::prewarm_equip_ahead(&open.root, c);
    }
    // The confirmed hero's point ranks the seed windows (a waypoint arrival is not the
    // plan's first-level start; `generated::set_arrival`, `D2R_SEED_AT_ARRIVAL=0` off). None clears it.
    d2r_render::world_host::generated::set_arrival(prime.as_ref().map(|p| p.focus));
    let plan = open.clone(); // The plan levels for the kind preload below
    let mut host = match (ticket, inputs.0) {
        (Some(ticket), _) => ticket.open(open, class)?,
        (None, Some(source)) => WorldScene::open_with_object_inputs(open, class, source)?,
        (None, None) => WorldScene::open_with_avatar(open, class)?,
    };
    // The approved kinds are no longer loaded before the first world frame (8.7 s of the measured
    // start in the Rogue Encampment, which has no monsters). The renderer is installed without kinds and loads every
    // kind the server's units name through its on-demand path (worker threads, `poll_on_demand` each frame).
    // `D2R_CLIENT_MONSTERS_UPFRONT=1`: every approved kind before the first frame, as before.
    let upfront = std::env::var("D2R_CLIENT_MONSTERS_UPFRONT").is_ok_and(|v| v == "1");
    let kinds: Vec<d2r_render::world_frame::WorldKind> = d2r_render::map_monsters::APPROVED_KINDS
        .iter()
        .filter(|_| upfront)
        .map(|a| d2r_render::world_frame::WorldKind { monstats: a.monstats.into(), hd_token: a.hd_dir.into() })
        .collect();
    match host.install_monsters(&kinds, d2r_render::map_monsters::DRAW_UNITS_MAX as u32) {
        Ok(m) => {
            eprintln!("world monsters loaded {:?}, withheld {:?}, without human approval {:?}", m.loaded, m.withheld, m.unapproved);
            if !m.withheld.is_empty() {
                let msg = format!("monsters withheld: {:?}", m.withheld);
                d2r_client_core::diag::record(d2r_client_core::diag::Category::Gpu, d2r_client_core::diag::Level::Warn, &msg);
                emit_perf_event("monsters_withheld", &msg);
            }
        }
        Err(e) => eprintln!("world monsters not loaded: {e}"),
    }
    // The monster kinds near the hero load off the frame thread, so the units the server announces are drawn from
    // their first frame. Set `D2R_CLIENT_KIND_PRELOAD=0` to disable preloading.
    let preload = std::env::var("D2R_CLIENT_KIND_PRELOAD").map_or(true, |v| v.trim() != "0");
    crate::world_feed::supply_plan_kinds(&mut host, &plan, preload);
    if let Some(prime) = prime {
        if let (Some(hero), Some((owner, _)), Some(worn)) = (prime.hero, prime.owner, &prime.worn)
            && hero.player == owner
        {
            host.prewarm_local_worn(hero.class, worn);
        }
        prime_world(&mut host, prime);
    }
    // A stage recording runs the world on a fixed 1/fps frame time; None otherwise.
    if let Some(dt) = crate::offline_stage::fixed_dt() {
        host.set_fixed_dt(Some(dt));
    }
    Ok(Box::new(host))
}

/// Upper bound of the open-thread priming (`open_host`); the window's frames continue it after that.
const PRIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// What the window's frames give the host (`Gfx::world_frame`): the confirmed player's act HD ground position and the
/// local hero of this world.
pub(super) struct Prime {
    focus: [f32; 2],
    hero: Option<d2r_render::world_frame::LocalHero>,
    owner: Option<(u32, u64)>,
    worn: Option<Vec<(String, String)>>,
}

fn prime_world(host: &mut dyn WorldFrameHost, prime: Prime) {
    let started = std::time::Instant::now();
    host.set_focus(prime.focus);
    host.set_assigned_local_hero(prime.hero, prime.owner);
    let mut frames = 0u32;
    let mut slowest = std::time::Duration::ZERO;
    while !host.resident() && started.elapsed() < PRIME_LIMIT {
        let t = std::time::Instant::now();
        if let Err(e) = host.frame(&mut |_: &wgpu::Device, _: &wgpu::Queue, _: &mut wgpu::CommandEncoder, _: &wgpu::Texture| {}) {
            eprintln!("d2r-client world: priming frame {frames} failed: {e}; the window's frames continue");
            return;
        }
        slowest = slowest.max(t.elapsed());
        frames += 1;
    }
    eprintln!("d2r-client world: primed on the open thread: {frames} frames in {:.1} s (slowest {:.0} ms), resident {}",
        started.elapsed().as_secs_f64(), slowest.as_secs_f64() * 1e3, host.resident());
}

/// The engine's local hero of a confirmed hero (`Gfx::world_frame`, open-thread priming).
fn local_hero(hero: crate::connected_movement::ConfirmedHero) -> d2r_render::world_frame::LocalHero {
    let Position { x, y } = hero.position;
    d2r_render::world_frame::LocalHero { player: hero.player, class: hero.class, ground_hd: crate::world_feed::ground_hd([f32::from(x), f32::from(y)]) }
}

// Item effects arrive before this frame's peer list and predicted hero are published.
// Local carries only an id, so preserve the assignment observed at drain as well.
fn current_item_caster(
    caster: d2r_render::world_frame::unit_overlay::StagedOverlayOwner,
    staged: Option<crate::world::SkillOwner>,
    drawn: Option<u32>,
    assigned: Option<crate::world::SkillOwner>,
    peers: &[d2r_render::world_frame::OtherPlayer],
) -> bool {
    use d2r_render::world_frame::unit_overlay::StagedOverlayOwner;
    match caster {
        StagedOverlayOwner::Local(id) => drawn == Some(id) && staged == assigned
            && assigned.and_then(|owner| owner.generation_for(id)).is_some_and(|generation| generation != 0),
        StagedOverlayOwner::Other { id, generation } => generation != 0 && peers.iter()
            .any(|peer| peer.id == id && peer.generation == generation && peer.corpse_of.is_none()),
        StagedOverlayOwner::Monster { .. } => false,
    }
}

fn prime_on_open() -> bool {
    std::env::var("D2R_CLIENT_PRIME_ON_OPEN").map_or(true, |v| v != "0")
}

/// `WorldScene` exists only on Windows (`cfg(all(windows, feature = "map-viewer"))`).
#[cfg(not(d2r_world_host))]
fn open_host(open: WorldOpenOptions, _: Option<Prime>, _: crate::world_pointer::ObjectInput) -> Result<Box<dyn GroundWorldHost + Send>, String> {
    Err(format!("no engine world host on this platform (level {} seed {:#x})", open.level, open.seed))
}

/// Explicit `D2R_CLIENT_WORLD_EXTENT=WxH` override (benchmark/measurement knob).
fn explicit_world_extent() -> Option<[u32; 2]> {
    let v = std::env::var("D2R_CLIENT_WORLD_EXTENT").ok()?;
    let (w, h) = v.split_once(['x', 'X'])?;
    let e = [w.trim().parse().ok()?, h.trim().parse().ok()?];
    (e[0] > 0 && e[1] > 0).then_some(e)
}

/// True when an explicit extent override or fixed-dt offline stage locks the swap chain to the packet extent.
fn fixed_extent_override() -> bool {
    explicit_world_extent().is_some() || crate::offline_stage::fixed_dt().is_some()
}

/// The output extent the process's first open fixed (`WorldScene::process_extent`);
/// a reopen asks for it, also after a window resize. `None` before the first open: the window size is asked.
#[cfg_attr(not(test), allow(dead_code))]
fn world_extent() -> Option<[u32; 2]> {
    if process_extent().is_some() {
        return None;
    }
    explicit_world_extent()
}

#[cfg(d2r_world_host)]
fn process_extent() -> Option<[u32; 2]> {
    d2r_render::world_host::client::WorldScene::process_extent()
}

#[cfg(not(d2r_world_host))]
fn process_extent() -> Option<[u32; 2]> {
    None
}

/// Feed the session's unit commands into the engine once per frame before `set_focus` and `frame`.
/// One `world_pointer::PointerProducer` fills one `CommandInbox`, so there is one `ActorSync` per session.
/// Server objects are handled separately. Log refusals once.
fn feed_units<'a>(
    world: &mut WorldView, commands: Vec<UnitCommand>, redraw: Option<&'a diag::Redraw<'a>>,
) -> Option<diag::FrameMovement<'a>> {
    if commands.is_empty() {
        return None;
    }
    crate::world_feed::host_enchants(&commands); // Server umods -> enchant visuals
    let pending = redraw.map(|r| diag::PendingFeed::capture(r, &commands));
    use d2r_render::world_frame::RevealedMissile;
    let centre_hd = |subtile: [i32; 2]| {
        subtile.map(|cell| (cell as f32 + 0.5) * d2r_game::units::HD_UNITS_PER_SUBTILE)
    };
    let now = std::time::Instant::now();
    for command in &commands {
        match command {
            UnitCommand::Reset(_) | UnitCommand::RevealedMissile(None) => world.host.revealed_missile(None),
            UnitCommand::RevealedMissile(Some(wall)) => world.host.revealed_missile(Some(RevealedMissile {
                missile: wall.missile,
                owner: wall.owner,
                ground_xz: centre_hd(wall.subtile),
                first_point_xz: wall.first_point.map(centre_hd),
                received: wall.received,
                expires: wall.expires,
            })),
            UnitCommand::Update(u) if u.mode == 0 || u.mode == 12 => {
                // Remember dying/dead monster positions as fresh drop-arc origins.
                let hd = crate::world_feed::ground_hd(u.subtile);
                world.record_drop_source(hd, now);
                // Only the dying mode is a fresh drop source; a corpse that
                // enters the AOI already dead (mode 12) must not make the loot around it fall again.
                if u.mode == 0 {
                    world.record_fresh_source(hd, now);
                }
            }
            _ => {}
        }
    }
    let fed = world.host.feed_units(crate::world_feed::host_commands(commands));
    if !fed.refused.is_empty() && !world.feed_logged {
        eprintln!("d2r-client world: unit commands refused (logged once): {:?}", fed.refused);
        world.feed_logged = true;
    }
    pending.map(|feed| feed.accepted(&fed))
}

/// Each pair unchanged, oldest first, to the host's object input.
fn feed_objects(world: &mut WorldView, objects: Vec<crate::stash_pick::HostObjectCommand>) {
    for (key, object) in objects {
        if let Some((_, _, ground)) = &object {
            world.object_positions.insert(key, *ground);
        } else {
            world.object_positions.remove(&key);
            world.object_modes.remove(&key);
        }
        world.host.object_command(key, object.as_ref().map(|(record, path, ground)| (*record, path.as_str(), *ground)));
    }
}

/// Detect server objects transitioning to Operating (1) or Opened (2) so newly spawned
/// chest/barrel/rack drops arc outward from the container position.
fn record_opened_objects(world: &mut WorldView, source: &crate::world_pointer::ObjectInput) {
    let Some(inputs) = source.0.as_ref() else { return };
    let now = std::time::Instant::now();
    for (key, mode, rev) in inputs.mode_snapshot() {
        let prev = world.object_modes.insert(key, (mode, rev));
        if matches!(mode, 1 | 2)
            && prev.is_some_and(|(pm, pr)| pm != mode || pr != rev)
            && let Some(&pos) = world.object_positions.get(&key)
        {
            world.record_drop_source(pos, now);
            world.record_fresh_source(pos, now);
        }
    }
}

/// Supply the snapshot's confirmed ground items as one complete list
/// by `GroundKey::supplier_key`, once per frame (the renderer diffs it: a missing key is removed, a reused id is a new
/// key). An item without a code or a key is not supplied, so it stays absent. Position: `world_feed::ground_hd` of the
/// server subtile, as units and objects. `table`: the catalog's item table (`GroundItemView::table`; `None` = the
/// installed entity decides). `GroundItemView::fresh_drop` reflects 0x9C `AddToGround` / `DropToGround`, and
/// `GroundItemView::arrival` tracks `LiveItems::ground_arrival`. The renderer
/// turns their edges into the drop clip (`ground_actors::drop_start`: a new, newly fresh, moved fresh or
/// re-dropped fresh item (a new arrival, the same subtile included) plays it from the start, a persisting flag and
/// arrival keep it, an at-rest item is settled).
fn feed_ground_items(world: &mut WorldView, items: Option<&[crate::ground_pick::GroundItemView]>, _focus: Option<[f32; 2]>) {
    let now = std::time::Instant::now();
    world.recent_drop_sources.retain(|&(_, t)| now.saturating_duration_since(t) <= std::time::Duration::from_secs(2));
    world.fresh_sources.retain(|&(_, t)| now.saturating_duration_since(t) <= std::time::Duration::from_secs(2));
    let items = items.unwrap_or_default();
    // Drops and items entering view both arrive as `AddToGround` plus `OnGround`. Treat an arrival as fresh
    // when a monster died or a container opened nearby within two seconds. Recheck for
    // [`SERVER_DROP_DECIDE_MS`] in case the source packet trails the item.
    let latch_on = server_drop_latch_on();
    if latch_on {
        world.server_drops.retain(|k, _| items.iter().any(|it| it.key.supplier_key() == Some(*k)));
    }
    let mut fresh_of = Vec::with_capacity(items.len());
    for it in items {
        let mut dropped = it.fresh_drop();
        if latch_on
            && !dropped
            && it.action == d2_items::items::ItemAction::AddToGround
            && it.mode == Some(d2_items::items::ItemMode::OnGround)
            && let Some(key) = it.key.supplier_key()
        {
            let ground_hd = crate::world_feed::ground_hd([f32::from(it.subtile[0]), f32::from(it.subtile[1])]);
            let near = world.fresh_source_near(ground_hd);
            let entry = world.server_drops.entry(key).or_insert((it.arrival, now, false));
            if entry.0 != it.arrival {
                *entry = (it.arrival, now, false);
            }
            if !entry.2 && near && now.saturating_duration_since(entry.1) <= std::time::Duration::from_millis(SERVER_DROP_DECIDE_MS) {
                entry.2 = true;
                eprintln!("ground server drop {key:#x} at {:?}: AddToGround + OnGround beside a fresh drop source, drop clip", it.subtile);
                // The drop sound follows the same verdict (item_sounds `server_item_live` holds these back).
                crate::item_sounds::publish_fresh_server_drop(it.key.id);
            }
            dropped = entry.2;
        }
        fresh_of.push(dropped);
    }
    let list: Vec<(u64, GroundItemInput<'_>)> = items
        .iter()
        .zip(fresh_of)
        .filter_map(|(it, dropped)| {
            let key = it.key.supplier_key()?;
            let code = it.code.as_deref()?;
            let ground_hd = crate::world_feed::ground_hd([f32::from(it.subtile[0]), f32::from(it.subtile[1])]);
            // A decoded gold amount picks the pile size asset.
            let gold = match it.amount { crate::ground_pick::GroundAmount::Gold(a) => Some(a), _ => None };
            // Fulminating Potion throwing-arc drop:
            // only attach a container/corpse launch origin for fresh `AddToGround` drops; player `DropToGround`
            // plays D2R's authentic in-place `dropped_items_*_flip_ne` clip at `ground_hd` instead of a wide
            // horizontal throwing arc from `focus`. Rollback: `D2R_DROP_FROM_PLAYER_ARC=1`.
            let origin_hd = if dropped {
                match it.action {
                    // A held drop or a full-bag re-drop (`LiveItems::replay_drop`) falls in place.
                    d2_items::items::ItemAction::AddToGround if !it.held_drop => world.nearest_drop_source(ground_hd),
                    d2_items::items::ItemAction::DropToGround
                        if std::env::var_os("D2R_DROP_FROM_PLAYER_ARC").is_some_and(|v| v == "1") =>
                    {
                        _focus
                    }
                    _ => None,
                }
            } else {
                None
            };
            Some((key, GroundItemInput { code, table: it.table, ground_hd, dropped, arrival: it.arrival, gold, origin_hd }))
        })
        .collect();
    world.host.ground_item_actors(&list);
}

fn world_root() -> PathBuf {
    std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

type RoomRect = (u16, [i32; 4]);

fn camp_or_moor(level: u16) -> bool {
    matches!(level, 1 | 2)
}

/// Packet origins and stock rectangles are in act tiles. Player placement is in act subtiles.
fn confirmed_act1_room(player: Position, revealed: &[RoomMessage], rooms: &[RoomRect]) -> Option<RoomRect> {
    const SUBTILES_PER_TILE: i32 = 5;
    let [tx, ty] = [player.x, player.y].map(|p| i32::from(p) / SUBTILES_PER_TILE);
    let mut matches = rooms.iter().copied().filter(|&(level, [x, y, w, h])| {
        (x..x + w).contains(&tx) && (y..y + h).contains(&ty)
            && revealed.iter().any(|r| r.added && u16::from(r.level) == level
                && [i32::from(r.tile_x), i32::from(r.tile_y)] == [x, y])
    });
    let room = matches.next()?;
    matches.next().is_none().then_some(room)
}

/// The player's level in a mixed Act I reveal. A Camp or Moor room that holds
/// the player decides. A player in no Camp or Moor rectangle stands in the one other level the revealed rooms name.
/// Near the Cold Plains waypoint, for example, the server can reveal both levels 2 and 3.
/// The rectangles cover only the two stock plans, so they cannot place it.
fn revealed_act1_level(player: Position, revealed: &[RoomMessage], rooms: &[RoomRect]) -> Option<u16> {
    if let Some(room) = confirmed_act1_room(player, revealed, rooms) {
        return Some(room.0);
    }
    const SUBTILES_PER_TILE: i32 = 5;
    let [tx, ty] = [player.x, player.y].map(|p| i32::from(p) / SUBTILES_PER_TILE);
    if rooms.is_empty() || rooms.iter().any(|&(_, [x, y, w, h])| (x..x + w).contains(&tx) && (y..y + h).contains(&ty)) {
        return None;
    }
    let mut others = revealed.iter().filter(|r| r.added).map(|r| u16::from(r.level)).filter(|&l| !camp_or_moor(l));
    let level = others.next()?;
    others.all(|l| l == level).then_some(level)
}

#[cfg(d2r_world_host)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct RoomKey {
    root: PathBuf,
    seed: u32,
    difficulty: usize,
}
#[cfg(d2r_world_host)]
type RoomJob = std::thread::JoinHandle<Option<Vec<RoomRect>>>;

#[cfg(d2r_world_host)]
enum RoomLoad {
    Ready(Vec<RoomRect>),
    Running(RoomJob),
}

#[cfg(d2r_world_host)]
#[derive(Default)]
struct ActRooms {
    cached: Option<(RoomKey, Vec<RoomRect>)>,
    jobs: Vec<(RoomKey, RoomJob)>,
    failed: Vec<(RoomKey, std::time::Instant)>,
}

#[cfg(d2r_world_host)]
impl ActRooms {
    fn get(&self, key: &RoomKey) -> Option<&[RoomRect]> {
        self.cached.as_ref().filter(|(k, _)| k == key).map(|(_, rooms)| rooms.as_slice())
    }

    // Resolution can fail on every redraw until the data becomes available.
    // Retry on demand, allowing a second seed while capacity permits.
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

    fn request(&mut self, key: RoomKey, load: impl FnOnce(&RoomKey) -> Option<RoomLoad>) -> Option<&[RoomRect]> {
        self.request_at(key, std::time::Instant::now, load)
    }

    fn request_at(
        &mut self,
        key: RoomKey,
        clock: impl Fn() -> std::time::Instant,
        load: impl FnOnce(&RoomKey) -> Option<RoomLoad>,
    ) -> Option<&[RoomRect]> {
        if !self.failed.is_empty() {
            let now = clock();
            self.failed.retain(|(_, since)| now.saturating_duration_since(*since) < Self::RETRY_DELAY);
        }
        // A new seed can start while its predecessor retires. Keep both handles
        // until completion, including when a quick return requests the old seed.
        // A third distinct request retries on a later redraw instead of waiting.
        for i in (0..self.jobs.len()).rev() {
            if self.jobs[i].1.is_finished() {
                let (done, job) = self.jobs.swap_remove(i);
                match job.join() {
                    Ok(Some(rooms)) if done == key => self.cached = Some((done, rooms)),
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => self.failed.push((done, clock())),
                }
            }
        }
        if self.get(&key).is_none() {
            if self.jobs.len() >= 2 || self.jobs.iter().any(|(running, _)| running == &key) {
                return None;
            }
            // Reserve a failure record for each running job. Keep both active
            // slots available even with two failed keys, without unbounded growth
            // or evicting retry limits as the requested seed changes.
            if self.failed.len() + self.jobs.len() >= 4 || self.failed.iter().any(|(k, _)| k == &key) {
                return None;
            }
            let Some(result) = load(&key) else {
                self.failed.push((key, clock()));
                return None;
            };
            match result {
                RoomLoad::Ready(rooms) => self.cached = Some((key, rooms)),
                RoomLoad::Running(job) => {
                    self.jobs.push((key, job));
                    return None;
                }
            }
        }
        self.cached.as_ref().map(|(_, rooms)| rooms.as_slice())
    }
}

#[cfg(d2r_world_host)]
static ACT1_ROOMS: std::sync::Mutex<ActRooms> = std::sync::Mutex::new(ActRooms { cached: None, jobs: Vec::new(), failed: Vec::new() });

#[cfg(d2r_world_host)]
fn drain_room_jobs(rooms: &std::sync::Mutex<ActRooms>, owner: std::thread::ThreadId, leaving: impl Fn() -> bool) {
    // WorldClose falls back to the caller if its worker cannot start. In that case
    // keep the handles for the next poll or drain, never wait on the redraw thread.
    if std::thread::current().id() == owner { return; }
    let jobs = std::mem::take(&mut rooms.lock().unwrap_or_else(|e| e.into_inner()).jobs);
    for (_, job) in jobs {
        // As for the world opener, only a native process exit can abandon a live job.
        let _ = reap_opener(job, &leaving, OPENER_POLL);
    }
}

/// The walk-out target of `level` from the Act I plan rooms and whether
/// the player stands in one of its rooms (`cast_script::plan_walk_facts`). Resolves the rooms on this thread
/// when the window has not asked for them yet.
#[cfg(d2r_world_host)]
pub(super) fn hand_level_target(snapshot: &crate::presentation::Snapshot, level: u16, player: [u16; 2]) -> Option<([u16; 2], bool)> {
    let identity = snapshot.world_identity.filter(|i| i.act == 0)?;
    let difficulty = snapshot.difficulty?;
    let key = RoomKey { root: world_root(), seed: identity.seed, difficulty };
    let mut guard = ACT1_ROOMS.try_lock().ok()?;
    let rooms = guard.request(key, |k| {
        d2r_render::world_host::client::connected_act1_room_rects(&k.root, k.seed, k.difficulty).ok().map(RoomLoad::Ready)
    })?;
    let (target, inside) = crate::cast_script::plan_walk_facts(rooms, (player[0], player[1]), level)?;
    target.map(|(x, y)| ([x, y], inside))
}

#[cfg(not(d2r_world_host))]
pub(super) fn hand_level_target(_: &crate::presentation::Snapshot, _: u16, _: [u16; 2]) -> Option<([u16; 2], bool)> {
    None
}

#[cfg(d2r_world_host)]
pub(super) fn cached_ground_room(snapshot: &crate::presentation::Snapshot, player: Position) -> Option<(u8, [u16; 2])> {
    let identity = snapshot.world_identity?;
    let difficulty = snapshot.difficulty?;
    if identity.act != 0 { return None; }
    let guard = ACT1_ROOMS.try_lock().ok()?;
    let rooms = guard.get(&RoomKey { root: world_root(), seed: identity.seed, difficulty })?;
    let (level, [x, y, _, _]) = confirmed_act1_room(player, &snapshot.world_rooms, rooms)?;
    Some((level.try_into().ok()?, [x.try_into().ok()?, y.try_into().ok()?]))
}

#[cfg(not(d2r_world_host))]
pub(super) fn cached_ground_room(_: &crate::presentation::Snapshot, _: Position) -> Option<(u8, [u16; 2])> {
    None
}

#[cfg(d2r_world_host)]
fn act1_revealed_level(identity: WorldIdentity, difficulty: usize, player: Position, revealed: &[RoomMessage]) -> Option<u16> {
    // The room rectangles (the installed generator's two level plans) are resolved on their own
    // thread; until they are, no level is confirmed and the window keeps drawing its loading frame.
    // D2R_CLIENT_ROOMS_THREAD=0: resolved on the window thread, as before.
    let resolve = |k: &RoomKey| {
        use d2r_render::world_host::client::connected_act1_room_rects;
        connected_act1_room_rects(&k.root, k.seed, k.difficulty).map_err(|e| {
            eprintln!("d2r-client world: cannot resolve mixed Act I room reveals: {e}");
        }).ok()
    };
    let key = RoomKey { root: world_root(), seed: identity.seed, difficulty };
    let mut cache = ACT1_ROOMS.lock().unwrap_or_else(|e| e.into_inner());
    let rooms = cache.request(key, |k| {
        if std::env::var("D2R_CLIENT_ROOMS_THREAD").is_ok_and(|v| v == "0") {
            return resolve(k).map(RoomLoad::Ready);
        }
        let k = k.clone();
        let started = std::time::Instant::now();
        crate::worker_stack::builder("act1 rooms").spawn(move || {
            let rooms = resolve(&k)?;
            eprintln!("d2r-client world: Act I room rectangles resolved in {:.1} s on their thread ({} rooms)", started.elapsed().as_secs_f64(), rooms.len());
            Some(rooms)
        }).ok().map(RoomLoad::Running)
    })?;
    revealed_act1_level(player, revealed, rooms)
}

#[cfg(not(d2r_world_host))]
fn act1_revealed_level(_: WorldIdentity, _: usize, _: Position, _: &[RoomMessage]) -> Option<u16> {
    None
}

/// The Act I Camp/Moor reveal [`act1_revealed_level`] places by its room rectangles.
fn act1_mixed(identity: WorldIdentity, rooms: &[RoomMessage]) -> bool {
    identity.act == 0 && rooms.iter().any(|r| camp_or_moor(u16::from(r.level)))
}

/// The player's level in a room set of several levels, from the
/// level rectangles `rects` (act tiles): the one revealed level whose rectangle holds the player's tile. None when
/// no rectangle or more than one holds it.
fn level_of_tile(player: Position, revealed: &[RoomMessage], rects: &[RoomRect]) -> Option<u16> {
    const SUBTILES_PER_TILE: i32 = 5;
    let [tx, ty] = [player.x, player.y].map(|p| i32::from(p) / SUBTILES_PER_TILE);
    let mut holds = rects.iter().filter(|&&(level, [x, y, w, h])| {
        (x..x + w).contains(&tx) && (y..y + h).contains(&ty) && revealed.iter().any(|r| r.added && u16::from(r.level) == level)
    });
    let level = holds.next()?.0;
    holds.next().is_none().then_some(level)
}

/// The distinct levels of the revealed rooms, ascending.
fn room_levels(revealed: &[RoomMessage]) -> Vec<u16> {
    let mut levels: Vec<u16> = revealed.iter().filter(|r| r.added).map(|r| u16::from(r.level)).collect();
    levels.sort_unstable();
    levels.dedup();
    levels
}

/// The server's rooms are of several levels, so the room feed
/// confirms no single level (`AreaState::current_level`). A waypoint that stands at a level border (the Frigid
/// Highlands waypoint beside the Bloody Foothills) lands the player in such a set, and without a level no world
/// opened. The player's level is then the level whose rectangle of the installed generator holds the player's
/// tile ([`level_of_tile`]; act creation and the link builder, some tens of ms once per room level set).
/// `D2R_CLIENT_MIXED_LEVEL=0`: no level, as before.
#[cfg(d2r_world_host)]
fn mixed_level(identity: WorldIdentity, difficulty: usize, player: Position, revealed: &[RoomMessage]) -> Option<u16> {
    type Rects = (PathBuf, u32, usize, Vec<u16>, Vec<RoomRect>);
    static RECTS: std::sync::Mutex<Option<Rects>> = std::sync::Mutex::new(None);
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("D2R_CLIENT_MIXED_LEVEL").map_or(true, |v| v.trim() != "0")) {
        return None;
    }
    let levels = room_levels(revealed);
    if levels.len() < 2 {
        return None;
    }
    let root = world_root();
    let mut cache = RECTS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.as_ref().is_none_or(|c| c.0 != root || c.1 != identity.seed || c.2 != difficulty || c.3 != levels) {
        let started = std::time::Instant::now();
        let rects = d2r_render::world_host::client::connected_level_rects(&root, identity.seed, difficulty, &levels).unwrap_or_else(|e| {
            eprintln!("d2r-client world: cannot place the player in the rooms of levels {levels:?}: {e}");
            Vec::new()
        });
        eprintln!(
            "d2r-client world: the server's rooms are of levels {levels:?}; level rectangles {rects:?} (act tiles, {:.0} ms); the player at {player:?} stands in level {:?} (mixed)",
            started.elapsed().as_secs_f64() * 1e3,
            level_of_tile(player, revealed, &rects)
        );
        *cache = Some((root, identity.seed, difficulty, levels, rects));
    }
    level_of_tile(player, revealed, &cache.as_ref()?.4)
}

#[cfg(not(d2r_world_host))]
fn mixed_level(_: WorldIdentity, _: usize, _: Position, _: &[RoomMessage]) -> Option<u16> {
    None
}

/// Whether the open world's plan holds a level of the revealed rooms. While it does, a room set of
/// several levels keeps the open world, as before [`mixed_level`]: walking over a border into a level off the
/// plan reopens once every room is of the new level, not at the border line.
fn plan_holds_room_level(open: &WorldOpenOptions, identity: &WorldIdentity, difficulty: usize, revealed: &[RoomMessage]) -> bool {
    let plan = open.plan_level();
    room_levels(revealed).into_iter().any(|l| open_request(identity, l, difficulty, open.extent).plan_level() == plan)
}

fn open_target_with(
    snapshot: &crate::presentation::Snapshot,
    resolve: impl FnOnce(WorldIdentity, usize, Position, &[RoomMessage]) -> Option<u16>,
    mixed: impl FnOnce(WorldIdentity, usize, Position, &[RoomMessage]) -> Option<u16>,
) -> Option<(WorldIdentity, u16, usize)> {
    let player = snapshot.world_pointer.as_ref()?.player?;
    let identity = snapshot.world_identity?;
    let difficulty = snapshot.difficulty?;
    let level = snapshot.world_level.or_else(|| {
        let rooms = &snapshot.world_rooms;
        if !act1_mixed(identity, rooms) {
            return mixed(identity, difficulty, player, rooms);
        }
        resolve(identity, difficulty, player, rooms)
    })?;
    Some((identity, level, difficulty))
}

/// The world open's server inputs as the window sees them, one line per
/// change before the first open (the start timeline separates the server wait from the window's own start).
fn startup_inputs(s: &crate::presentation::Snapshot) {
    static LAST: std::sync::Mutex<Option<[bool; 4]>> = std::sync::Mutex::new(None);
    let now = [
        s.world_pointer.as_ref().and_then(|p| p.player).is_some(),
        s.world_identity.is_some(),
        s.difficulty.is_some(),
        s.world_level.is_some() || !s.world_rooms.is_empty(),
    ];
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|l| l == now || l.iter().all(|&b| b)) {
        return;
    }
    *last = Some(now);
    eprintln!("d2r-client world: open inputs (startup): player {} act {} difficulty {} level or rooms {}", now[0], now[1], now[2], now[3]);
}

/// The scene opens from a placed player, the act seed and one confirmed level.
fn open_target(snapshot: &crate::presentation::Snapshot) -> Option<(WorldIdentity, u16, usize)> {
    open_target_with(snapshot, act1_revealed_level, mixed_level)
}

/// Same-act hot movement stays on the joined stock Camp/Moor plan. Other level changes
/// use the existing act replacement path, whose inbox Reset also retires old actor state.
/// A same-act move to another plan (a waypoint from the Camp to Cold Plains
/// sends no `0x03`, so the identity stays) also goes to `level_change`, which reopens on the plan change.
fn changes_scene_target(current: WorldIdentity, open: &WorldOpenOptions, incoming: WorldIdentity, next: &WorldOpenOptions) -> bool {
    // Every confirmed level change goes to `level_change`, which keeps the open
    // world for a level of its open-border group plan (`WorldOpenOptions::plan_level`) and reopens otherwise.
    current != incoming || open.level != next.level
}

/// The room level selects the plan. The act-load identity supplies the seed and still tags the command inbox.
pub(super) fn open_request(identity: &WorldIdentity, level: u16, difficulty: usize, extent: [u32; 2]) -> WorldOpenOptions {
    WorldOpenOptions {
        root: world_root(),
        extent,
        backend: crate::presentation::WORLD_BACKEND.into(),
        seed: identity.seed,
        level: level.to_string(),
        difficulty: difficulty.to_string(),
    }
}

struct OverlaySlotRouter {
    hd: crate::wire::unit_overlay_visual::OverlaySlots<u64>,
    legacy: crate::wire::unit_overlay_visual::OverlaySlots<u64>,
    held: crate::wire::unit_overlay_visual::HeldSet,
    hd_reset_pending: bool,
    legacy_sync_pending: bool,
}

impl Default for OverlaySlotRouter {
    fn default() -> Self {
        Self {
            hd: Default::default(),
            legacy: Default::default(),
            held: Default::default(),
            hd_reset_pending: false,
            legacy_sync_pending: true,
        }
    }
}

impl OverlaySlotRouter {
    fn render_legacy(
        &mut self,
        commands: &[crate::wire::unit_overlay_visual::OverlayCommand],
        tracker: &mut dyn d2r_render::world_frame::unit_overlay::StagedOverlays,
        assignment: Option<crate::world::SkillOwner>,
    ) {
        use crate::wire::unit_overlay_visual::OverlayCommand;
        if self.legacy_sync_pending {
            let batch = std::iter::once(OverlayCommand::Reset)
                .chain(self.held.commands())
                .chain(commands.iter().copied());
            self.legacy.render_overlays(batch, tracker, assignment, &|_, _| false);
        } else {
            self.legacy.render_overlays(commands.iter().copied(), tracker, assignment, &|_, _| false);
        }
    }

    fn commit_legacy(&mut self, commands: &[crate::wire::unit_overlay_visual::OverlayCommand]) {
        for cmd in commands {
            self.held.apply(cmd);
        }
        self.legacy_sync_pending = false;
        self.hd_reset_pending = true;
    }

    fn clear_legacy(
        &mut self,
        tracker: &mut dyn d2r_render::world_frame::unit_overlay::StagedOverlays,
        assignment: Option<crate::world::SkillOwner>,
    ) {
        use crate::wire::unit_overlay_visual::OverlayCommand;
        self.legacy.render_overlays(
            std::iter::once(OverlayCommand::Reset),
            tracker,
            assignment,
            &|_, _| false,
        );
        self.legacy_sync_pending = true;
    }

    fn render_hd(
        &mut self,
        commands: Vec<crate::wire::unit_overlay_visual::OverlayCommand>,
        draw: &mut dyn d2r_render::world_frame::unit_overlay::StagedOverlays,
        assignment: Option<crate::world::SkillOwner>,
    ) {
        use crate::wire::unit_overlay_visual::OverlayCommand;
        let prev_held = self.hd_reset_pending.then(|| self.held.commands());
        for cmd in &commands {
            self.held.apply(cmd);
        }
        if let Some(prev_held) = prev_held {
            let batch = std::iter::once(OverlayCommand::Reset)
                .chain(prev_held)
                .chain(commands);
            self.hd.render_overlays(batch, draw, assignment, &|_, _| false);
            self.hd_reset_pending = false;
        } else {
            self.hd.render_overlays(commands, draw, assignment, &|_, _| false);
        }
        self.legacy_sync_pending = true;
    }
}

fn world_ui_mode(
    legacy_active: bool,
    last_ui_viewport: Option<d2r_render::world_host::legacy::LegacyUiViewport>,
) -> d2r_ui::assets::UiMode {
    if legacy_active && let Some(vp) = last_ui_viewport {
        d2r_ui::assets::UiMode::classic(
            d2r_ui::draw::Rect::new(vp.rect[0], vp.rect[1], vp.rect[2], vp.rect[3]),
            vp.ref_size,
        )
    } else {
        d2r_ui::assets::UiMode::Hd
    }
}

#[derive(Default)]
struct Legacy2dGate(bool);

impl Legacy2dGate {
    fn enter(&mut self) {
        self.0 = true;
        d2r_render::map_particles::castspawn::set_legacy_2d(true);
    }

    fn exit(&mut self) {
        if std::mem::replace(&mut self.0, false) {
            d2r_render::map_particles::castspawn::set_legacy_2d(false);
        }
    }
}

impl Drop for Legacy2dGate {
    fn drop(&mut self) {
        self.exit();
    }
}

// Feed the frame watchdog, bypass 3D residency waits, and pause pending 3D uploads while Legacy 2D renders.
fn note_legacy_frame_presented(gate: &mut Legacy2dGate, was_legacy: bool, pause_scene: impl FnOnce()) {
    d2r_render::world_limits::heartbeat_beat();
    gate.enter();
    if !was_legacy {
        pause_scene();
    }
}

/// Deferred swapchain acquisition state carried through `Gfx::world_frame` so world CPU prep and
/// scene command recording overlap with the previous frame's GPU presentation before acquiring the
/// next swapchain image right at the present boundary.
pub(super) struct DeferredAcquire {
    pub(super) scoped: bool,
    pub(super) frame: Option<(wgpu::SurfaceTexture, bool)>,
    pub(super) failed: Option<(wgpu::CurrentSurfaceTexture, Option<String>)>,
    pub(super) t_pre_acq: Option<std::time::Instant>,
    pub(super) t_acq: Option<std::time::Instant>,
    pub(super) acq_duration: Option<std::time::Duration>,
    pub(super) deferred_ran: bool,
}

fn frame_end_failed(e: String) -> super::PresentationError {
    super::PresentationError(format!("The game world stopped drawing: {e}. The crash report names the cause."))
}

impl DeferredAcquire {
    pub(super) fn new(scoped: bool) -> Self {
        Self { scoped, frame: None, failed: None, t_pre_acq: None, t_acq: None, acq_duration: None, deferred_ran: false }
    }

    pub(super) fn with_frame(
        frame: wgpu::SurfaceTexture,
        current: bool,
        t_pre_acq: Option<std::time::Instant>,
        t_acq: Option<std::time::Instant>,
        acq_duration: Option<std::time::Duration>,
    ) -> Self {
        Self { scoped: false, frame: Some((frame, current)), failed: None, t_pre_acq, t_acq, acq_duration, deferred_ran: false }
    }

    pub(super) fn acquire(&mut self, surface: &wgpu::Surface<'_>, device: &wgpu::Device) -> Option<&wgpu::Texture> {
        if self.frame.is_none() && self.failed.is_none() {
            let t0 = d2r_client_core::diag::perf_log::is_enabled().then(std::time::Instant::now);
            self.t_pre_acq = super::ui_frame_trace_now();
            #[cfg(feature = "frame-end-faults")]
            if let Some(failure) = super::late_end::faults::acquire() {
                self.failed = Some((failure, None));
                return None;
            }
            let (acquired, err) = crate::surface::acquire_fast(surface, device, self.scoped);
            self.t_acq = super::ui_frame_trace_now();
            if let Some(t0) = t0 {
                self.acq_duration = Some(t0.elapsed());
                self.deferred_ran = true;
            }
            match acquired {
                wgpu::CurrentSurfaceTexture::Success(t) => self.frame = Some((t, true)),
                wgpu::CurrentSurfaceTexture::Suboptimal(t) => self.frame = Some((t, false)),
                other => self.failed = Some((other, err)),
            }
        }
        self.frame.as_ref().map(|(t, _)| &t.texture)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyPresentMode {
    DirectCopy,
    Blit,
}

fn legacy_target_matches(
    current: Option<([u32; 2], wgpu::TextureFormat)>,
    want_size: [u32; 2],
    want_format: wgpu::TextureFormat,
) -> bool {
    want_size[0] > 0 && want_size[1] > 0 && current == Some((want_size, want_format))
}

fn legacy_present_mode(
    src_size: [u32; 2],
    src_format: wgpu::TextureFormat,
    swap_size: [u32; 2],
    swap_format: wgpu::TextureFormat,
    swap_usage: wgpu::TextureUsages,
) -> LegacyPresentMode {
    if src_size == swap_size
        && src_format == swap_format
        && swap_usage.contains(wgpu::TextureUsages::COPY_DST)
    {
        LegacyPresentMode::DirectCopy
    } else {
        LegacyPresentMode::Blit
    }
}

fn ensure_legacy_target<'a>(
    slot: &'a mut Option<wgpu::Texture>,
    device: &wgpu::Device,
    size: [u32; 2],
    format: wgpu::TextureFormat,
) -> Option<&'a wgpu::Texture> {
    if size[0] == 0 || size[1] == 0 {
        *slot = None;
        return None;
    }
    let current = slot.as_ref().map(|t| ([t.width(), t.height()], t.format()));
    if !legacy_target_matches(current, size, format) {
        *slot = Some(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("d2r-legacy-offscreen-target"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        }));
    }
    slot.as_ref()
}

fn present_legacy_target(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::Texture,
    swap: &wgpu::Texture,
    aspect_blitter: &mut AspectBlitter,
) -> bool {
    let src_size = [target.width(), target.height()];
    let swap_size = [swap.width(), swap.height()];
    match legacy_present_mode(src_size, target.format(), swap_size, swap.format(), swap.usage()) {
        LegacyPresentMode::DirectCopy => {
            encoder.copy_texture_to_texture(target.as_image_copy(), swap.as_image_copy(), swap.size());
            true
        }
        LegacyPresentMode::Blit => aspect_blitter.present(device, queue, encoder, target, swap).is_some(),
    }
}

/// Computes the centered aspect-preserving viewport `[x, y, width, height]` for presenting a
/// `src`-sized 3D scene onto a `dst`-sized native swapchain without stretching.
pub(super) fn aspect_fit_rect(src: [u32; 2], dst: [u32; 2]) -> [f32; 4] {
    if src[0] == 0 || src[1] == 0 || dst[0] == 0 || dst[1] == 0 || src == dst {
        return [0.0, 0.0, dst[0] as f32, dst[1] as f32];
    }
    let scale = (f64::from(dst[0]) / f64::from(src[0])).min(f64::from(dst[1]) / f64::from(src[1]));
    let vw = (f64::from(src[0]) * scale).round().clamp(1.0, f64::from(dst[0])) as f32;
    let vh = (f64::from(src[1]) * scale).round().clamp(1.0, f64::from(dst[1])) as f32;
    let vx = ((dst[0] as f32 - vw) * 0.5).floor().max(0.0);
    let vy = ((dst[1] as f32 - vh) * 0.5).floor().max(0.0);
    [vx, vy, vw, vh]
}

fn map_scene_point_to_swap([x, y]: [f32; 2], src: [u32; 2], dst: [u32; 2]) -> [f32; 2] {
    if src == dst || src[0] == 0 || src[1] == 0 {
        return [x, y];
    }
    let [vx, vy, vw, vh] = aspect_fit_rect(src, dst);
    [vx + x * (vw / src[0] as f32), vy + y * (vh / src[1] as f32)]
}

fn map_scene_rect_to_swap([x, y, w, h]: [f32; 4], src: [u32; 2], dst: [u32; 2]) -> [f32; 4] {
    if src == dst || src[0] == 0 || src[1] == 0 {
        return [x, y, w, h];
    }
    let [vx, vy, vw, vh] = aspect_fit_rect(src, dst);
    let sx = vw / src[0] as f32;
    let sy = vh / src[1] as f32;
    [vx + x * sx, vy + y * sy, w * sx, h * sy]
}

fn map_swap_point_to_scene([x, y]: [f32; 2], src: [u32; 2], dst: [u32; 2]) -> Option<[f32; 2]> {
    if src == dst {
        return Some([x, y]);
    }
    if src[0] == 0 || src[1] == 0 || dst[0] == 0 || dst[1] == 0 {
        return None;
    }
    let [vx, vy, vw, vh] = aspect_fit_rect(src, dst);
    if vw <= 0.0 || vh <= 0.0 || x < vx || x > vx + vw || y < vy || y > vy + vh {
        return None;
    }
    Some([(x - vx) * (src[0] as f32 / vw), (y - vy) * (src[1] as f32 / vh)])
}

const ASPECT_BLIT_WGSL: &str = r#"
struct Params { scale: vec4<f32> }
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var src_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn vs(@builtin(vertex_index) id: u32) -> VsOut {
    let uv = vec2<f32>(f32((id << 1u) & 2u), f32(id & 2u));
    var out: VsOut;
    out.pos = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    out.uv = uv;
    return out;
}

fn srgb_encode(v: f32) -> f32 {
    let c = clamp(v * params.scale.x, 0.0, 1.0);
    return select(1.055 * pow(c, 1.0 / 2.4) - 0.055, c * 12.92, c <= 0.0031308);
}

@fragment fn fs_same(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(src_tex, src_sampler, in.uv);
}

@fragment fn fs_expose(in: VsOut) -> @location(0) vec4<f32> {
    let c = textureSample(src_tex, src_sampler, in.uv);
    return vec4<f32>(srgb_encode(c.r), srgb_encode(c.g), srgb_encode(c.b), 1.0);
}
"#;

struct AspectBlitPass {
    format: wgpu::TextureFormat,
    entry: &'static str,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    written_pw: Option<i32>,
    cached: Option<(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup)>,
}

impl AspectBlitPass {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, entry: &'static str) -> Self {
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("aspect blit params"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("aspect blit linear clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("aspect blit"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("aspect blit shader"),
            source: wgpu::ShaderSource::Wgsl(ASPECT_BLIT_WGSL.into()),
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("aspect blit"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("aspect blit"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { format, entry, pipeline, layout, sampler, params, written_pw: None, cached: None }
    }

    fn bind(&mut self, device: &wgpu::Device, read: &wgpu::Texture) -> (&wgpu::RenderPipeline, &wgpu::BindGroup) {
        if self.cached.as_ref().is_none_or(|(src, _, _)| src != read) {
            let view = read.create_view(&Default::default());
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("aspect blit"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.params.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            self.cached = Some((read.clone(), view, group));
        }
        (&self.pipeline, &self.cached.as_ref().expect("cached bind set above").2)
    }
}

/// Presents a 3D scene texture into a differently-sized swapchain with aspect preservation and linear filtering.
#[derive(Default)]
struct AspectBlitter {
    passes: Vec<AspectBlitPass>,
    staging: Option<wgpu::Texture>,
}

impl AspectBlitter {
    fn release_cached(&mut self) {
        self.staging = None;
        for pass in &mut self.passes {
            pass.cached = None;
        }
    }

    fn present(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::Texture,
        swap: &wgpu::Texture,
    ) -> Option<display_hdr::PresentRoute> {
        let route = display_hdr::present_route(frame.format(), swap.format())?;
        let entry = if route == display_hdr::PresentRoute::Expose { "fs_expose" } else { "fs_same" };
        let format = swap.format();
        let idx = match self.passes.iter().position(|p| p.format == format && p.entry == entry) {
            Some(i) => i,
            None => {
                self.passes.push(AspectBlitPass::new(device, format, entry));
                self.passes.len() - 1
            }
        };
        let pass_state = &mut self.passes[idx];
        if route == display_hdr::PresentRoute::Expose {
            let pw = d2r_render::display_capture::paper_white();
            if pass_state.written_pw != Some(pw) {
                let k = 80.0f32 / pw.max(1) as f32;
                let mut bytes = [0u8; 16];
                bytes[..4].copy_from_slice(&k.to_le_bytes());
                queue.write_buffer(&pass_state.params, 0, &bytes);
                pass_state.written_pw = Some(pw);
            }
        }
        let read = if frame.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) {
            frame
        } else {
            let size = frame.size();
            if self.staging.as_ref().is_none_or(|t| t.size() != size || t.format() != frame.format()) {
                self.staging = Some(device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("aspect blit staging"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: frame.format(),
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                    texture_binding_view_dimension: None,
                    view_formats: &[],
                }));
            }
            let staging = self.staging.as_ref().expect("staging created above");
            encoder.copy_texture_to_texture(frame.as_image_copy(), staging.as_image_copy(), size);
            staging
        };
        let (pipeline, bind) = pass_state.bind(device, read);
        let [vx, vy, vw, vh] = aspect_fit_rect([frame.width(), frame.height()], [swap.width(), swap.height()]);
        let swap_view = swap.create_view(&Default::default());
        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("aspect-fit world present"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &swap_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rpass.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
        rpass.set_pipeline(pipeline);
        rpass.set_bind_group(0, bind, &[]);
        rpass.draw(0..3, 0..1);
        Some(route)
    }
}

use crate::casts::{EchoSource, EchoTicket};

struct WaitingEcho {
    ticket: Box<EchoTicket>,
    cast: crate::casts::PresentedCast,
}

impl WaitingEcho {
    /// Play can send after the window reads its snapshot but before it drains
    /// casts. Even a ready actor may still match the old snapshot in that gap.
    fn poll(
        pending: &mut Option<Self>,
        sent: Option<Self>,
        source: Option<EchoSource>,
        revision: u64,
        moving: bool,
        ready: bool,
        now: std::time::Instant,
    ) -> Option<crate::casts::PresentedCast> {
        let first = sent.is_some();
        let event = sent.or(pending.take())?;
        let ticket = &event.ticket;
        let drawn = source?;
        let expected = &ticket.source;
        if now.saturating_duration_since(ticket.sent) >= std::time::Duration::from_millis(crate::casts::HELD_FALLBACK_MS)
            || drawn.assignment != expected.assignment || drawn.placement != expected.placement
            // Particle continuity can change without changing the cast placement.
            || drawn.hero.world != expected.hero.world || drawn.hero.player != expected.hero.player
            || drawn.hero.class != expected.hero.class || drawn.hero.position != expected.hero.position
        {
            return None;
        }
        let stationary = !moving && !ticket.moving;
        if revision >= ticket.revision {
            if drawn.hands != expected.hands {
                return None;
            }
            if ready && (first || stationary) {
                return Some(event.cast);
            }
        }
        if stationary {
            *pending = Some(event);
        }
        None
    }
}
/// An open engine world and its one-time logs.
pub(super) struct WorldView {
    hero_continuity: crate::connected_movement::HeroContinuity,
    waiting_echo: Option<WaitingEcho>,
    unit_overlay_lease: Option<crate::world_feed::UnitOverlayLease>,
    warcry_world: Option<crate::world_feed::UnitOverlayWorld>,
    unit_overlay_slots: OverlaySlotRouter,
    object_input: crate::world_pointer::ObjectInput,
    /// `Send`, so a level change can close it on a thread.
    host: Box<dyn GroundWorldHost + Send>,
    /// The server object keys this host holds, for the in-order split of the session inbox and the frame's boxes.
    objects: ObjectSupply,
    /// The open 3D scene output extent; a committed live resize moves it (`live_resize`).
    extent: [u32; 2],
    /// The runtime render extent a settled window size asks the live resize for.
    live_want: Option<[u32; 2]>,
    /// Settled physical window size tracked for native swapchain sizing when it differs from the scene extent.
    live_window: Option<[u32; 2]>,
    /// The present plan refused this surface (`display_hdr::PresentRefusal`, logged at the rebuild): no world
    /// frame is drawn or copied, the window shows the UI only and nothing in the world is picked.
    unshowable: bool,
    /// Records the frame into the swap image by the plan's route (copy, BGRA store order, or the
    /// exposure of a linear frame on an SDR swap) when texture and swap extents match.
    frame_presentation: d2r_render::display_capture::FramePresenter,
    /// Aspect-preserving linear blitter when the native swapchain has a different size/aspect than the 3D scene.
    aspect_blitter: AspectBlitter,
    identity: WorldIdentity,
    /// The request this world was opened with (`level_change`).
    open: WorldOpenOptions,
    level_logged: bool,
    /// This world was resident with the avatar drawn once (`feed_casts`).
    ready: bool,
    /// The loading screen of this world ends on a complete frame (`reveal`).
    reveal: reveal::Reveal,
    copy_logged: bool,
    frame_logged: bool,
    feed_logged: bool,
    /// The Bestiary render view, made on this host's device at the first frame with the page open
    /// (`bestiary`); it goes with the host (a reopen makes a new one on the new device).
    bestiary: bestiary::Slot,
    /// The snapshot's worn colours and their render form (converted once per snapshot).
    worn_colours: Option<(Arc<crate::worn_colour::WornColours>, Arc<std::collections::BTreeMap<u32, Vec<(String, d2r_render::equip::colour::ColourItem)>>>)>,
    /// Tracked server object positions, last modes, and recent opened-chest/dying-monster
    /// positions (`<= 2 s`) for smooth drop-arc origins.
    object_positions: std::collections::HashMap<u64, [f32; 2]>,
    object_modes: std::collections::HashMap<u64, (u8, u64)>,
    recent_drop_sources: Vec<([f32; 2], std::time::Instant)>,
    /// Dying monsters (mode 0) and containers that just changed to
    /// Operating/Opened within 2 s, and the fresh-drop verdict per ground key (arrival, first seen, fresh).
    fresh_sources: Vec<([f32; 2], std::time::Instant)>,
    server_drops: std::collections::HashMap<u64, (u64, std::time::Instant, bool)>,
    /// Live classic Diablo II 2D renderer bridge (kept beside the warm 3D `host` for 1-frame `G` switching).
    legacy: super::legacy::LegacyClientBridge,
    // Lazily allocated while Legacy 2D uses deferred swapchain acquire; dropped outside Legacy mode.
    legacy_target: Option<wgpu::Texture>,
    /// True while the last presented frame used classic 2D Legacy mode (routes 2D cursor picking).
    legacy_active: bool,
    legacy_gate: Legacy2dGate,
    last_hero_motion: Option<d2r_render::locomotion::HeroMotion>,
    last_hero_life: Option<crate::play::movement::LifeState>,
    frame_item_casts: Vec<(d2r_render::world_frame::ItemCast, Option<crate::world::SkillOwner>)>,
    last_other_players: Vec<d2r_render::world_frame::OtherPlayer>,
    anomaly_frames: u32,
    anomaly_area: Option<(u8, u16)>,
    portal_missing_checks: std::collections::HashMap<u64, u8>,
    portal_anomalies_logged: std::collections::HashSet<u64>,
    area_missing_logged: bool,
    area_withheld_logged: bool,
    next_map_hint: NextMapHintState,
}

#[derive(Default)]
struct WaypointHoverCache {
    variant: Option<d2r_ui::waypoints_panel::Variant>,
    large_font: Option<bool>,
    layout: Option<d2r_ui::waypoints_panel::WaypointsLayout>,
    destinations: Option<d2r_ui::waypoints_panel::Destinations>,
    dest_loaded: bool,
    last_menu: Option<(u32, u32, u32, Option<u16>)>,
    states: Vec<d2r_ui::waypoints_panel::WaypointState>,
}

fn waypoint_panel_open(ui: &super::UiState) -> bool {
    ui.waypoint.is_open()
        && !ui.waypoint_modal()
        && ui.overlay.screen == d2r_ui::overlay::Screen::Closed
        && ui.snapshot.waypoint.is_some()
}

impl WaypointHoverCache {
    fn hovered_unlocked_dest(
        &mut self,
        ui: &super::UiState,
        variant: d2r_ui::waypoints_panel::Variant,
        frame_size: [u32; 2],
        win_size: winit::dpi::PhysicalSize<u32>,
    ) -> Option<u16> {
        if !waypoint_panel_open(ui) || ui.cursor[0] < 0.0 || ui.cursor[1] < 0.0 {
            return None;
        }
        let menu = ui.snapshot.waypoint.as_deref()?;
        if !self.dest_loaded {
            self.dest_loaded = true;
            let files = ui.overlay.assets.files();
            self.destinations = d2r_ui::waypoints_panel::Destinations::load(|p| files.read(p)).ok();
        }
        let large_font = ui
            .overlay
            .options
            .store
            .read()
            .ok()
            .is_some_and(|s| s.get_bool(d2r_ui::options::store::gameplay::ids::LARGE_FONT));
        if self.variant != Some(variant) || self.large_font != Some(large_font) {
            self.variant = Some(variant);
            self.large_font = Some(large_font);
            self.layout = d2r_ui::waypoints_panel::WaypointsLayout::load(&ui.overlay.assets, variant).ok();
        }
        let (Some(layout), Some(destinations)) = (self.layout.as_ref(), self.destinations.as_ref()) else {
            return None;
        };
        let tab = ui.waypoint.tab();
        if tab >= layout.tabs.count() {
            return None;
        }
        let menu_key = (menu.object, menu.opened, menu.revision, menu.current_level);
        if self.last_menu != Some(menu_key) {
            self.last_menu = Some(menu_key);
            let msg = d2r_ui::waypoints_panel::WaypointMenuMessage { unit_id: menu.object, history: menu.history };
            self.states = d2r_ui::waypoints_panel::states_from_menu(destinations, &msg, menu.current_level);
        }
        let cursor = super::super::world_view::frame_cursor(ui.cursor, [win_size.width, win_size.height], frame_size);
        let mode = ui.effective_ui_mode(frame_size);
        let (ox, oy, vw, vh, output_scale) = match mode {
            d2r_ui::assets::UiMode::Hd => (
                0.0,
                0.0,
                frame_size[0] as f32,
                frame_size[1] as f32,
                frame_size[1] as f32 / d2r_ui::ui::LAYOUT_HEIGHT,
            ),
            d2r_ui::assets::UiMode::Classic { viewport, .. } => (viewport.x, viewport.y, viewport.w, viewport.h, mode.scale()),
        };
        let o = [
            ox + layout.anchor[0] * vw + layout.rect.x * output_scale,
            oy + layout.anchor[1] * vh + layout.rect.y * output_scale,
        ];
        let s = output_scale * layout.panel_scale;
        for (i, d) in destinations.act(tab).iter().enumerate() {
            if self.states.get(usize::from(d.waypoint)) != Some(&d2r_ui::waypoints_panel::WaypointState::Unlocked) {
                continue;
            }
            let look = layout.look(d2r_ui::waypoints_panel::WaypointState::Unlocked, false);
            let Some(sh) = ui.overlay.assets.sheet_for(mode, look.file) else { continue };
            let bp = layout.button_pos(i);
            let r = d2r_ui::draw::Rect::new(o[0] + bp[0] * s, o[1] + bp[1] * s, sh.frame_w as f32 * s, sh.h as f32 * s);
            if r.contains(cursor) {
                return Some(d.level_id);
            }
        }
        None
    }
}

struct NextMapHintState {
    selector: next_map_hint::NextMapSelector,
    cache_level: String,
    reopen_cache: std::collections::HashMap<u16, bool>,
    wp_hover: WaypointHoverCache,
    last_onscreen_missing: u32,
    last_uploads_pending: u32,
    last_memory_pressed: bool,
}

impl Default for NextMapHintState {
    fn default() -> Self {
        Self {
            selector: next_map_hint::NextMapSelector::default(),
            cache_level: String::new(),
            reopen_cache: std::collections::HashMap::new(),
            wp_hover: WaypointHoverCache::default(),
            last_onscreen_missing: u32::MAX,
            last_uploads_pending: u32::MAX,
            last_memory_pressed: false,
        }
    }
}

fn candidate_open(open: &WorldOpenOptions, dest_level: u16) -> WorldOpenOptions {
    WorldOpenOptions {
        level: dest_level.to_string(),
        ..open.clone()
    }
}

fn tick_next_map_hint(
    v: &mut WorldView,
    ui: &super::UiState,
    variant: d2r_ui::waypoints_panel::Variant,
    frame_size: [u32; 2],
    win_size: winit::dpi::PhysicalSize<u32>,
) {
    if !d2r_render::world_host::next_map_warm::enabled() {
        return;
    }
    let prev_pressed = v.next_map_hint.last_memory_pressed;
    let memory_pressed = v.host.memory_pressed(prev_pressed);
    v.next_map_hint.last_memory_pressed = memory_pressed;

    let now = std::time::Instant::now();
    let waypoint_open = waypoint_panel_open(ui);
    let hovered_waypoint_dest = v.next_map_hint.wp_hover.hovered_unlocked_dest(ui, variant, frame_size, win_size);
    let player_subtile = ui
        .snapshot
        .movement
        .and_then(|m| m.focus(now))
        .or_else(|| ui.snapshot.world_pointer.as_ref().and_then(|p| p.player).map(|p| [f32::from(p.x), f32::from(p.y)]));

    let mut proximity = Vec::new();
    if let Some(player) = player_subtile {
        let portal_frame = ui.snapshot.object_input.frame();
        for r in &portal_frame.regions {
            if let Some(dest_level) = r.dest_level {
                let dist = (r.subtile[0] - player[0]).hypot(r.subtile[1] - player[1]);
                proximity.push(next_map_hint::ProximityCandidate { dest_level, distance_subtiles: dist });
            }
        }
        if let Some(wire) = ui.snapshot.wire.as_deref() {
            let inv_subtile = 1.0 / d2r_game::units::HD_UNITS_PER_SUBTILE;
            for p in &wire.portals {
                let Some(area) = p.area else { continue };
                let subtile = portal_frame
                    .regions
                    .iter()
                    .find(|r| !r.warp && r.key.guid == p.unit_id)
                    .map(|r| r.subtile)
                    .or_else(|| {
                        v.object_positions.iter().find_map(|(&k, &pos)| {
                            crate::stash_pick::ObjectKey::from_supplier_key(k)
                                .is_some_and(|ok| ok.guid == p.unit_id)
                                .then_some([pos[0] * inv_subtile, pos[1] * inv_subtile])
                        })
                    });
                if let Some(subtile) = subtile {
                    let dist = (subtile[0] - player[0]).hypot(subtile[1] - player[1]);
                    proximity.push(next_map_hint::ProximityCandidate {
                        dest_level: u16::from(area),
                        distance_subtiles: dist,
                    });
                }
            }
        }
    }

    if v.next_map_hint.cache_level != v.open.level {
        v.next_map_hint.cache_level.clone_from(&v.open.level);
        v.next_map_hint.reopen_cache.clear();
    }
    let open = &v.open;
    let hint = &mut v.next_map_hint;
    let input = next_map_hint::SelectorInput {
        ready: v.ready,
        onscreen_missing: hint.last_onscreen_missing,
        uploads_pending: hint.last_uploads_pending,
        travelling: d2r_render::map_particles::castspawn::travelling(),
        memory_pressed,
        waypoint_open,
        hovered_waypoint_dest,
        proximity: &proximity,
    };
    let reopen_cache = &mut hint.reopen_cache;
    let action = hint.selector.tick(&input, now, |dest| {
        if open.level.parse::<u16>().ok() == Some(dest) {
            return false;
        }
        if let Some(&cached) = reopen_cache.get(&dest) {
            return cached;
        }
        let cand = candidate_open(open, dest);
        let is_reopen = level_change(open, &cand) == LevelChange::Reopen;
        if reopen_cache.len() >= 256 {
            reopen_cache.clear();
        }
        reopen_cache.insert(dest, is_reopen);
        is_reopen
    });
    match action {
        next_map_hint::HintAction::None => {}
        next_map_hint::HintAction::Speculative(dest) => {
            let cand = candidate_open(&v.open, dest);
            d2r_render::world_host::next_map_warm::hint_speculative(&cand);
        }
        next_map_hint::HintAction::ClearSpeculative => {
            d2r_render::world_host::next_map_warm::clear_if_speculative();
        }
    }
}

/// How long after an item first appears a trailing drop source can still make it
/// a fresh drop (AUTHORED: the death or open packet arrives in the same server frame or just after).
pub const SERVER_DROP_DECIDE_MS: u64 = 600;

/// `AddToGround` + `OnGround` beside a fresh drop source plays the drop clip
/// (`D2R_SERVER_DROP_LATCH=0` off: the Batch 21 `ItemMode::Dropping` gate alone).
pub fn server_drop_latch_on() -> bool {
    std::env::var_os("D2R_SERVER_DROP_LATCH").is_none_or(|v| v != "0")
}

impl WorldView {
    fn record_drop_source(&mut self, pos: [f32; 2], now: std::time::Instant) {
        if self.recent_drop_sources.len() >= 32 {
            self.recent_drop_sources.remove(0);
        }
        self.recent_drop_sources.push((pos, now));
    }

    fn record_fresh_source(&mut self, pos: [f32; 2], now: std::time::Instant) {
        if self.fresh_sources.len() >= 32 {
            self.fresh_sources.remove(0);
        }
        self.fresh_sources.push((pos, now));
    }

    /// A fresh drop source within the drop-arc radius of `land` (the [`Self::nearest_drop_source`] one).
    fn fresh_source_near(&self, land: [f32; 2]) -> bool {
        self.fresh_sources.iter().any(|&(pos, _)| (pos[0] - land[0]).powi(2) + (pos[1] - land[1]).powi(2) <= 25.0 * 25.0)
    }

    fn nearest_drop_source(&self, land: [f32; 2]) -> Option<[f32; 2]> {
        self.recent_drop_sources
            .iter()
            .filter_map(|&(pos, _)| {
                let d2 = (pos[0] - land[0]).powi(2) + (pos[1] - land[1]).powi(2);
                (d2 > 0.25 && d2 <= 25.0 * 25.0).then_some((d2, pos))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, p)| p)
    }
    fn publish_ground(&mut self, sample: Option<super::GroundSample>) {
        use d2r_render::world_frame::{
            LocalGroundAssignment, LocalGroundFrame, LocalGroundLeg, LocalGroundPoseOwner,
        };
        let leg = |leg: super::GroundLeg| LocalGroundLeg {
            owner: LocalGroundAssignment { player: leg.press.player, placement_epoch: leg.press.placement_epoch,
                assignment: leg.press.assignment },
            press: leg.press.edge,
            serial: leg.serial,
        };
        self.host.set_local_ground(sample.map(|sample| LocalGroundFrame {
            confirmed: LocalGroundAssignment { player: sample.player, placement_epoch: sample.placement_epoch,
                assignment: sample.assignment },
            leg: leg(sample.accepted.leg),
            predecessor: sample.accepted.predecessor.map(leg),
            reached: sample.accepted.reached,
            pose_owner: LocalGroundPoseOwner::Ordinary,
        }));
    }

    fn hide_frame_inputs(&mut self) {
        self.host.set_whirlwind_owner(None);
        self.publish_ground(None);
        self.host.hide_warcry_recipients();
    }
}

/// The window's world state.
pub(super) enum WorldSlot {
    /// No world asked for yet (or `--ui-preview`). The session's unit and object commands stay queued in the inbox (an
    /// act load trims it, `CommandInbox::append`) for the host about to open.
    None,
    /// Loading state: the server named this world; this frame is drawn as it is and the (long, blocking) open runs at
    /// the next redraw, so the window shows its current frame meanwhile (monster item 5).
    Due(WorldIdentity),
    /// The open of this world was refused (logged); a different world is tried again. Unit and object commands are
    /// dropped.
    Failed(WorldIdentity, crate::world_pointer::ObjectInput),
    /// The open runs on its own thread ([`open_thread`]); the window keeps its own device, pumps its
    /// events and draws its frames (HUD over the cleared frame) until the thread ends.
    Opening(Opening),
    Open(WorldView),
}

impl WorldSlot {
    /// The exit's world teardown, timed (`crate::exit`): the host alone (scene, producers, finishers,
    /// world device), then the view's present plan. An open still running on its thread is left to the process end.
    pub(super) fn release(self) {
        d2r_render::world_host::next_map_warm::clear();
        match self {
            WorldSlot::Open(view) => {
                let WorldView { host, frame_presentation, legacy_target, objects, .. } = view;
                crate::exit::mark("world host drop starts");
                drop(host);
                crate::exit::mark("world host dropped");
                drop((frame_presentation, legacy_target, objects));
            }
            WorldSlot::Opening(opening) => {
                crate::exit::mark("world open still running; its thread is left to the process end");
                drop(opening);
            }
            _ => {}
        }
    }
}

/// A world open on its thread.
pub(super) struct Opening {
    object_input: crate::world_pointer::ObjectInput,
    identity: WorldIdentity,
    open: WorldOpenOptions,
    started: std::time::Instant,
    job: std::thread::JoinHandle<Result<Box<dyn GroundWorldHost + Send>, String>>,
}

/// The world open (the viewer's whole start, tens of seconds) runs off the window thread unless
/// `D2R_CLIENT_OPEN_THREAD=0` (the earlier blocking open, for comparison).
fn open_thread() -> bool {
    std::env::var("D2R_CLIENT_OPEN_THREAD").map_or(true, |v| v != "0")
}

/// Keep a ready world visible when the focus moves over a waypoint with no drawn floor.
/// Set `D2R_CLIENT_PRESENT_READY=0` to restore the former gate.
pub(super) const PRESENT_READY_ENV: &str = "D2R_CLIENT_PRESENT_READY";

/// Whether the window shows the world frame.
/// - Before this world was ready once (`WorldView::ready`: resident, avatar drawn, spawn gate open), only a frame
///   the host may present (drawn floor under the focus; resident while priming) is shown, as before. The loading
///   screen covers the rest.
/// - After that, every recorded frame is shown, also when no drawn floor lies under the focus.
///   - Walking onto the camp waypoint can leave the focus without a drawn floor indefinitely. Requiring
///     a floor on every frame would hide the world and waypoint menu behind the loading panel.
///   - The original game shows no loading screen while the hero walks in a loaded level.
///   - A travel's own screen (`castspawn::travel`) does not depend on this gate.
/// AUTHORED host policy. The first frame of each change is logged with the focus.
fn present_gate(may_present: bool, ready: bool, focus: Option<[f32; 2]>) -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static LAST: AtomicU8 = AtomicU8::new(0); // 0 unknown, 1 the host's gate, 2 shown without a floor under the focus
    let on = std::env::var(PRESENT_READY_ENV).map_or(true, |v| v.trim() != "0");
    let show = present_gate_rule(may_present, ready, on);
    let state = if show && !may_present { 2 } else { 1 };
    if LAST.swap(state, Ordering::Relaxed) != state && state == 2 {
        eprintln!("d2r-client world: no drawn floor under the focus {focus:?}; the ready world stays shown (wp2232, {PRESENT_READY_ENV}=0: the loading screen instead)");
    }
    show
}

/// Pure presentation rule used by [`present_gate`] and its tests.
fn present_gate_rule(may_present: bool, ready: bool, on: bool) -> bool {
    may_present || (on && ready)
}

// The ready-world streaming exception only applies to drawn objects.
fn hidden_door_frame(presented: bool, resident: bool, revealed: bool, waiting: bool, refused: bool) -> bool {
    presented && resident && revealed && !waiting && !refused
}

fn hidden_door_mode(shown: u8, before: Option<(u8, u64)>, current: Option<(u8, u64)>) -> bool {
    before == current && current.is_some_and(|(mode, _)| mode == shown)
}

/// DX12 presents the world swap chain into the client area. A stage can therefore record
/// the exact packet even when the decorated window was fitted to a smaller work area.
/// Ordinary play and unsupported scene sizes retain the window-based selection.
fn first_open_extent(configured: Option<[u32; 2]>, stage: Option<[u32; 2]>, window: [u32; 2]) -> Option<[u32; 2]> {
    configured
        .or_else(|| stage.filter(|&size| super::runtime_render_extent(size) == Some(size)))
        .or_else(|| super::runtime_render_extent(window))
}

/// Resolves the output extent for a world open so the 3D scene tracks the live window size even when
/// a realm stage or earlier open claimed `OUTPUT_EXTENT` at a startup size (such as `1600x900`).
fn resolve_open_extent(
    explicit: Option<[u32; 2]>,
    stage: Option<[u32; 2]>,
    window: [u32; 2],
    established: Option<[u32; 2]>,
    rebase: impl FnOnce([u32; 2]) -> bool,
) -> Option<[u32; 2]> {
    let wanted = first_open_extent(explicit, stage, window)?;
    match established {
        Some(prev) if prev != wanted => {
            if rebase(wanted) {
                Some(wanted)
            } else {
                Some(prev)
            }
        }
        _ => Some(wanted),
    }
}

/// Chooses the native swapchain size: tracks the physical window (clamped to `max_dim`) so 2D HUD/UI
/// stays crisp on any aspect ratio, while keeping explicit overrides / fixed stages locked to `scene_extent`.
fn swapchain_extent_for(window: [u32; 2], scene_extent: [u32; 2], max_dim: u32, fixed_override: bool) -> [u32; 2] {
    if fixed_override || window[0] == 0 || window[1] == 0 || max_dim == 0 {
        return scene_extent;
    }
    [window[0].min(max_dim), window[1].min(max_dim)]
}

/// Returns true when the live window diverged from the opened world or swapchain while `WorldSlot::Opening`
/// was running, so `adopt_host` should immediately seed a reconciliation resize.
fn adopt_resize_needed(opened_extent: [u32; 2], swap_extent: [u32; 2], live_window: [u32; 2], fixed_override: bool) -> bool {
    if fixed_override || live_window[0] == 0 || live_window[1] == 0 {
        return false;
    }
    super::runtime_render_extent(live_window) != Some(opened_extent) || live_window != swap_extent
}

/// Reopening the world shows a loading frame, so it is off by default. Retail resizes live on Alt+Enter.
/// The client resizes the swap chain and targets without a loading screen. Set this switch to `1` to reopen
/// the world at the new extent after a lasting resize.
const EXTENT_REOPEN_ENV: &str = "D2R_WORLD_EXTENT_REOPEN";
/// A size must hold this long before the reopen (a window drag sends many sizes).
const EXTENT_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// Off switch of the live resize (`=0`). Default on: retail resizes the world live on
/// Alt+Enter without a loading screen. Off, the opt-in reopen rule above sees the sizes instead.
const LIVE_RESIZE_ENV: &str = "D2R_LIVE_RESIZE";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ResizeController {
    Live,
    WaitingForSurface,
    Reopen,
}

fn resize_controller(live: bool, surface_ready: bool) -> ResizeController {
    match (live, surface_ready) {
        (false, _) => ResizeController::Reopen,
        (true, false) => ResizeController::WaitingForSurface,
        (true, true) => ResizeController::Live,
    }
}

fn live_resize_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var(LIVE_RESIZE_ENV).is_ok_and(|v| v.trim() == "0"))
}

/// The live resize's wanted extent after the last window size seen with the world open:
/// unchanged until that size has held for [`EXTENT_SETTLE`] (consumed then), its packet extent when that
/// differs from the open one, and none when the window came back to the open extent.
fn live_want_rule(
    seen: &mut Option<(std::time::Instant, [u32; 2])>,
    want: Option<[u32; 2]>,
    open: [u32; 2],
    now: std::time::Instant,
) -> Option<[u32; 2]> {
    let Some((at, size)) = *seen else { return want };
    if now.saturating_duration_since(at) < EXTENT_SETTLE {
        return want;
    }
    *seen = None;
    super::runtime_render_extent(size).filter(|extent| *extent != open)
}

/// Keep the native window size even when quantization leaves the packet unchanged.
fn settle_live_resize(
    controller: ResizeController,
    seen: &mut Option<(std::time::Instant, [u32; 2])>,
    window: &mut Option<[u32; 2]>,
    want: &mut Option<[u32; 2]>,
    open: [u32; 2],
    now: std::time::Instant,
) -> bool {
    if controller != ResizeController::Live {
        return false;
    }
    if let Some((at, size)) = *seen
        && now.saturating_duration_since(at) >= EXTENT_SETTLE
    {
        *window = Some(size);
    }
    *want = live_want_rule(seen, *want, open, now);
    true
}

fn drive_live_resize(
    want: Option<[u32; 2]>,
    mut request: impl FnMut(Option<[u32; 2]>) -> d2r_render::world_frame::ResizeOutput,
) -> d2r_render::world_frame::ResizeOutput {
    let output = request(want);
    // Retire a rejected generation immediately so a subsequent resize event for the same size does not stay idle.
    if want.is_some() && matches!(output, d2r_render::world_frame::ResizeOutput::Rejected(_)) {
        let _ = request(None);
    }
    output
}

/// Drives `WorldFrameHost::resize_output` once per frame (the viewer's WM1
/// controller, `map-viewer/window_resize.rs`). The host prepares the targets on a worker, reconfigures this
/// surface through the closure on a quiet queue and swaps them; a committed extent becomes the swap-chain config
/// and the view's extent. Returns true after any configuration attempt, even if restoration failed.
fn live_resize(controller: ResizeController, g: &mut super::Gfx, seen: &mut Option<(std::time::Instant, [u32; 2])>, now: std::time::Instant) -> bool {
    use d2r_render::world_frame::ResizeOutput as Out;
    let super::Gfx { surface, config, world, window, window_state, device, surface_ready, .. } = g;
    let WorldSlot::Open(v) = world else { return false };
    if v.unshowable {
        return false;
    }
    if !settle_live_resize(controller, seen, &mut v.live_window, &mut v.live_want, v.extent, now) {
        return false;
    }
    let fixed = fixed_extent_override();
    let max_dim = device.limits().max_texture_dimension_2d;
    let old = config.clone();
    let mut configured_swap = [old.width, old.height];
    let mut attempted = false;
    let target_window = v.live_window.unwrap_or_else(|| {
        let s = window_state.inner_size();
        [s.width, s.height]
    });
    let out = drive_live_resize(v.live_want, |want| {
        v.host.resize_output(want, &mut |device, extent| {
            let swap_ext = swapchain_extent_for(target_window, extent, max_dim, fixed);
            let mut next = old.clone();
            (next.width, next.height) = (swap_ext[0], swap_ext[1]);
            attempted = true;
            if super::replace_surface(
                surface_ready,
                || crate::surface::configure(surface, device, &next) || crate::surface::configure(surface, device, &next),
                || crate::surface::configure(surface, device, &old),
            ) {
                configured_swap = swap_ext;
                return Ok(());
            }
            Err(format!("the window surface was not configured at {swap_ext:?}"))
        })
    });
    match out {
        Out::Committed(extent) => {
            eprintln!("d2r-client world: live resize {:?} -> {extent:?} (swap {configured_swap:?}, window {:?})", v.extent, window_state.inner_size());
            (config.width, config.height) = (configured_swap[0], configured_swap[1]);
            v.extent = extent;
            v.open.extent = extent;
            v.aspect_blitter.release_cached();
            v.live_want = None;
            // An internal scale change can commit without touching the swap chain.
            // Keep the native window request until its aspect ratio is reconciled.
            if attempted {
                v.live_window = None;
            }
            attempted
        }
        Out::Pending => {
            window.request_redraw();
            false
        }
        Out::Rejected(_) => {
            v.live_want = None;
            v.live_window = None;
            attempted
        }
        Out::Unsupported | Out::Idle => {
            // Reconcile native swapchain size when the window changed without changing the render extent.
            if let Some(win) = v.live_window.take() {
                let desired_swap = swapchain_extent_for(win, v.extent, max_dim, fixed);
                if desired_swap != [config.width, config.height] && crate::surface::extent_valid(desired_swap[0], desired_swap[1]) {
                    let mut next = config.clone();
                    (next.width, next.height) = (desired_swap[0], desired_swap[1]);
                    if super::replace_surface(
                        surface_ready,
                        || crate::surface::configure(surface, device, &next),
                        || crate::surface::configure(surface, device, &old),
                    ) {
                        (config.width, config.height) = (desired_swap[0], desired_swap[1]);
                    }
                    return true;
                }
            }
            false
        }
    }
}

fn extent_reopen_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var(EXTENT_REOPEN_ENV).is_ok_and(|v| v.trim() == "1"))
}

/// The packet extent to reopen the world at, once the last window size seen with the world
/// open has held for [`EXTENT_SETTLE`] and its packet extent differs from the open one. Consumes the size.
fn extent_reopen(seen: &mut Option<(std::time::Instant, [u32; 2])>, open: [u32; 2], now: std::time::Instant) -> Option<[u32; 2]> {
    extent_reopen_rule(seen, open, now, extent_reopen_on())
}

fn extent_reopen_rule(seen: &mut Option<(std::time::Instant, [u32; 2])>, open: [u32; 2], now: std::time::Instant, on: bool) -> Option<[u32; 2]> {
    let (at, size) = (*seen)?;
    if now.saturating_duration_since(at) < EXTENT_SETTLE {
        return None;
    }
    *seen = None;
    if !on {
        return None;
    }
    super::runtime_render_extent(size).filter(|extent| *extent != open)
}

impl App {
    /// Opens the scene after the server confirms the act, the player's placement and level, and the difficulty.
    /// Returns true when the window was rebuilt on the host's device.
    pub(super) fn attach_world(&mut self) -> Result<bool, PresentationError> {
        install_health_hook();
        let units = self.config.world_units.clone();
        let (Some(g), Some(ui)) = (self.gfx.as_mut(), self.ui.as_ref()) else {
            return Ok(false);
        };
        if self.shared.ended() {
            d2r_render::world_host::next_map_warm::clear();
        }
        // A running open is polled each frame; a server change meanwhile is handled once it is open.
        if let WorldSlot::Opening(o) = &g.world {
            if !o.job.is_finished() {
                // Let presentation_deadline() poll at 60 Hz instead of spinning at 1,000 FPS.
                if !super::pace_loadscreen_on() {
                    g.window.request_redraw();
                }
                return Ok(false);
            }
            let WorldSlot::Opening(Opening { identity, open, started, job, object_input }) = std::mem::replace(&mut g.world, WorldSlot::None) else {
                unreachable!("checked above")
            };
            let host = job.join().unwrap_or_else(|_| Err("the open thread panicked".into()));
            eprintln!("d2r-client world: open thread ended after {:.1} s ({}, level {})", started.elapsed().as_secs_f64(), if host.is_ok() { "opened" } else { "refused" }, open.level);
            d2r_render::frame_trace::mark(format!("open level {}", open.level)); // Trace mark (timing only)
            if object_input != ui.snapshot.object_input || !object_input.live()
                || open_target(&ui.snapshot).is_none_or(|(wanted, _, _)| wanted != identity)
            {
                if !ui.snapshot.object_input.live() || open_target(&ui.snapshot).is_none() {
                    d2r_render::world_host::next_map_warm::clear();
                }
                host.and_then(|host| host.close_world()).map_err(PresentationError)?;
                self.redraw();
                return Ok(false);
            }
            return self.adopt_host(identity, open, host, object_input, started);
        }
        startup_inputs(&ui.snapshot);
        if !ui.snapshot.object_input.live() {
            d2r_render::world_host::next_map_warm::clear();
            return Ok(false);
        }
        let wanted = open_target(&ui.snapshot);
        // A stage records a fixed sequence. A desktop resize must not change its packet mid-take.
        if self.extent_resize.is_some() && crate::offline_stage::fixed_dt().is_some() {
            self.extent_resize = None;
        }
        // The live resize of the open world's targets and swap chain (default on).
        // Both controllers consume the same settled event. Leave it queued while
        // live resize waits for the current swap chain to recover.
        let controller = resize_controller(live_resize_on(), g.surface_ready);
        if live_resize(controller, g, &mut self.extent_resize, std::time::Instant::now()) {
            self.surface_healthy = false;
        }
        // Alt+Enter to a 4K fullscreen (or any lasting resize) reopens the world at the
        // window's new packet extent, through the level change's close and open (loading frame).
        let extent_reopen = match &g.world {
            WorldSlot::Open(v) if controller == ResizeController::Reopen && wanted.is_some() => {
                extent_reopen(&mut self.extent_resize, v.extent, std::time::Instant::now()).map(|e| (e, v.extent, v.identity))
            }
            _ => None,
        };
        if let Some((extent, open, identity)) = extent_reopen {
            eprintln!(
                "d2r-client world: the window extent changed {open:?} -> {extent:?}; reopening {identity:?} at it (fullscreen B, opt-in {EXTENT_REOPEN_ENV}=1)",
            );
            self.extent_reopen = Some(extent);
            return self.reopen_world(identity, None);
        }
        let mut reopen: Option<(WorldIdentity, Option<WorldOpenOptions>)> = None;
        let mut tick_hint = false;
        match &mut g.world {
            WorldSlot::Open(v) => {
                // monster HOOK (level lifecycle, module note "Level changes").
                let Some((identity, level, difficulty)) = wanted else {
                    return Ok(false);
                };
                let inputs_changed = v.object_input != ui.snapshot.object_input;
                let next = open_request(&identity, level, difficulty, v.extent);
                if !inputs_changed && !changes_scene_target(v.identity, &v.open, identity, &next) {
                    tick_hint = true;
                } else {
                    match level_change(&v.open, &next) {
                        LevelChange::Same if inputs_changed => reopen = Some((identity, Some(next))),
                        LevelChange::Same => {
                            if v.open.level != next.level {
                                eprintln!("d2r-client world: confirmed level {} in active plan {}", next.level, next.plan_level());
                            }
                            v.identity = identity;
                            v.open = next;
                            tick_hint = true;
                        }
                        LevelChange::Refused(e) => {
                            if !v.level_logged {
                                eprintln!("d2r-client world: the server loaded {identity:?}; the open world {:?} stays: {e}", v.identity);
                                let msg = format!("level_change refused: {e}");
                                d2r_client_core::diag::record(d2r_client_core::diag::Category::Portal, d2r_client_core::diag::Level::Warn, &msg);
                                emit_perf_event("portal_refused", &msg);
                                v.level_logged = true;
                            }
                            // The named world has no eligible host. Drop only its commands; a newer reset stays queued.
                            if let Some(inbox) = &units {
                                let _ = inbox.drain_scoped(&ui.snapshot.object_input, identity);
                            }
                            return Ok(false);
                        }
                        LevelChange::Reopen => reopen = Some((identity, Some(next))),
                    }
                }
            }
            WorldSlot::Failed(f, source) if source.identity() == ui.snapshot.object_input.identity() && wanted.is_none_or(|(identity, _, _)| identity == *f) => {
                // No host consumes this world's commands. A newer world's batch stays for its open.
                if let Some(inbox) = &units {
                    let _ = inbox.drain_scoped(&ui.snapshot.object_input, *f);
                }
                return Ok(false);
            }
            WorldSlot::None | WorldSlot::Due(_) | WorldSlot::Failed(..) | WorldSlot::Opening(_) => {}
        }
        if tick_hint {
            if let WorldSlot::Open(v) = &mut g.world {
                tick_next_map_hint(
                    v,
                    ui,
                    self.config.mode.waypoints_variant(),
                    [g.config.width, g.config.height],
                    g.window_state.inner_size(),
                );
            }
            return Ok(false);
        }
        if let Some((identity, next)) = reopen {
            return self.reopen_world(identity, next.as_ref());
        }
        // The reopen's extent becomes the process extent before the open reads it.
        if let Some(extent) = self.extent_reopen.take() {
            if d2r_render::world_host::extent::rebase_extent(extent) {
                eprintln!("d2r-client world: output extent rebased to {extent:?} for the reopen (fullscreen B)");
            }
        }
        let Some((identity, level, difficulty)) = wanted else {
            return Ok(false);
        };
        // When world open runs on its background thread (`open_thread()`), start it
        // immediately on the frame world inputs become ready instead of waiting 1 full loading-screen
        // render (~400 ms) behind `WorldSlot::Due` (`D2R_OPEN_IMMEDIATE=0`: legacy 1-frame defer).
        let open_immediate = (self.loading_actions.is_some() || open_thread())
            && std::env::var("D2R_OPEN_IMMEDIATE").map_or(true, |v| v.trim() != "0");
        if !open_immediate && !matches!(&g.world, WorldSlot::Due(due) if *due == identity) {
            eprintln!("d2r-client world: opening {identity:?} at the next frame (the window waits for the engine start)");
            g.window_state.sync_occluded(self.occluded);
        g.world = WorldSlot::Due(identity);
            g.window.request_redraw();
            return Ok(false);
        }
        // Track the live window size on world open (never stay locked to a startup realm/lobby size such
        // as 1600x900 when the window was resized before joining). Explicit D2R_CLIENT_WORLD_EXTENT and
        // fixed-dt offline stages still take precedence.
        #[cfg(windows)]
        let stage = crate::offline_stage::fixed_dt().and_then(|_| super::initial_placement::native_dump_size());
        #[cfg(not(windows))]
        let stage = None;
        let inner = g.window_state.inner_size();
        let window = if inner.width > 0 && inner.height > 0 {
            [inner.width, inner.height]
        } else {
            [g.config.width, g.config.height]
        };
        let Some(extent) = resolve_open_extent(
            explicit_world_extent(),
            stage,
            window,
            process_extent(),
            |wanted| {
                let rebased = d2r_render::world_host::extent::rebase_extent(wanted);
                if rebased {
                    eprintln!("d2r-client world: output extent rebased to {wanted:?} for live window {window:?}");
                }
                rebased
            },
        ) else {
            return Ok(false);
        };
        // Seed initial Render Scale from the options store when no environment override is set,
        // so the world opens directly at the user's configured scale.
        if d2r_render::world_host::extent::env_resolution_scale().is_none()
            && crate::ui::live::enabled()
            && let Ok(s) = ui.overlay.options.store.read()
        {
            let pct = s.get_i64(d2r_ui::options::store::display::ids::RESOLUTION_SCALE);
            if pct > 0 {
                d2r_render::world_host::extent::set_resolution_scale_pct(pct as u32);
            }
        }
        let open = open_request(&identity, level, difficulty, extent);
        #[cfg(d2r_world_host)]
        let ticket = if let Some(lease) = self.game_lease.as_ref() {
            let ready = CLOSING.lock().unwrap_or_else(|p| p.into_inner())
                .as_ref().is_none_or(WorldClose::is_finished);
            if !ready {
                if !super::pace_loadscreen_on() {
                    g.window.request_redraw();
                }
                return Ok(false);
            }
            join_close_for_open().map_err(PresentationError)?;
            Some(lease.world(&ui.snapshot.object_input).map_err(PresentationError)?)
        } else {
            None
        };
        #[cfg(d2r_world_host)]
        let phase = self.entry_timing.as_mut().and_then(|(_, timing)| timing.world_started());
        // The world's renderers must not take the window device's UI cache.
        if crate::ui::device_on() {
            d2r_ui::gpu::retire_device(&g.device);
        }
        let object_input = ui.snapshot.object_input.clone();
        if self.loading_actions.is_some() || open_thread() {
            let thread_input = object_input.clone();
            let request = open.clone();
            // The confirmed player position and hero (window.rs `draw`, `Gfx::world_frame`: what the window's frames
            // give).
            let prime = ui.snapshot.world_pointer.as_ref().and_then(|p| p.player).filter(|_| prime_on_open()).map(|p| Prime {
                focus: crate::world_feed::ground_hd([f32::from(p.x), f32::from(p.y)]),
                hero: ui.snapshot.world_hero.filter(|hero| hero.world == identity).map(local_hero),
                owner: ui.snapshot.hud.skill_owner.map(crate::world::SkillOwner::assignment),
                worn: ui.snapshot.local_worn.clone(),
            });
            let job = crate::worker_stack::builder("world open")
                .spawn(move || {
                    join_close_for_open()?; // the closed world's device and process plan go first
                    let open = || request.check().and_then(|()| open_host(request, prime, thread_input, #[cfg(d2r_world_host)] ticket));
                    #[cfg(d2r_world_host)]
                    if let Some(phase) = phase.as_ref() {
                        return phase.around_open(d2r_render::map_particles::castspawn::gate_generation(), open);
                    }
                    open()
                })
                .map_err(err("world open thread"))?;
            eprintln!("d2r-client world: opening {identity:?} on its thread at extent {:?} (the window keeps drawing)", open.extent);
            g.world = WorldSlot::Opening(Opening { object_input, identity, open, started: std::time::Instant::now(), job });
            g.window.request_redraw();
            return Ok(false);
        }
        let started = std::time::Instant::now();
        let host = join_close_for_open().and_then(|()| {
            let open = || open.check().and_then(|()| open_host(open.clone(), None, object_input.clone(), #[cfg(d2r_world_host)] ticket));
            #[cfg(d2r_world_host)]
            if let Some(phase) = phase.as_ref() {
                return phase.around_open(d2r_render::map_particles::castspawn::gate_generation(), open);
            }
            open()
        });
        self.adopt_host(identity, open, host, object_input, started)
    }

    /// The opened host replaces the window's own device (module note, step 2); a refused open is logged once.
    /// `started`: when this open began (the server's level change; wsk2-reload reload time, `reveal`).
    fn adopt_host(&mut self, identity: WorldIdentity, open: WorldOpenOptions, host: Result<Box<dyn GroundWorldHost + Send>, String>, object_input: crate::world_pointer::ObjectInput, started: std::time::Instant) -> Result<bool, PresentationError> {
        let Some(g) = self.gfx.as_mut() else {
            return Ok(false);
        };
        let host: Box<dyn GroundWorldHost + Send> = match host {
            Ok(host) => host,
            Err(e) => {
                d2r_render::world_host::next_map_warm::clear();
                eprintln!("d2r-client world: not opened: {e}");
                if !d2r_assets::stop::requested() {
                    d2r_client_core::diag::write_crash_report(Some("world"), &format!("the game world did not open: {e}"), None, false);
                    if self.loading_actions.is_none() {
                        crate::loadscreen::world_failed(&e);
                    }
                }
                g.world = WorldSlot::Failed(identity, object_input);
                if self.loading_actions.is_some() {
                    return Err(PresentationError(e));
                }
                return Ok(false);
            }
        };
        let extent = open.extent;
        let window = g.window.clone();
        // The client's own surface (and its swap chain) goes before the host's is made for the same window.
        if let Some(ui) = self.ui.as_mut() {
            ui.ui.hud.release_device_pass(); // The HUD pass goes with the window's device
            ui.ui.release_gpu(); // clientload HOOK (device) + clientui HOOK (the loading movie's pass)
        }
        #[cfg(d2r_world_host)]
        let retired = if let Some(lease) = self.game_lease.as_ref() {
            let g = self.gfx.take().expect("world adoption owns its loading surface");
            let key = lease.surface_key(g.window.id(), g.device_epoch).map_err(PresentationError)?;
            Some(crate::realm_ui::checked_handoff::SurfaceOwner::new(g, key).release())
        } else {
            None
        };
        self.gfx = None;
        if let Some(inbox) = &self.config.world_units {
            inbox.replay_live_world(&object_input, identity);
        }
        let world = WorldView { hero_continuity: Default::default(), waiting_echo: None, object_input, unit_overlay_lease: None, warcry_world: None, unit_overlay_slots: Default::default(), host, objects: ObjectSupply::default(), extent, live_want: None, live_window: None, unshowable: false, frame_presentation: Default::default(), aspect_blitter: Default::default(), identity, open, level_logged: false, ready: false, reveal: reveal::Reveal::opened_at(started), copy_logged: false, frame_logged: false, feed_logged: false, bestiary: Default::default(), worn_colours: None, object_positions: Default::default(), object_modes: Default::default(), recent_drop_sources: Vec::new(), fresh_sources: Vec::new(), server_drops: Default::default(), legacy: Default::default(), legacy_target: None, legacy_active: false, legacy_gate: Legacy2dGate::default(), last_hero_motion: None, last_hero_life: None, frame_item_casts: Vec::new(), last_other_players: Vec::new(), anomaly_frames: 0, anomaly_area: None, portal_missing_checks: Default::default(), portal_anomalies_logged: Default::default(), area_missing_logged: false, area_withheld_logged: false, next_map_hint: Default::default() };
        match Gfx::with_world(window, world, #[cfg(d2r_world_host)] self.game_lease.as_ref()) {
            Ok(mut gfx) => {
                gfx.window_state.sync_occluded(self.occluded);
                let unshowable = matches!(&gfx.world, WorldSlot::Open(view) if view.unshowable);
                #[cfg(d2r_world_host)]
                if let (Some(lease), Some(retired)) = (self.game_lease.as_ref(), retired) {
                    let fresh = lease.surface_key(gfx.window.id(), gfx.device_epoch).map_err(PresentationError)?;
                    self.surface_replacements.push((retired, fresh));
                }
                let cur = gfx.window_state.inner_size();
                if adopt_resize_needed(extent, [gfx.config.width, gfx.config.height], [cur.width, cur.height], fixed_extent_override()) {
                    let settled = std::time::Instant::now().checked_sub(EXTENT_SETTLE).unwrap_or_else(std::time::Instant::now);
                    self.extent_resize = Some((settled, [cur.width, cur.height]));
                    gfx.window.request_redraw();
                }
                self.surface_healthy = false;
                self.gfx = Some(gfx);
                if self.loading_actions.is_some() && unshowable {
                    return Err(PresentationError("the attached world cannot present to the realm window".into()));
                }
                #[cfg(d2r_world_host)]
                if let Some((_, timing)) = self.entry_timing.as_mut() {
                    timing.world_adopted();
                }
                Ok(true)
            }
            Err((error, view)) => {
                d2r_render::world_host::next_map_warm::clear();
                drop((view.frame_presentation, view.legacy_target));
                close(view.host, view.identity, self.loading_actions.is_some());
                Err(error)
            }
        }
    }

    /// Closes the open world for the server's next
    /// confirmed `identity` and rebuilds the window on its own device in the loading state; the ordinary open runs at
    /// the next redraw. `true`: the window was rebuilt in this call.
    fn reopen_world(&mut self, identity: WorldIdentity, next: Option<&WorldOpenOptions>) -> Result<bool, PresentationError> {
        let Some(Gfx { window, surface, device, queue, renderer, world, device_epoch: _surface_epoch, .. }) = self.gfx.take() else {
            return Ok(false);
        };
        // Overlap next-map CPU plan/biome warm with outgoing WorldScene::close().
        if let Some(next) = next {
            d2r_render::world_host::next_map_warm::promote_or_start(next);
        } else {
            d2r_render::world_host::next_map_warm::clear();
        }
        d2r_render::world_host::frame_end::wait();
        // The window's swap chain, UI renderer and device handles go before the host releases its device.
        if let Some(ui) = self.ui.as_mut() {
            ui.ui.hud.release_device_pass(); // The HUD pass holds objects of the world's device
            ui.ui.release_gpu(); // clientload HOOK (device) + clientui HOOK (the loading movie's pass): movie, automap and recorder objects too
        }
        // The reopened window's renderer must not take the world device's UI cache
        // (the closing host still holds it).
        if crate::ui::device_on() {
            let n = d2r_ui::gpu::retire_device(&device);
            eprintln!("d2r-client world: {n} UI texture cache(s) of the closed world device retired (device)");
        }
        #[cfg(d2r_world_host)]
        let retired = if let Some(lease) = self.game_lease.as_ref() {
            let key = lease.surface_key(window.id(), _surface_epoch).map_err(PresentationError)?;
            Some(crate::realm_ui::checked_handoff::SurfaceOwner::new((renderer, surface, queue, device), key).release())
        } else {
            drop((renderer, surface, queue, device));
            None
        };
        #[cfg(not(d2r_world_host))]
        drop((renderer, surface, queue, device));
        if let WorldSlot::Open(WorldView { host, frame_presentation, legacy_target, identity: closed, .. }) = world {
            drop((frame_presentation, legacy_target));
            eprintln!("d2r-client world: the server loaded {identity:?}; closing {closed:?} and opening it at the next frame");
            close(host, closed, self.loading_actions.is_some());
        }
        // Clear readiness before a cast script can start. Wait for the new world and its avatar.
        if let Some(feed) = self.config.world_casts.as_ref() {
            feed.set_ready(false);
        }
        #[cfg(d2r_world_host)]
        let mut g = if let Some(lease) = self.game_lease.as_ref() {
            Gfx::new_leased(window, lease)?
        } else {
            Gfx::new(window)?
        };
        #[cfg(not(d2r_world_host))]
        let mut g = Gfx::new(window)?;
        #[cfg(d2r_world_host)]
        if let (Some(lease), Some(retired)) = (self.game_lease.as_ref(), retired) {
            let fresh = lease.surface_key(g.window.id(), g.device_epoch).map_err(PresentationError)?;
            self.surface_replacements.push((retired, fresh));
        }
        g.window_state.sync_occluded(self.occluded);
        g.world = WorldSlot::Due(identity);
        g.window.request_redraw();
        self.surface_healthy = false;
        self.gfx = Some(g);
        Ok(true)
    }
}

/// The close of the world a level change left, while it runs on its thread.
static CLOSING: std::sync::Mutex<Option<WorldClose>> = std::sync::Mutex::new(None);

pub(super) enum WorldClose {
    Running(std::thread::JoinHandle<Result<(), String>>),
    Finished(Result<(), String>),
}

impl WorldClose {
    fn start(name: &str, work: impl FnOnce() -> Result<(), String> + Send + 'static) -> Self {
        // Retain the work when the OS refuses to create the worker.
        let retained = Arc::new(std::sync::Mutex::new(Some(work)));
        let on_thread = retained.clone();
        let take = |slot: &std::sync::Mutex<Option<_>>| {
            slot.lock().unwrap_or_else(|p| p.into_inner()).take().expect("world close owns its work")
        };
        match crate::worker_stack::builder(name).spawn(move || {
            let work = take(&on_thread);
            work()
        }) {
            Ok(job) => Self::Running(job),
            Err(e) => {
                eprintln!("d2r-client world: close thread unavailable, closing on the owner: {e}");
                let work = take(&retained);
                Self::Finished(work())
            }
        }
    }

    #[cfg(d2r_world_host)]
    pub(super) fn is_finished(&self) -> bool {
        match self {
            Self::Running(job) => job.is_finished(),
            Self::Finished(_) => true,
        }
    }

    pub(super) fn join(self) -> Result<(), String> {
        match self {
            Self::Running(job) => job.join().unwrap_or_else(|_| Err("world close thread panicked".into())),
            Self::Finished(result) => result,
        }
    }
}

/// Closes a world at a level change. The close (drain, producers stopped, scene and
/// device dropped, process plan forgotten: 1-2 s on the test host) runs on its own thread, so the window keeps
/// drawing its loading frame; the next open joins it first ([`join_close`]). `D2R_CLIENT_CLOSE_THREAD=0`:
/// closed on the window thread, as before.
fn close(host: Box<dyn GroundWorldHost + Send>, closed: WorldIdentity, attached: bool) {
    let t0 = std::time::Instant::now();
    let previous = CLOSING.lock().unwrap_or_else(|p| p.into_inner()).take();
    let close = move || {
        let prior = previous.map_or(Ok(()), WorldClose::join);
        let result = host.close_world();
        eprintln!("d2r-client world: closed {closed:?} in {:.0} ms (close)", t0.elapsed().as_secs_f64() * 1e3);
        prior.and(result)
    };
    let job = if !attached && std::env::var("D2R_CLIENT_CLOSE_THREAD").is_ok_and(|v| v.trim() == "0") {
        WorldClose::Finished(close())
    } else {
        WorldClose::start("world close", close)
    };
    *CLOSING.lock().unwrap_or_else(|p| p.into_inner()) = Some(job);
}

/// Waits for a level change's close, if one runs.
fn join_close() -> Result<(), String> {
    let job = CLOSING.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(job) = job {
        let t0 = std::time::Instant::now();
        let result = job.join();
        eprintln!("d2r-client world: waited {:.0} ms for the closed world (close)", t0.elapsed().as_secs_f64() * 1e3);
        result
    } else {
        Ok(())
    }
}

/// Join the previous world's close before opening the next one. Log close errors and continue, since a failure
/// in the old world would otherwise block travel indefinitely. `D2R_CLIENT_CLOSE_REFUSES=1` restores
/// the previous behavior of refusing to open on close errors.
fn join_close_for_open() -> Result<(), String> {
    match join_close() {
        Err(e) if !close_refuses(std::env::var("D2R_CLIENT_CLOSE_REFUSES").ok().as_deref()) => {
            eprintln!("d2r-client world: the closed world reported: {e}; the next world opens anyway (D2R_CLIENT_CLOSE_REFUSES=1: refused)");
            Ok(())
        }
        other => other,
    }
}

/// bug 2: `D2R_CLIENT_CLOSE_REFUSES=1` keeps the former refusal; anything else opens anyway.
fn close_refuses(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// PERF.initial-load-shutdown: a native close of the realm window ends the process. The attached drain joined a
/// world open still running on its thread, so a close during the initial load waited for the whole load (tens of
/// seconds) before the window session could quit. After [`leave_open_to_exit`] the drain stops waiting for that
/// open and leaves its thread to the process end, as the standalone route does ([`WorldSlot::release`]). An open
/// that has already finished is still joined and closed. `D2R_EXIT_LEAVES_OPEN=0` keeps waiting (former
/// behaviour).
#[cfg_attr(not(windows), allow(dead_code))]
static EXIT_LEAVES_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How often a drain checks a running open and the native close.
#[cfg_attr(not(windows), allow(dead_code))]
const OPENER_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// The native close ends the process: a drain no longer waits for a running world open.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn leave_open_to_exit() {
    if leaves_open_on(std::env::var("D2R_EXIT_LEAVES_OPEN").ok().as_deref()) {
        EXIT_LEAVES_OPEN.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn leaves_open_on(value: Option<&str>) -> bool {
    value.map_or(true, |v| v.trim() != "0")
}

/// Joins an open thread once it has finished. When `abandon` turns true first, the still-running open is handed
/// back unjoined (`Err`); dropping it detaches the thread.
#[cfg_attr(not(windows), allow(dead_code))]
fn reap_opener<T>(
    job: std::thread::JoinHandle<T>, abandon: impl Fn() -> bool, poll: std::time::Duration,
) -> Result<std::thread::Result<T>, std::thread::JoinHandle<T>> {
    loop {
        if job.is_finished() {
            return Ok(job.join());
        }
        if abandon() {
            return Err(job);
        }
        std::thread::sleep(poll);
    }
}

#[cfg(d2r_world_host)]
pub(super) fn attached_scene_idle() -> bool {
    CLOSING.lock().unwrap_or_else(|p| p.into_inner()).is_none()
        && !d2r_render::world_host::generated::plan_open()
}

impl WorldSlot {
    #[cfg(d2r_world_host)]
    pub(super) fn closing_scope(&self) -> Option<crate::realm_ui::game_lease::WorldScope> {
        use crate::realm_ui::game_lease::WorldScope;
        match self {
            Self::Open(world) => Some(WorldScope { identity: world.identity, source: world.object_input.clone() }),
            Self::Opening(world) => Some(WorldScope { identity: world.identity, source: world.object_input.clone() }),
            _ => None,
        }
    }

    /// Only the thread-safe host or the owned opener crosses onto the drain worker.
    #[cfg(d2r_world_host)]
    pub(super) fn drain_attachment(self) -> WorldClose {
        d2r_render::world_host::next_map_warm::clear();
        let owner = std::thread::current().id();
        let (host, opener) = match self {
            Self::Open(WorldView { host, frame_presentation, legacy_target, .. }) => {
                drop((frame_presentation, legacy_target));
                (Some(host), None)
            }
            Self::Opening(Opening { job, .. }) => (None, Some(job)),
            _ => (None, None),
        };
        WorldClose::start("world attached drain", move || {
            // An opener joins the earlier close itself before it opens a plan. Reap it first.
            let host = match opener {
                Some(job) => match reap_opener(job, || EXIT_LEAVES_OPEN.load(std::sync::atomic::Ordering::SeqCst), OPENER_POLL) {
                    Ok(joined) => joined.unwrap_or_else(|_| Err("world open thread panicked".into())).map(Some),
                    Err(_running) => {
                        // PERF.initial-load-shutdown: the process ends; the open's thread goes with it.
                        crate::exit::mark("attached drain: the native close leaves the running world open to the process end");
                        return Ok(());
                    }
                },
                None => Ok(host),
            };
            let earlier = join_close();
            let closed = host.and_then(|host| host.map_or(Ok(()), |host| host.close_world()));
            drain_room_jobs(&ACT1_ROOMS, owner, || EXIT_LEAVES_OPEN.load(std::sync::atomic::Ordering::SeqCst));
            let idle = attached_scene_idle().then_some(()).ok_or_else(|| "world plan still open after attachment drain".to_owned());
            earlier.and(closed).and(idle)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorldPresentChoice {
    Default,
    Override(wgpu::PresentMode),
    Unsupported(wgpu::PresentMode),
}

impl WorldPresentChoice {
    fn mode(self) -> wgpu::PresentMode {
        match self {
            Self::Override(mode) => mode,
            Self::Default | Self::Unsupported(_) => wgpu::PresentMode::Fifo,
        }
    }
}

fn resolve_world_present_mode(
    ov: Option<crate::display::PresentModeOverride>,
    supported: &[wgpu::PresentMode],
) -> WorldPresentChoice {
    let Some(ov) = ov else {
        return WorldPresentChoice::Default;
    };
    match ov.resolve(supported) {
        Ok(mode) => WorldPresentChoice::Override(mode),
        Err(wanted) => WorldPresentChoice::Unsupported(wanted),
    }
}

#[cfg(test)]
fn select_world_present_mode(env_override: Option<&str>, supported: &[wgpu::PresentMode]) -> WorldPresentChoice {
    resolve_world_present_mode(crate::display::PresentModeOverride::parse(env_override), supported)
}

/// `D2R_CLIENT_PRESENT_MODE=immediate|mailbox|novsync|fifo|vsync` overrides the world window present mode when offered; unset: `Fifo`.
fn present_mode(caps: &wgpu::SurfaceCapabilities) -> wgpu::PresentMode {
    let choice = resolve_world_present_mode(crate::display::present_mode_override(), &caps.present_modes);
    match choice {
        WorldPresentChoice::Default => {}
        WorldPresentChoice::Override(wanted) => {
            eprintln!("d2r-client world: present mode {wanted:?} (D2R_CLIENT_PRESENT_MODE)");
        }
        WorldPresentChoice::Unsupported(wanted) => {
            eprintln!("d2r-client world: present mode {wanted:?} not offered ({:?}); Fifo", caps.present_modes);
        }
    }
    choice.mode()
}

pub(super) struct CopiedScene {
    pub frame: u64,
    pub sample: u64,
    pub body_owner: Option<(u32, u64)>,
    pub npc_ticket_and_source: Option<(u64, u64)>,
    pub world: WorldIdentity,
    pub confirmed_hero: Option<(u32, [u16; 2])>,
    pub source: crate::world_pointer::ObjectInput,
    pub surface_image: u64,
}

/// Checked, process-local serials for observed copied images and returned presentations.
pub(super) fn diagnostic_ordinal(next: &std::sync::atomic::AtomicU64) -> Option<u64> {
    use std::sync::atomic::Ordering;
    next.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()
}

pub(super) struct WorldDraw {
    pub copied_scene: Option<CopiedScene>,
    pub settlement_sample: Option<(u64, u64, bool)>,
    pub bounds: Option<FrameBounds>,
    pub body_frame: Option<diag::CopiedFrame>,
    pub war_cry_travel: Option<crate::casts::WarCryTravel>,
    #[cfg(d2r_world_host)]
    pub entry_ready: Option<(u64, bool)>,
    /// The loading screen may end on this frame (`reveal`): the world was revealed on a complete frame.
    pub revealed: bool,
    pub telemetry: Option<d2r_render::world_frame::WorldFrameTelemetry>,
}

// Reveal timeout uncovers the world even if the player avatar look is withheld.
fn hd_avatar_ready(player_ready: bool, reveal_how: Option<reveal::How>) -> bool {
    player_ready || reveal_how == Some(reveal::How::TimedOut)
}

impl Gfx {
    pub fn legacy_ui_mode(&self) -> Option<d2r_ui::assets::UiMode> {
        let WorldSlot::Open(world) = &self.world else { return None };
        Some(world_ui_mode(world.legacy_active, world.legacy.last_ui_viewport()))
    }

    pub(super) fn legacy_bridge(&self) -> Option<&super::legacy::LegacyClientBridge> {
        let WorldSlot::Open(world) = &self.world else { return None };
        world.legacy_active.then_some(&world.legacy)
    }

    #[allow(dead_code)]
    pub(crate) fn set_legacy_aspect(&mut self, aspect: d2r_render::d2r_legacy::blit::LegacyAspectMode) {
        if let WorldSlot::Open(world) = &mut self.world {
            world.legacy.set_aspect(aspect);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn clear_legacy_aspect_override(&mut self) {
        if let WorldSlot::Open(world) = &mut self.world {
            world.legacy.clear_aspect_override();
        }
    }

    pub(super) fn player_busy(&self) -> bool {
        matches!(&self.world, WorldSlot::Open(world) if world.host.player_busy())
    }

    /// Lets the next world frame end on the submit thread.
    pub(super) fn allow_late_end(&mut self, allowed: bool) {
        if let WorldSlot::Open(world) = &mut self.world {
            world.host.allow_late_end(allowed);
        }
    }
    pub(super) fn end_open(&self) -> bool {
        matches!(&self.world, WorldSlot::Open(world) if world.host.end_open())
    }
    /// Submits the open world frame, then `ui`, then runs `after` on the submit thread.
    pub(super) fn hand_over(&mut self, ui: wgpu::CommandEncoder, after: impl FnOnce(&wgpu::Queue) + Send + 'static) -> Result<(), super::PresentationError> {
        let WorldSlot::Open(world) = &mut self.world else { return Ok(()) };
        world.host.hand_over(ui, Box::new(after)).map_err(frame_end_failed)
    }
    /// Waits until the last world frame is submitted and presented. An error is final: this world draws no more frames.
    pub(super) fn settle_end(&mut self) -> Result<(), super::PresentationError> {
        let WorldSlot::Open(world) = &mut self.world else { return Ok(()) };
        world.host.settle_end().map_err(frame_end_failed)
    }

    pub(super) fn has_open_world(&self) -> bool {
        matches!(self.world, WorldSlot::Open(_))
    }

    pub(super) fn attached_world_ready(&self) -> bool {
        matches!(
            &self.world,
            WorldSlot::Open(view) if hd_avatar_ready(view.host.player_ready(), view.reveal.how()) || (view.legacy_active && view.ready)
        ) && !crate::ui::spawn_waiting()
    }

    /// Returns the active classic 2D [`d2r_ui::legacy_assets::LegacyViewport`] from the last
    /// presented Legacy 2D frame so Legacy 2D UI aligns 1:1 with the classic world blit rect.
    pub(super) fn legacy_viewport(
        &self,
        extent: [u32; 2],
    ) -> Option<d2r_ui::legacy_assets::LegacyViewport> {
        match &self.world {
            WorldSlot::Open(view) if view.legacy_active => view.legacy.active_viewport(extent),
            _ => None,
        }
    }

    pub(super) fn ground_cast_target(&self, pixel: [f32; 2], extent: [u32; 2]) -> Option<Position> {
        let WorldSlot::Open(world) = &self.world else { return None };
        if world.legacy_active {
            return world.legacy.screen_to_world_pos(pixel, extent);
        }
        let scene_px = map_swap_point_to_scene(pixel, world.extent, extent)?;
        let [x, y] = world.host.ground_target(scene_px, world.extent)?;
        Some(Position { x, y })
    }

    pub(super) fn exact_objects(
        &self,
        bounds: &mut FrameBounds,
        pointer: &crate::world_pointer::PointerSnapshot,
        cursors: &[[f32; 2]],
    ) {
        let WorldSlot::Open(world) = &self.world else { return };
        if world.legacy_active {
            return;
        }
        let to = [self.config.width, self.config.height];
        let one = |key| move |k: crate::stash_pick::ObjectKey| k.supplier_key() == Some(key);
        super::super::world_view::exact_objects(
            &mut bounds.objects,
            |key| pointer.objects.iter().any(|o| one(key)(o.key)),
            |key| pointer.classic_select.iter().any(|c| one(key)(c.key)),
            cursors,
            super::hand::active(),
            |key| {
                let own = world.host.exact_object_box(key)?;
                Some(own.map(|r| map_scene_rect_to_swap(r, world.extent, to)))
            },
        );
    }

    pub(super) fn external_cursor_hits(&self, pixel: [f32; 2], extent: [u32; 2]) -> Option<Vec<crate::monster_view::ActorKey>> {
        let WorldSlot::Open(world) = &self.world else { return None };
        if world.legacy_active {
            return Some(
                world
                    .legacy
                    .cursor_hits_units(pixel)
                    .into_iter()
                    .filter_map(super::super::world_view::actor_of_supplier)
                    .collect(),
            );
        }
        let scene_px = map_swap_point_to_scene(pixel, world.extent, extent)?;
        Some(world.host.external_cursor_hits(scene_px, world.extent)?
            .into_iter().filter_map(super::super::world_view::actor_of_supplier).collect())
    }

    pub(super) fn read_npc_body(
        &self, identity: Option<WorldIdentity>, source: &crate::world_pointer::ObjectInput, q: diag::Query,
    ) -> Option<(FrameTicket, Readout)> {
        let WorldSlot::Open(world) = &self.world else { return None };
        if identity != Some(world.identity) || source != &world.object_input || !source.live() {
            return None;
        }
        let diag::NativeFrame { ticket, frame, extent, vp } = q.native;
        world.host.external_body_at(
            ExternalBodyFrame { ticket, frame, extent, vp }, q.supplier, q.owner.id.0, q.owner.spawn, q.pixel,
        )
    }

    pub(super) fn ground_walk_target(&self, pixel: [f32; 2], extent: [u32; 2], press: Option<super::ground_query::QueryPress>) -> Option<Position> {
        let WorldSlot::Open(world) = &self.world else {
            if let Some(p) = press { p.skipped("world-slot-not-open"); }
            return None;
        };
        if world.legacy_active {
            let [x, y] = super::ground_query::query(press, || {
                world.legacy.screen_to_world_pos(pixel, extent).map(|p| [p.x, p.y])
            })?;
            return Some(Position { x, y });
        }
        let Some(scene_px) = map_swap_point_to_scene(pixel, world.extent, extent) else {
            if let Some(p) = press { p.skipped("outside-world-viewport"); }
            return None;
        };
        let [x, y] = super::ground_query::query(press, || world.host.walk_target(scene_px, world.extent))?;
        Some(Position { x, y })
    }

    /// The host's answer for a human click
    /// (`WorldFrameHost::click_end`): Some(Some(end)) send the local path's end, Some(None) send nothing, None
    /// send the cursor point.
    pub(super) fn click_end(&self, from: Position, click: Position) -> Option<Option<Position>> {
        let WorldSlot::Open(world) = &self.world else {
            return None;
        };
        Some(world.host.click_end([from.x, from.y], [click.x, click.y])?.map(|[x, y]| Position { x, y }))
    }

    /// The host's walk route (`WorldFrameHost::walk_route`).
    pub(super) fn hand_route(&self, from: [u16; 2], to: [u16; 2]) -> Option<Vec<[u16; 2]>> {
        let WorldSlot::Open(world) = &self.world else { return None };
        world.host.walk_route(from, to)
    }

    /// The host's plan collision for Play's movement lane (`WorldFrameHost::walk_planner`).
    pub(super) fn walk_planner(&self) -> Option<d2r_game::click_path::WalkPlanner> {
        let WorldSlot::Open(world) = &self.world else { return None };
        world.host.walk_planner()
    }

    /// The cursor's sub-tile on the plane at the hero's floor height
    /// (`WorldFrameHost::walk_plane_target`), for a held walk without frame bounds or off the terrain.
    pub(super) fn walk_plane_target(&self, pixel: [f32; 2], extent: [u32; 2], hero: Position) -> Option<Position> {
        let WorldSlot::Open(world) = &self.world else { return None };
        if world.legacy_active {
            return world.legacy.screen_to_world_pos(pixel, extent);
        }
        let scene_px = map_swap_point_to_scene(pixel, world.extent, extent)?;
        let [x, y] = world.host.walk_plane_target(scene_px, world.extent, [hero.x, hero.y])?;
        Some(Position { x, y })
    }

    /// Play's plan collision with the server's objects (`WorldFrameHost::set_walk_objects`).
    pub(super) fn set_walk_objects(&self, stamped: Option<d2r_game::click_path::WalkPlanner>) {
        if let WorldSlot::Open(world) = &self.world {
            world.host.set_walk_objects(stamped);
        }
    }

    /// Keep the route planner's completion result through act-coordinate conversion.
    pub(super) fn click_ground_route(&self, from: Position, click: Position) -> Option<Option<super::move_input::GroundEndpoint>> {
        let WorldSlot::Open(world) = &self.world else { return None };
        Some(world.host.click_route([from.x, from.y], [click.x, click.y])?.map(|plan| {
            let [x, y] = plan.end;
            super::move_input::GroundEndpoint { end: Position { x, y }, reached: plan.reached, detour: plan.detour }
        }))
    }

    /// The window on the world host's device (module note, step 2).
    fn with_world(window: Arc<Window>, mut world: WorldView,
        #[cfg(d2r_world_host)] lease: Option<&crate::realm_ui::game_lease::GameLease>,
    ) -> Result<Self, (PresentationError, WorldView)> {
        install_health_hook();
        let surface_parts = (|| -> Result<_, PresentationError> {
            let (instance, device, queue) = world.host.device();
            let (instance, device, queue) = (instance.clone(), device.clone(), queue.clone());
            let surface = instance.create_surface(window.clone()).map_err(err("world surface"))?;
            let standalone_adapter = || pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: Some(&surface),
                apply_limit_buckets: false,
            }))
            .map_err(err("world surface adapter"));
            #[cfg(d2r_world_host)]
            let adapter = if let Some(lease) = lease {
                let gpu = lease.gpu();
                gpu.check_health().map_err(PresentationError)?;
                if device != *gpu.device() || queue != *gpu.queue() {
                    return Err(PresentationError("adopted world did not use the authorized app device and queue".into()));
                }
                gpu.adapter().clone()
            } else {
                standalone_adapter()?
            };
            #[cfg(not(d2r_world_host))]
            let adapter = standalone_adapter()?;
            let (shown, drawn) = (adapter.get_info(), device.adapter_info());
            d2r_client_core::diag::update_context(|ctx| {
                ctx.gpu_adapter = drawn.name.clone();
                ctx.gpu_backend = format!("{:?}", drawn.backend);
            });
            if shown.name != drawn.name || shown.backend != drawn.backend {
                return Err(PresentationError(format!(
                    "world: the surface adapter {} ({:?}) is not the world device's {} ({:?})",
                    shown.name, shown.backend, drawn.name, drawn.backend
                )));
            }
            // Format and extent from the plan. The swap chain is at the open extent, not the current
            // window size, so a resize between open and here cannot break the copy.
            let caps = surface.get_capabilities(&adapter);
            let plan = display_hdr::host_present(&caps, None, world.host.presentation(), world.extent);
            if let Some(refusal) = plan.refusal {
                eprintln!("d2r-client world: the world frame cannot be shown on this surface: {refusal:?} (UI only)");
                world.unshowable = true;
            }
            let inner = window.inner_size();
            let swap_ext = swapchain_extent_for(
                [inner.width, inner.height],
                plan.extent,
                device.limits().max_texture_dimension_2d,
                fixed_extent_override(),
            );
            let mut config = surface
                .get_default_config(&adapter, swap_ext[0], swap_ext[1])
                .ok_or_else(|| PresentationError("the window surface does not support the world adapter".into()))?;
            config.format = plan.choice.format;
            config.color_space = plan.choice.color_space;
            config.desired_maximum_frame_latency = crate::surface::frame_latency_for_window(&window, config.desired_maximum_frame_latency);
            if drawn.backend != wgpu::Backend::Dx12 {
                window.set_resizable(false); // a Vulkan swap chain must match the window (viewer fixed_frame)
            }
            // The copy route needs COPY_DST; the draw routes render into the swap image (default usage).
            if plan.route == Some(display_hdr::PresentRoute::Copy) {
                config.usage |= wgpu::TextureUsages::COPY_DST;
            }
            config.present_mode = present_mode(&caps);
            // Preserve COPY_SRC on the world surface for the recorder and scripted UI frames.
            config.usage |= crate::ui::recorder::SURFACE_USAGE & caps.usages;
            // The world's loader threads still submit when its first surface is configured; the
            // plain call failed in 1 launch of 5 and left the device's health marked for the whole run (surface).
            if !crate::surface::configure(&surface, &device, &config) && !crate::surface::configure(&surface, &device, &config) {
                return Err(PresentationError("the world surface was not configured: loader threads kept the GPU queue busy".into()));
            }
            let device_epoch = crate::ui::hud::next_device_epoch(); // Also the UI texture cache's key
            let renderer = d2r_ui::gpu::Renderer::with_epoch(&device, &queue, config.format, device_epoch);
            Ok((surface, device, queue, config, renderer, device_epoch))
        })();
        match surface_parts {
            Ok((surface, device, queue, config, renderer, device_epoch)) => {
                let window_state = crate::display::CachedWindowState::from_window(&window);
                Ok(Self { window, window_state, surface, device, queue, config, surface_ready: true, renderer, device_epoch, world: WorldSlot::Open(world) })
            }
            Err(error) => Err((error, world)),
        }
    }

    /// The local player's confirmed class (the host loads its avatar once) and the casts play sent
    /// since the last frame (`crate::casts::CastFeed`), each at its target's HD ground (`world_feed::ground_hd`).
    /// A cast the host refuses (no avatar yet, another class) is logged.
    /// The local hero's walk / run / neutral mode and clip rate of this frame
    /// (`play::movement::MovementView::locomotion_at`); drawing only, the server owns the position.
    pub(super) fn set_motion(&mut self, motion: Option<d2r_render::locomotion::HeroMotion>) {
        if let WorldSlot::Open(world) = &mut self.world {
            world.last_hero_motion = motion;
            world.host.set_local_motion(motion);
        }
    }
    /// The local player's worn items (`play::movement::others::worn_of`; drawing only).
    pub(super) fn set_local_worn(&mut self, worn: Option<Vec<(String, String)>>) {
        if let WorldSlot::Open(world) = &mut self.world {
            world.legacy.set_local_worn(worn.clone());
            world.host.set_local_worn(worn);
        }
    }
    /// Live confirmed `states.txt` state IDs for all known units (`WireView::unit_states`),
    /// forwarded to classic 2D Legacy mode for auras, curses, shrines, and body/weapon tints.
    pub(super) fn set_legacy_unit_states(&mut self, states: &[((u8, u32), Vec<u16>)]) {
        if let WorldSlot::Open(world) = &mut self.world {
            world.legacy.sync_unit_states(states);
        }
    }
    /// The drawn players' worn colour inputs (`crate::worn_colour`; drawing only). The
    /// world gets a new map only when the snapshot's changed.
    pub(super) fn set_worn_colours(&mut self, colours: Option<&std::sync::Arc<crate::worn_colour::WornColours>>) {
        use d2r_render::equip::colour::{ColourItem, Quality};
        let (Some(colours), WorldSlot::Open(world)) = (colours, &mut self.world) else { return };
        if world.worn_colours.as_ref().is_none_or(|(k, _)| !std::sync::Arc::ptr_eq(k, colours)) {
            let map: std::collections::BTreeMap<u32, Vec<(String, ColourItem)>> = colours.iter().map(|(id, worn)| (*id, worn.iter().map(|(loc, c)| (loc.clone(), ColourItem {
                code: c.code.clone(), quality: c.quality.and_then(Quality::from_wire), quality_row: c.quality_row,
                prefixes: c.prefixes.clone(), suffixes: c.suffixes.clone(), auto_affix: c.auto_affix, first_socket: c.first_socket.clone(),
                unit_states: c.unit_states.clone(), // The holder's colour states
                ethereal: c.ethereal, // Ethereal weapons and shields drawn see-through
            })).collect())).collect();
            let map = std::sync::Arc::new(map);
            world.worn_colours = Some((colours.clone(), map.clone()));
            world.legacy.set_worn_colours(map.clone());
            world.host.set_worn_colours(map);
        }
    }
    /// The local player's life when not alive (`MovementView::life`; drawing only).
    pub(super) fn set_local_down(&mut self, life: Option<crate::play::movement::LifeState>) {
        use crate::play::movement::LifeState;
        use d2r_render::world_frame::OtherPlayerPose;
        let down = match life {
            Some(LifeState::Dying) => Some(OtherPlayerPose::Death),
            Some(LifeState::Dead | LifeState::Resurrecting) => Some(OtherPlayerPose::Dead),
            Some(LifeState::Alive) | None => None,
        };
        if let WorldSlot::Open(world) = &mut self.world {
            world.last_hero_life = life;
            world.host.set_local_down(down);
        }
    }
    /// Every other player unit of this frame (`play::movement::others`; drawing only).
    pub(super) fn set_others(&mut self, players: Vec<d2r_render::world_frame::OtherPlayer>) {
        if let WorldSlot::Open(world) = &mut self.world {
            world.last_other_players = players.clone();
            world.host.set_other_players(players);
        }
    }
    pub(super) fn fitted_whirlwind(&self) -> Option<d2r_render::world_frame::whirlwind::Resident> {
        let WorldSlot::Open(world) = &self.world else { return None };
        world.host.fitted_whirlwind()
    }

    pub(super) fn feed_casts(
        &mut self,
        feed: Option<&crate::casts::CastFeed>,
        hero: Option<crate::connected_movement::ConfirmedHero>,
        owner: Option<crate::world::SkillOwner>,
        alive: bool,
        placement: Option<u64>,
        worn: Option<&[(String, String)]>,
        worn_revision: u64,
        moving: bool,
    ) {
        let Some(feed) = feed else {
            if let WorldSlot::Open(world) = &mut self.world {
                world.waiting_echo = None;
                world.frame_item_casts.clear();
            }
            return;
        };
        // No open world (closed for a reopen, failed, loading): the cast script waits; nothing is presented.
        let WorldSlot::Open(world) = &mut self.world else {
            feed.set_ready(false);
            // A cast sent meanwhile would play late in the next world: dropped (as `cast` drops casts sent
            // before the avatar is resident).
            feed.publish_fitted(None);
            let (_, dropped) = feed.take();
            for c in dropped {
                eprintln!("d2r-client world: cast {} not presented (no open world)", c.skill);
            }
            feed.take_state_ends();
            feed.take_hydra();
            feed.take_skill_events();
            feed.take_druid(None);
            feed.drain_item_casts(|c| eprintln!("d2r-client world: item cast {} not presented (no open world)", c.skill));
            return;
        };
        // Publish membership before any cast. A request or a pose never starts a
        // connected ticker. The offline effect stage has no server state feed.
        if crate::offline_stage::fixed_dt().is_none() {
            let local = hero.filter(|h| alive && h.world == world.identity)
                .and_then(|h| Some((h.player, owner?.generation_for(h.player)?)));
            world.host.set_druid_states(feed.take_druid(local));
        }
        world.frame_item_casts.clear();
        let staged = hero.filter(|h| alive && h.world == world.identity)
            .and_then(|h| owner.filter(|o| o.generation_for(h.player).is_some()));
        feed.drain_item_casts(|cast| world.frame_item_casts.push((cast, staged)));
        let local_war_cry_owner = hero.filter(|hero| alive && hero.class == 4 && hero.world == world.identity)
            .and_then(|hero| Some(d2r_render::world_frame::LocalWarCryOwner {
                player: hero.player,
                assignment: owner?.generation_for(hero.player)?,
            }));
        world.host.set_local_war_cry_owner(local_war_cry_owner);
        use crate::casts::CastEvent;
        let (class, scope, events) = feed.take_ordered();
        let world_key = u64::from(world.identity.seed) << 24 | u64::from(world.identity.area) << 8 | u64::from(world.identity.act);
        let live = |s: &d2r_render::world_frame::whirlwind::Assignment|
            local_war_cry_owner.is_some_and(|o| o.player == s.player)
                && world_key == s.world && placement == Some(s.placement);
        let mut scope = scope.filter(live);
        world.host.set_whirlwind_owner(scope);
        if let Some(class) = class {
            world.host.player_class(class);
        }
        let identity = world.identity;
        let echo_source = || {
            let hero = hero.filter(|h| alive && h.class == 7 && h.world == identity)?;
            let assignment = owner?.generation_for(hero.player)?;
            let hands = EchoSource::hands(worn?);
            Some(EchoSource { hero, assignment, placement: placement?, hands })
        };
        // Query this frame's requested hands directly. set_local_worn and actor
        // sampling run after this feed, so the resident look alone can be stale.
        let ready = |host: &dyn GroundWorldHost| match (hero, worn) {
            (Some(h), Some(items)) if h.class == 7 => host.local_action_hands_ready(h.player, h.class, items),
            _ => true,
        };
        if events.is_empty() && world.waiting_echo.is_some() {
            if let Some(c) = WaitingEcho::poll(&mut world.waiting_echo, None, echo_source(), worn_revision, moving, ready(&*world.host), std::time::Instant::now()) {
                let cast = d2r_render::world_frame::PlayerCast { skill: c.skill, target_xz: crate::world_feed::ground_hd(c.target_subtile) };
                if let Err(e) = world.host.player_cast_with_owner(cast, c.faster_cast_rate, c.held_fire_bolt, None, None) {
                    eprintln!("d2r-client world: cast not presented ({e})");
                }
            }
        }
        for event in events {
            // A newer command or scope/pose edge supersedes the pending presentation.
            world.waiting_echo = None;
            let (c, spin, echo) = match event {
                CastEvent::Cast(c, Some((write, original)), _) => {
                    if Some(write.owner) != scope || original.is_some() && original != world.host.fitted_whirlwind() {
                        continue;
                    }
                    (c, original.map(|r| (write, r)), None)
                }
                CastEvent::Cast(c, None, echo) => (c, None, echo),
                CastEvent::Scope(next) => {
                    scope = next.filter(live);
                    world.host.set_whirlwind_owner(scope);
                    continue;
                }
                CastEvent::Pose(edge) => {
                    world.host.whirlwind_receipt(edge);
                    continue;
                }
            };
            let cast = d2r_render::world_frame::PlayerCast { skill: c.skill, target_xz: crate::world_feed::ground_hd(c.target_subtile) };
            if let Some(h) = hero {
                if let Ok(skill_id) = u16::try_from(c.skill) {
                    world.legacy.record_player_cast(
                        skill_id,
                        [f32::from(h.position.x), f32::from(h.position.y)],
                        c.target_subtile,
                        1,
                        super::legacy::cast_rates(c.faster_cast_rate, d2r_render::attack::local_attack_rate()),
                    );
                }
            }
            // The legacy bridge records the send once. Only the HD presentation
            // can wait, and only while the original local handoff is pending.
            if c.skill == 388 && spin.is_none() {
                let Some(ticket) = echo else { continue };
                let sent = WaitingEcho { ticket, cast: c };
                if WaitingEcho::poll(&mut world.waiting_echo, Some(sent), echo_source(), worn_revision,
                    moving, ready(&*world.host), std::time::Instant::now()).is_none()
                {
                    continue;
                }
            }
            let war_cry = c.local_war_cry
                .filter(|cast| cast.world == world.identity && Some(cast.owner) == owner)
                .and(local_war_cry_owner);
            if let Err(e) = world.host.player_cast_with_owner(cast, c.faster_cast_rate, c.held_fire_bolt, war_cry, spin) {
                eprintln!("d2r-client world: cast not presented ({e})");
            }
        }
        // The held repeat cast (`casts` step 5): the host's channel goes on while the button is held.
        world.legacy.set_held(feed.held().map(|h| (h.skill, h.target_subtile)));
        let held = feed.held().map(|h| d2r_render::world_frame::PlayerHeld { skill: h.skill, aim_xz: crate::world_feed::ground_hd(h.target_subtile) });
        world.host.player_held(held);
        // The server's hydra units (`crate::hydra`): the host binds them to its heads and fires their attacks.
        for fact in feed.take_hydra() {
            use crate::hydra::HydraFact as F;
            use d2r_render::world_frame::HydraEvent as E;
            let event = match fact {
                F::Spawn { id, species, at } => E::Spawn { id, species, at_xz: crate::world_feed::ground_hd(at) },
                F::Attack { id, aim } => E::Attack { id, aim_xz: aim.map(crate::world_feed::ground_hd) },
                F::End { id, death } => E::End { id, death },
            };
            if let Some(line) = world.host.hydra(event) {
                eprintln!("d2r-client world: {line}");
            }
        }
        // The local player's server skill events (0xA3, Thunder Storm strikes & Assassin MA releases): the host draws them.
        for fact in feed.take_skill_events() {
            let event = d2r_render::world_frame::SkillEvent { skill: fact.skill, param: fact.param, caster: fact.caster.map(|(id, at)| (id, crate::world_feed::ground_hd(at))), target: fact.target, at_xz: fact.at.map(crate::world_feed::ground_hd) };
            if let Some(line) = world.host.skill_event(event) {
                eprintln!("d2r-client world: {line}");
            }
        }
        // The server ended a state: its state overlay ends (`crate::state_fx`).
        for skill in feed.take_state_ends() {
            match world.host.player_state_end(skill) {
                Some(line) => eprintln!("d2r-client world: {line}"),
                None => eprintln!("d2r-client world: state of skill {skill} ended; no overlay of it runs"),
            }
        }
        // The cast script's walk-out route (`crate::cast_script`, test driver) over the host's plan collision.
        // loadperf dynfix (test driver roof tour, `D2R_CLIENT_CAST_SCRIPT_ROOF_TOUR`): the loaded roof
        // fade INSIDE boxes as act subtiles for the script.
        if crate::cast_script::roof_tour_on() {
            let boxes = world.host.roof_boxes().into_iter().map(|(id, [x, z], inside)| (id, (x, z), inside)).collect();
            feed.set_roof_boxes(boxes);
        }
        if let Some((from, to)) = feed.take_route_ask() {
            let route = world.host.walk_route(from, to).unwrap_or_default();
            eprintln!("d2r-client world: walk route from {from:?} toward {to:?}: {} points, ending at {:?}", route.len(), route.last());
            feed.set_route(to, route);
        }
        // The cast script (`crate::cast_script`) starts once the world is resident and the avatar is drawn.
        // Latched per open world. `resident` is false while an on-screen window is
        // still streaming in, so walking in town flipped the flag; a reopen (new `WorldView`) starts unready again.
        // Ready once the loading screen has ended (the hero's skill effects built).
        world.ready |= world.host.resident()
            && hd_avatar_ready(world.host.player_ready(), world.reveal.how())
            && !crate::ui::spawn_waiting()
            && world.reveal.revealed();
        // bug 2: every 5 s of an unready world, the gate that holds the loading screen.
        if !world.ready {
            static GATE_LOG: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
            let mut last = GATE_LOG.lock().unwrap_or_else(|p| p.into_inner());
            if last.is_none_or(|t| t.elapsed().as_secs_f64() >= 5.0) {
                *last = Some(std::time::Instant::now());
                use d2r_render::map_particles::castspawn as s;
                eprintln!(
                    "d2r-client loadscreen gate: level {} resident {} player_ready {} spawn_waiting {} (wait {:?}, travelling {}, armed {:?} s)",
                    world.open.level,
                    world.host.resident(),
                    world.host.player_ready(),
                    crate::ui::spawn_waiting(),
                    s::wait(),
                    s::travelling(),
                    s::armed_s().map(|t| t.round()),
                );
            }
        }
        feed.set_ready(world.ready);
        // The level this ready world took in (a waypoint arrival names it).
        feed.set_ready_level(world.ready.then(|| world.open.level.parse().ok()).flatten());
        frame_dump::ask(feed.take_dumps());
        // The stage clock steps with the world frames; a recording dumps each of them.
        if let Some(path) = crate::offline_stage::window_frame(world.ready) {
            #[cfg(d2r_private_overlay)]
            include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/world_host/_hook_world_host_stmt.rs"));
            frame_dump::ask(vec![path]);
        }
    }



    pub(super) fn clear_ground_sample(&mut self) {
        if let WorldSlot::Open(world) = &mut self.world { world.publish_ground(None); }
    }

    pub(super) fn pause_unit_overlays(&mut self) {
        if let WorldSlot::Open(world) = &mut self.world {
            world.unit_overlay_lease = None;
            world.unit_overlay_slots.clear_legacy(world.legacy.overlay_tracker_mut(), None);
            world.legacy.clear_active_overlays();
            world.hide_frame_inputs();
        }
    }

    /// The world frame into `swap` (module note, step 3). `focus`: the server player's HD ground (x, z); `None`
    /// before the player is placed. A shown frame can omit interaction bounds while more terrain streams in.
    /// With no usable image the UI clears the frame as without a host.
    /// `units`: the session inbox (`Config::world_units`), drained once per frame into the engine: unit commands to the
    /// unit store, server objects to the object input, in order (module note).
    /// `ground`: the snapshot's confirmed ground items (`Snapshot::ground_items`), perf HOOK.
    pub(super) fn world_frame(
        &mut self,
        snapshot_world: Option<WorldIdentity>,
        source: &crate::world_pointer::ObjectInput,
        unit_overlay_world: Option<crate::world_feed::UnitOverlayWorld>,
        overlay_assignment: Option<crate::world::SkillOwner>,
        warcries: &crate::wire::warcry_recipients::Snapshot,
        overhead_rows: &[(crate::wire::unit_overlay_visual::OverlayRecipient, crate::wire::chat_view::Overhead)],
        peers_current: bool,
        focus: Option<[f32; 2]>,
        hero: Option<crate::connected_movement::ConfirmedHero>,
        ground_sample: Option<super::GroundSample>,
        predicted_hero: Option<[f32; 2]>,
        acquire: &mut DeferredAcquire,
        units: Option<&CommandInbox>,
        ground: Option<&[crate::ground_pick::GroundItemView]>,
        #[cfg(d2r_world_host)] pillars: &[u64],
        #[cfg(d2r_world_host)] glow_arrivals: &[u64],
        terrorized: bool,
        #[cfg(d2r_world_host)] entry_observing: bool,
        legacy_opts: &d2r_ui::options::store::display::LegacyVideoOptions,
        current_level: Option<u16>,
        cursor_px: Option<[f32; 2]>,
    ) -> Option<WorldDraw> {
        let Self { surface, device, queue, world, config, .. } = self;
        let WorldSlot::Open(world) = world else {
            return None;
        };
        // Consume before any early return. A hidden, replaced or legacy frame must
        // never replay an act-relative effect on a later HD frame.
        let item_casts = std::mem::take(&mut world.frame_item_casts);
        if snapshot_world != Some(world.identity) || !source.live() || source != &world.object_input {
            world.legacy_active = false;
            world.legacy_gate.exit();
            world.unit_overlay_lease = None;
            world.hide_frame_inputs();
            return None;
        }
        let redraw = diag::enabled().then(|| diag::Redraw { world: world.identity, source });
        let mut motion = None;
        let overlay_commands = if let Some(inbox) = units {
            let Some((commands, overlays)) = inbox.drain_scoped_overlay_frame(
                source, world.identity, unit_overlay_world, !world.unshowable && focus.is_some(), &mut world.unit_overlay_lease,
            ) else {
                world.legacy_active = false;
                world.legacy_gate.exit();
                world.hide_frame_inputs();
                return None;
            };
            let _span = d2r_assets::hitch::span("unit commands");
            let (units, objects) = world.objects.split(commands);
            world.legacy.sync_unit_commands(&units);
            world.legacy.sync_objects(&objects);
            motion = feed_units(world, units, redraw.as_ref());
            feed_objects(world, objects);
            overlays
        } else {
            world.unit_overlay_lease = None;
            Vec::new()
        };
        record_opened_objects(world, source);
        world.legacy.sync_object_modes(source);
        #[cfg(d2r_world_host)]
        {
            world.host.loot_pillars(pillars);
            world.host.loot_arrivals(if focus.is_some() && !world.unshowable { glow_arrivals } else { &[] });
        }
        world.host.set_terrorized(terrorized);
        feed_ground_items(world, ground, focus);
        // A surface the present plan refused shows no world frame at all (format or copy usage); per-frame extent and
        // format are checked again in the present callback.
        let Some(focus) = focus.filter(|_| !world.unshowable) else {
            world.legacy_active = false;
            world.legacy_gate.exit();
            world.hide_frame_inputs();
            return None;
        };
        let was_legacy = world.legacy_active;
        world.legacy_active = legacy_opts.active && !world.legacy.is_failed();
        if !world.legacy_active {
            world.legacy_target = None;
        }
        if world.legacy_active {
            // Defer swapchain acquire until after Legacy 2D CPU rasterization so it overlaps with the prior present.
            let deferred = acquire.frame.is_none();
            let render_target = if deferred {
                let Some(target) = ensure_legacy_target(
                    &mut world.legacy_target,
                    device,
                    [config.width, config.height],
                    config.format,
                ) else {
                    world.hide_frame_inputs();
                    return None;
                };
                target
            } else {
                world.legacy_target = None;
                &acquire.frame.as_ref().expect("eager swapchain frame present").0.texture
            };
            use d2r_render::world_frame::unit_overlay::StagedOverlays;
            let now = std::time::Instant::now();
            world
                .legacy
                .sync_overlay_poses(now, hero, predicted_hero, &world.last_other_players);
            if world.unit_overlay_lease.is_some() {
                world.unit_overlay_slots.render_legacy(
                    &overlay_commands,
                    world.legacy.overlay_tracker_mut(),
                    overlay_assignment,
                );
            }
            let legacy_overhead_roots = super::overhead::staged_roots(
                overhead_rows,
                overlay_assignment,
                |owner| {
                    world.legacy.owner_subtile(
                        now,
                        owner,
                        hero,
                        predicted_hero,
                        &world.last_other_players,
                    )
                },
            );
            let camera_subtile = [focus[0] * 0.5, focus[1] * 0.5];
            let level_id = current_level.or_else(|| world.open.level.parse::<u16>().ok());
            let difficulty = super::legacy::parse_difficulty_index(&world.open.difficulty);
            if let Some(bounds) = world.legacy.render_frame(
                device,
                queue,
                render_target,
                legacy_opts,
                world.identity,
                difficulty,
                level_id,
                camera_subtile,
                hero,
                predicted_hero,
                world.last_hero_motion,
                world.last_hero_life,
                ground,
                &world.last_other_players,
                &legacy_overhead_roots,
                cursor_px,
            ) {
                if deferred {
                    let Some(swap) = acquire.acquire(surface, device) else {
                        world.hide_frame_inputs();
                        return None;
                    };
                    let target = world.legacy_target.as_ref().expect("legacy offscreen target initialized");
                    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("d2r-legacy-present-encoder"),
                    });
                    if !present_legacy_target(device, queue, &mut enc, target, swap, &mut world.aspect_blitter) {
                        world.hide_frame_inputs();
                        return None;
                    }
                    let want_dump = frame_dump::wants_world_dump();
                    if want_dump {
                        frame_dump::record(device, &mut enc, target);
                    }
                    queue.submit(Some(enc.finish()));
                    if want_dump {
                        frame_dump::finish();
                    }
                } else if frame_dump::wants_world_dump() {
                    let swap = &acquire.frame.as_ref().expect("eager swapchain frame present").0.texture;
                    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("d2r-legacy-dump-encoder"),
                    });
                    frame_dump::record(device, &mut enc, swap);
                    queue.submit(Some(enc.finish()));
                    frame_dump::finish();
                }
                if world.unit_overlay_lease.is_some() {
                    world.unit_overlay_slots.commit_legacy(&overlay_commands);
                }
                d2r_render::world_limits::heartbeat_beat();
                note_legacy_frame_presented(&mut world.legacy_gate, was_legacy, || {
                    if let Some((scene, _)) = world.host.bestiary_scene() {
                        scene.pause_for_legacy_2d();
                    }
                });
                if was_legacy && let Some((scene, _)) = world.host.bestiary_scene() {
                    if scene.has_pending_uploads() {
                        scene.pause_for_legacy_2d();
                    }
                    scene.idle_upkeep_for_legacy_2d();
                }
                d2r_render::map_particles::castspawn::terrain(focus, true);
                world.ready |= !crate::ui::spawn_waiting();
                return Some(WorldDraw {
                    copied_scene: None,
                    settlement_sample: None,
                    bounds: Some(bounds),
                    body_frame: None,
                    war_cry_travel: None,
                    #[cfg(d2r_world_host)]
                    entry_ready: None,
                    revealed: true,
                    telemetry: None,
                });
            }
            world.legacy_target = None;
            world.legacy_active = false;
            world.legacy_gate.exit();
            world
                .unit_overlay_slots
                .clear_legacy(world.legacy.overlay_tracker_mut(), overlay_assignment);
            world.legacy.clear_active_overlays();
        } else if was_legacy {
            world.legacy_gate.exit();
            world
                .unit_overlay_slots
                .clear_legacy(world.legacy.overlay_tracker_mut(), overlay_assignment);
            world.legacy.clear_active_overlays();
        }
        world.host.set_focus(focus);
        // Drawn at the movement lane's predicted subtile (the camera's focus), else the confirmed
        // server position; presentation only, the server owns the position.
        let drawn_hero = hero.filter(|hero| hero.world == world.identity).map(|hero| {
            let mut drawn = local_hero(hero);
            if let Some(at) = predicted_hero {
                drawn.ground_hd = crate::world_feed::ground_hd(at);
            }
            drawn
        });
        let owner = overlay_assignment.map(crate::world::SkillOwner::assignment);
        let pose = hero.zip(drawn_hero).map(|(confirmed, drawn)| (confirmed.local_reassign, drawn.ground_hd));
        if world.hero_continuity.update(owner.filter(|&(id, _)| drawn_hero.is_some_and(|h| h.player == id)), pose) {
            world.host.break_local_particle_trails();
        }
        world.host.set_assigned_local_hero(drawn_hero, owner);
        let peers = if peers_current { world.last_other_players.as_slice() } else { &[] };
        for (cast, staged) in item_casts {
            if current_item_caster(cast.caster, staged, drawn_hero.map(|h| h.player), overlay_assignment, peers) {
                if let Err(e) = world.host.item_cast(cast) {
                    eprintln!("d2r-client world: item cast not presented ({e})");
                }
            }
        }
        // Casts, local placement, equipment and life were delivered before this sample.
        // The body sampler owns the final fitted-row, shape and action-channel checks.
        let ordinary = source.identity() != 0 && !world.host.player_busy();
        let ground_sample = ground_sample.filter(|sample| ordinary && hero.is_some_and(|h|
            h.world == world.identity && h.player == sample.player));
        world.publish_ground(ground_sample);
        let swap_format = config.format;
        let mut swap_size = wgpu::Extent3d { width: config.width, height: config.height, depth_or_array_layers: 1 };
        let (mut copied, mut refused) = (false, None);
        let mut copy_route = None;
        let frame_presentation = &mut world.frame_presentation;
        let aspect_blitter = &mut world.aspect_blitter;
        let mut overlay_commands = Some(overlay_commands);
        let slots = &mut world.unit_overlay_slots;
        let mut overhead_roots = Vec::new();
        let mut update = |draw: &mut dyn d2r_render::world_frame::unit_overlay::StagedOverlays| {
            if let Some(commands) = overlay_commands.take() {
                // Other same-row producers are skill-test simulation paths in the pinned connected host.
                slots.render_hd(commands, draw, overlay_assignment);
                overhead_roots = super::overhead::staged_roots(overhead_rows, overlay_assignment, |owner| {
                    draw.overlay_pose(owner).map(|pose| pose.at)
                });
            }
        };
        let overlays_active = world.unit_overlay_lease.is_some();
        let warcry = overlays_active.then(|| {
            if world.warcry_world != unit_overlay_world {
                world.host.reset_warcry_recipients();
                world.warcry_world = unit_overlay_world;
            }
            let local = warcries.local.filter(|owner| {
                Some(*owner) == overlay_assignment.map(crate::world::SkillOwner::assignment)
            });
            d2r_render::world_frame::warcry_recipients::Frame {
                active: &warcries.active,
                warlock: warcries.warlock_commands(),
                local,
                peers_current,
            }
        });
        let mut travel = None;
        let world_frame_span = d2r_assets::hitch::span("engine world frame");
        let direct = (!frame_dump::due()).then(d2r_render::final_direct::allow);
        let result = world.host.frame_with_warcry_recipients(&mut |device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture| {
            // Deferred acquire: acquire the swapchain texture only after world CPU prep and scene recording
            // have finished, right before copying/blitting the finished scene into the swap image.
            if let Some(swap) = acquire.acquire(surface, device) {
                swap_size = swap.size();
                let route = if texture.size() == swap_size {
                    aspect_blitter.release_cached();
                    frame_presentation.present(device, queue, encoder, texture, swap)
                } else {
                    d2r_render::final_direct::settle(encoder);
                    aspect_blitter.present(device, queue, encoder, texture, swap)
                };
                if let Some(route) = route {
                    copy_route = Some(route);
                    copied = true;
                } else {
                    refused = Some((texture.format(), texture.size()));
                }
            }
            frame_dump::record(device, encoder, texture); // Cast script frames
        }, overlays_active.then_some(&mut update), warcry, overlays_active.then_some(&mut travel));
        drop(direct);
        drop(world_frame_span);
        if !world.host.end_open() {
            frame_dump::finish();
        }
        let frame = match result {
            Ok(frame) => frame,
            Err(e) => {
                if !world.frame_logged {
                    eprintln!("d2r-client world: frame failed (logged once): {e}");
                    let msg = format!("world_frame failed: {e}");
                    d2r_client_core::diag::record(d2r_client_core::diag::Category::Gpu, d2r_client_core::diag::Level::Error, &msg);
                    emit_perf_event("world_frame_error", &msg);
                    world.frame_logged = true;
                }
                // loadperf dynfix: a sticky device health error fails every later frame; show it on the
                // loading screen and say so in the log instead of leaving a silent, endless loading screen.
                let text = e.to_string();
                if text.contains("sticky device health") && crate::loadscreen::world_failed(&text) {
                    eprintln!("d2r-client world: FATAL rendering stopped (sticky device health); the loading screen shows the error. Restart the client. First error above.");
                }
                world.unit_overlay_lease = None;
                world.hide_frame_inputs();
                return None;
            }
        };
        world.next_map_hint.last_onscreen_missing = frame.telemetry.onscreen_missing;
        world.next_map_hint.last_uploads_pending = frame.telemetry.uploads_pending;
        if let Some((format, size)) = refused
            && !world.copy_logged
        {
            eprintln!("d2r-client world: scene {format:?} {size:?} not copied into the swap image {swap_format:?} {swap_size:?} (resize UNRESOLVED; logged once)");
            world.copy_logged = true;
        }
        if !copied || !present_gate(world.host.may_present(), world.ready, Some(focus)) {
            world.unit_overlay_lease = None;
            world.hide_frame_inputs();
            return None;
        }
        let sample = reveal::Sample { resident: world.host.resident(), avatar: world.host.player_ready(), view: world.host.view_pending() };
        let revealed = world.reveal.frame(&world.open.level, !crate::ui::spawn_waiting(), sample, std::time::Instant::now());
        use d2r_render::world_frame::monster_admission;
        let resident = world.host.resident();
        // Once the world has passed its first ready frame
        // (`world.ready`), keep publishing this frame's actual drawn object/unit bounds even while adjacent
        // tiles stream (`resident == false`), so clicks on the visible waypoint/stash/NPCs never drop for ~10 s.
        // `D2R_WAYPOINT_JOIN=0` restores the `resident`-only bounds gate.
        static WAYPOINT_JOIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let bounds_ready = resident
            || (world.ready
                && *WAYPOINT_JOIN.get_or_init(|| std::env::var("D2R_WAYPOINT_JOIN").map_or(true, |v| v.trim() != "0")));
        let trace = monster_admission::enabled();
        let swap_ext = [swap_size.width, swap_size.height];
        let scene_ext = world.extent;
        let map_rect = |r: [f32; 4]| map_scene_rect_to_swap(r, scene_ext, swap_ext);
        let map_pt = |p: [f32; 2]| map_scene_point_to_swap(p, scene_ext, swap_ext);
        let raw_units = if bounds_ready || trace { world.host.external_bounds() } else { Vec::new() };
        let drawn_units: Vec<(u64, [f32; 4])> = raw_units.iter().map(|&(k, r)| (k, map_rect(r))).collect();
        let name_anchors: Vec<(u64, [f32; 2])> = if bounds_ready {
            world.host.external_name_anchors().into_iter().map(|(k, p)| (k, map_pt(p))).collect()
        } else {
            Vec::new()
        };
        if trace {
            monster_admission::image(frame.frame, swap_ext, focus, resident, &drawn_units);
        }
        let body_frame = redraw.as_ref().filter(|_| resident).and_then(|r| {
            let stamp = world.host.body_frame_stamp()?;
            let native = diag::NativeFrame { ticket: stamp.ticket, frame: stamp.frame, extent: stamp.extent, vp: stamp.vp };
            diag::CopiedFrame::admit(Some(native), frame, copied, resident, r, swap_ext,
                &drawn_units, motion)
        });
        let bounds = bounds_ready.then(|| {
            let raw_objects = world.objects.drawn(world.host.object_bounds());
            if world.ready && resident && d2r_client_core::diag::perf_log::is_enabled() {
                world.anomaly_frames = world.anomaly_frames.wrapping_add(1);
                if world.anomaly_frames % 30 == 0 {
                    let area_id = current_level.unwrap_or(world.identity.area);
                    let area_key = (world.identity.act, area_id);
                    if world.anomaly_area != Some(area_key) {
                        world.anomaly_area = Some(area_key);
                        world.area_missing_logged = false;
                        world.area_withheld_logged = false;
                        world.portal_missing_checks.clear();
                        world.portal_anomalies_logged.clear();
                    }
                    if frame.telemetry.onscreen_missing > 0 && !world.area_missing_logged {
                        world.area_missing_logged = true;
                        let msg = format!(
                            "onscreen_missing={} uploads_pending={} act={} area={}",
                            frame.telemetry.onscreen_missing,
                            frame.telemetry.uploads_pending,
                            u32::from(world.identity.act) + 1,
                            area_id,
                        );
                        d2r_client_core::diag::record(d2r_client_core::diag::Category::Gpu, d2r_client_core::diag::Level::Warn, &msg);
                        emit_perf_event("onscreen_missing", &msg);
                    }
                    if !world.area_withheld_logged {
                        let withheld = world.host.unit_stage().held.get(&d2r_render::world_frame::UnitHeld::KindNotLoaded).copied().unwrap_or(0);
                        if withheld > 0 {
                            world.area_withheld_logged = true;
                            let msg = format!(
                                "withheld_units={withheld} act={} area={}",
                                u32::from(world.identity.act) + 1,
                                area_id,
                            );
                            d2r_client_core::diag::record(d2r_client_core::diag::Category::Gpu, d2r_client_core::diag::Level::Warn, &msg);
                            emit_perf_event("withheld_units", &msg);
                        }
                    }
                    world.portal_missing_checks.retain(|k, _| world.object_positions.contains_key(k));
                    let vp = world.host.view_projection();
                    let portal_frame = source.frame();
                    for region in &portal_frame.regions {
                        if region.warp {
                            continue;
                        }
                        let Some(key) = region.key.supplier_key() else { continue };
                        let Some(&pos) = world.object_positions.get(&key) else { continue };
                        if !portal_in_visible_frustum(pos, focus, &vp) {
                            continue;
                        }
                        if raw_objects.iter().any(|(drawn, _)| *drawn == key) {
                            world.portal_missing_checks.remove(&key);
                        } else if !world.portal_anomalies_logged.contains(&key) {
                            let checks = world.portal_missing_checks.entry(key).or_insert(0);
                            *checks = checks.saturating_add(1);
                            if *checks >= 2 {
                                world.portal_anomalies_logged.insert(key);
                                world.portal_missing_checks.remove(&key);
                                let label = region.label.as_ref().map_or("-", |(_, s)| s.as_str());
                                let msg = format!(
                                    "portal undrawn key={key:#x} act={} area={} label={label}",
                                    u32::from(world.identity.act) + 1,
                                    area_id,
                                );
                                d2r_client_core::diag::record(d2r_client_core::diag::Category::Portal, d2r_client_core::diag::Level::Warn, &msg);
                                emit_perf_event("portal_undrawn", &msg);
                            }
                        }
                    }
                }
            }
            let objects: Vec<(u64, [f32; 4])> = raw_objects.iter().map(|&(k, r)| (k, map_rect(r))).collect();
            let hidden_doors = if hidden_door_frame(frame.presented, resident, revealed,
                crate::ui::spawn_waiting(), refused.is_some())
                && snapshot_world == Some(world.identity) && source == &world.object_input && source.live()
                && let Some(inputs) = source.0.as_ref()
            {
                let mut rows = world.objects.hidden_doors(world.host.hidden_door_bounds());
                // The producer can advance or remove the object while this frame is being recorded.
                rows.retain(|&(key, _, mode, _)| hidden_door_mode(mode, world.object_modes.get(&key).copied(), inputs.mode(key)));
                rows.into_iter().map(|(k, rec, m, r)| (k, rec, m, map_rect(r))).collect()
            } else {
                Vec::new()
            };
            let raw_object_roots: Vec<(u64, [f32; 2])> = world.host.object_root_pixels().iter().copied()
                .filter(|(key, _)| raw_objects.iter().any(|(drawn, _)| drawn == key))
                .collect();
            let object_roots: Vec<(u64, [f32; 2])> = raw_object_roots.iter().map(|&(k, p)| (k, map_pt(p))).collect();
            let stash_root = world.host.stash_root_pixels()
                .filter(|(key, _)| raw_objects.iter().any(|(drawn, _)| drawn == key))
                .map(|(k, p)| (k, map_pt(p)));
            let raw_players = world.host.other_bounds();
            let players: Vec<(u32, [f32; 4])> = raw_players.iter().map(|&(k, r)| (k, map_rect(r))).collect();
            let overhead_points: Vec<(usize, [f32; 2])> = if frame.presented && source.live() && !overhead_roots.is_empty() {
                super::overhead::frame_points(&overhead_roots, &raw_units, &raw_players, &raw_object_roots, &world.host.view_projection(),
                    scene_ext)
                    .into_iter()
                    .map(|(i, p)| (i, map_pt(p)))
                    .collect()
            } else {
                Vec::new()
            };
            let items: Vec<(u64, [f32; 4])> = world.host.ground_item_bounds()
                .into_iter().map(|(k, r)| (k, map_rect(r))).collect();
            FrameBounds {
                waypoint_frame: (frame.presented && world.open.level == "109").then_some(frame.frame),
                overhead_points,
                units: drawn_units,
                name_anchors,
                objects,
                hidden_doors,
                object_roots,
                stash_root,
                items,
                item_flights: world.host.ground_item_flights(),
                players, // The other player pick
            }
        });
        #[cfg(d2r_world_host)]
        let entry_ready = entry_observing.then(|| {
            let confirmed = hero.filter(|hero| hero.world == world.identity).map(local_hero);
            world.host.entry_frame(frame.frame, confirmed)
        });
        let war_cry_travel = travel.zip(unit_overlay_world).zip(overlay_assignment).and_then(|((cue, world), owner)| {
            (owner.assignment() == (cue.owner.player, cue.owner.assignment)).then_some(crate::casts::WarCryTravel {
                world,
                owner,
                sound: cue.sound,
                ground_hd: [cue.world_hd[0], cue.world_hd[2]],
            })
        });
        let settlement_sample = frame.settlement_sample.map(|id| (frame.frame, id, resident));
        let copied_scene = frame.harrogath_scene.and_then(|scene| {
            let d2r_render::world_frame::HarrogathScene { sample, body_owner } = scene;
            if !frame.presented || !resident || refused.is_some() || !source.live()
                || (world.identity.act, world.identity.area) != (4, 109) { return None; }
            static COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let surface_image = diagnostic_ordinal(&COPIES)?;
            let npc_ticket_and_source = body_frame.as_ref().and_then(diag::CopiedFrame::copied_ticket);
            let confirmed_hero = hero.filter(|h| h.world == world.identity)
                .map(|h| (h.player, [h.position.x, h.position.y]));
            use std::io::Write;
            let row = serde_json::json!({"sample":sample,"frame":frame.frame,"surface_image":surface_image,
                "copy_route":format!("{:?}", copy_route?), "extent":[swap_size.width,swap_size.height],
                "body_owner":body_owner,"npc_ticket_and_source":npc_ticket_and_source});
            let _ = writeln!(std::io::stderr().lock(), "harrogath copied-v1 {row}");
            Some(CopiedScene { frame: frame.frame, sample, body_owner, npc_ticket_and_source,
                world: world.identity, confirmed_hero, surface_image, source: source.clone() })
        });
        Some(WorldDraw { copied_scene, settlement_sample, bounds, body_frame, war_cry_travel, #[cfg(d2r_world_host)] entry_ready, revealed, telemetry: Some(frame.telemetry) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::window::{
        RUNTIME_MAX_ASPECT_DEN, RUNTIME_MAX_ASPECT_NUM, RUNTIME_MAX_DIM, RUNTIME_MAX_PIXELS,
        RUNTIME_MIN_DIM, runtime_render_extent,
    };
    use crate::monster_view::ActorKey;

    #[test]
    fn item_effect_requires_the_drawn_local_assignment() {
        use crate::world::SkillOwner;
        use d2r_render::world_frame::unit_overlay::StagedOverlayOwner::Local;
        let owner = Some(SkillOwner::for_test(7, 4));
        let accepts = |staged, drawn, assigned| current_item_caster(Local(7), staged, drawn, assigned, &[]);
        assert!(accepts(owner, Some(7), owner));
        assert!(!accepts(None, Some(7), owner));
        assert!(!accepts(owner, None, owner));
        assert!(!accepts(owner, Some(8), owner));
        assert!(!accepts(owner, Some(7), Some(SkillOwner::for_test(7, 5))));
        assert!(!accepts(None, Some(7), None));
    }

    #[test]
    fn item_effect_requires_a_current_peer_generation() {
        use d2r_render::world_frame::{OtherPlayer, OtherPlayerPose, unit_overlay::StagedOverlayOwner::*};
        let mut peer = OtherPlayer {
            id: 8, generation: 3, class: 1, ground_hd: [1., 2.], pose: OtherPlayerPose::Death,
            worn: Vec::new(), corpse_of: None,
        };
        let accepts = |caster, peers: &[OtherPlayer]| current_item_caster(caster, None, None, None, peers);
        let caster = Other { id: 8, generation: 3 };
        assert!(!accepts(caster, &[]));
        assert!(accepts(caster, std::slice::from_ref(&peer)));
        assert!(!accepts(Monster { id: 8, spawn: 3 }, std::slice::from_ref(&peer)));
        peer.corpse_of = Some(8);
        assert!(!accepts(caster, std::slice::from_ref(&peer)));
        peer.corpse_of = None;
        peer.generation = 4;
        assert!(!accepts(caster, &[peer]));
    }

    #[test]
    fn echo_wait_preserves_the_sent_cast_only_for_the_same_placement_and_hands() {
        let hero = crate::connected_movement::ConfirmedHero {
            local_reassign: 0,
            world: WorldIdentity { act: 0, area: 2, seed: 17 },
            player: 1, class: 7, position: Position { x: 5666, y: 5605 },
        };
        let source = EchoSource { hero, assignment: 4, placement: 7, hands: vec![("fla".into(), "rarm".into()), ("uit".into(), "larm".into())] };
        let cast = crate::casts::PresentedCast {
            skill: 388, target_subtile: [5670., 5607.], faster_cast_rate: Some(155), held_fire_bolt: false, local_war_cry: None,
        };
        let now = std::time::Instant::now();
        let limit = now + std::time::Duration::from_millis(crate::casts::HELD_FALLBACK_MS);
        let sent = |moving| WaitingEcho {
            ticket: Box::new(EchoTicket { source: source.clone(), revision: 12, sent: now, moving }),
            cast,
        };
        let mut pending = None;
        let poll = WaitingEcho::poll;
        let drawn = || Some(source.clone());
        assert_eq!(poll(&mut pending, Some(sent(false)), drawn(), 12, false, true, now), Some(cast));
        assert!(pending.is_none());

        // A stationary reassign keeps the same actor, position and hands.
        assert_eq!(poll(&mut pending, Some(sent(false)), drawn(), 12, false, false, now), None);
        let mut reassigned = source.clone();
        reassigned.hero.local_reassign += 1;
        assert_eq!(poll(&mut pending, None, Some(reassigned), 12, false, true, now), Some(cast));
        assert_eq!(poll(&mut pending, None, drawn(), 12, false, true, now), None);

        // Both the actor and the last UI snapshot still agree on the dagger.
        let dagger = EchoSource { hands: vec![("7dg".into(), "rarm".into())], ..source.clone() };
        assert_eq!(poll(&mut pending, Some(sent(false)), Some(dagger.clone()), 11, false, true, now), None);
        assert!(pending.is_some());
        assert_eq!(poll(&mut pending, None, drawn(), 12, false, false, now), None);
        assert_eq!(poll(&mut pending, None, drawn(), 13, false, true, now), Some(cast));
        assert_eq!(poll(&mut pending, None, drawn(), 13, false, true, now), None);

        // A later swap before the first drain cannot rebind the send.
        assert_eq!(poll(&mut pending, Some(sent(false)), Some(dagger.clone()), 13, false, true, now), None);
        assert!(pending.is_none());
        assert_eq!(poll(&mut pending, Some(sent(false)), drawn(), 12, false, true, limit), None);
        assert!(pending.is_none());
        let latest = limit - std::time::Duration::from_millis(1);
        assert_eq!(poll(&mut pending, Some(sent(false)), drawn(), 12, false, false, latest), None);
        assert!(pending.is_some());
        assert_eq!(poll(&mut pending, None, drawn(), 12, false, true, limit), None);
        assert!(pending.is_none());

        // Movement allows an immediate matching cast only.
        assert_eq!(poll(&mut pending, Some(sent(true)), drawn(), 12, true, true, now), Some(cast));
        assert_eq!(poll(&mut pending, Some(sent(true)), drawn(), 12, false, false, now), None);
        assert!(pending.is_none());
        assert_eq!(poll(&mut pending, Some(sent(false)), drawn(), 12, false, false, now), None);
        assert_eq!(poll(&mut pending, None, drawn(), 12, true, true, now), None);
        assert!(pending.is_none());

        for next in [
            None,
            Some(EchoSource { assignment: 5, ..source.clone() }),
            Some(EchoSource { placement: 8, ..source.clone() }),
            Some(EchoSource { hero: crate::connected_movement::ConfirmedHero { position: Position { x: 5667, y: 5605 }, ..hero }, ..source.clone() }),
            Some(dagger),
        ] {
            assert_eq!(poll(&mut pending, Some(sent(false)), next.clone(), 12, false, true, now), None);
            assert!(pending.is_none());
            assert_eq!(poll(&mut pending, Some(sent(false)), drawn(), 12, false, false, now), None);
            assert!(pending.is_some());
            assert_eq!(poll(&mut pending, None, next, 12, false, true, now), None);
            assert!(pending.is_none());
        }
    }
    use crate::npc_pick::TownNpcList;
    use crate::presentation::Snapshot;
    use crate::presentation::world_view::frame_picks;
    use crate::stash_pick::{StashBinding, WorldPick};
    use crate::world::ClientWorld;
    use crate::world_pointer::{PointerProducer, PointerUnit, hover};
    use d2_gs::d2gs::{decode_world, Position};
    use d2_gs::monsters::ServerUnitId;

    #[cfg(d2r_world_host)]
    fn pending_rooms() -> (RoomLoad, std::sync::mpsc::Sender<Vec<RoomRect>>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let job = std::thread::spawn(move || Some(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap()));
        (RoomLoad::Running(job), tx)
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn room_jobs_replacement_is_bounded_and_only_matching_results_are_published() {
        let a = RoomKey { root: ".".into(), seed: 1, difficulty: 0 };
        let b = RoomKey { seed: 2, ..a.clone() };
        let c = RoomKey { difficulty: 1, ..a.clone() };
        let mut state = ActRooms::default();
        let (first, tx_a) = pending_rooms();
        let (next, tx_b) = pending_rooms();
        assert!(state.request(a.clone(), |_| Some(first)).is_none());
        assert!(state.request(a.clone(), |_| panic!("duplicate")).is_none());
        assert!(state.request(b.clone(), |_| Some(next)).is_none());
        assert!(state.request(a.clone(), |_| panic!("restarted pending first seed")).is_none());
        assert!(state.request(c.clone(), |_| panic!("unbounded replacement")).is_none());
        assert_eq!(state.jobs.len(), 2);

        let current = vec![(1, [1, 2, 3, 4])];
        tx_a.send(current.clone()).unwrap();
        while !state.jobs[0].1.is_finished() { std::thread::yield_now(); }
        assert_eq!(state.request(a.clone(), |_| panic!("lost matching job")), Some(current.as_slice()));
        assert!(state.get(&b).is_none());
        assert!(state.get(&c).is_none());
        assert!(state.get(&RoomKey { root: "other".into(), ..a.clone() }).is_none());
        tx_b.send(vec![(2, [9; 4])]).unwrap();
        while !state.jobs[0].1.is_finished() { std::thread::yield_now(); }
        assert_eq!(state.request(a.clone(), |_| panic!("lost cache")), Some(current.as_slice()));
        assert!(state.jobs.is_empty(), "completed stale job reaped even on a cache hit");
        let now = std::time::Instant::now();
        assert!(state.request_at(c.clone(), || now, |_| None).is_none(), "refused spawn must not return stale rooms");
        assert_eq!(state.get(&a), Some(current.as_slice()));
        assert!(state.request_at(c.clone(), || now, |_| panic!("immediate retry")).is_none());
        let next = now + ActRooms::RETRY_DELAY;
        assert!(state.request_at(c, || next, |_| Some(RoomLoad::Ready(vec![]))).unwrap().is_empty());
        assert!(state.get(&a).is_none());
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn room_jobs_observed_failure_reserves_space_and_retry_refusal_restarts_delay() {
        use std::time::{Duration, Instant};
        let key = |seed| RoomKey { root: ".".into(), seed, difficulty: 0 };
        let mut state = ActRooms::default();
        let start = Instant::now();
        let delay = ActRooms::RETRY_DELAY;
        let observed = start + delay;
        // Two earlier failures and two jobs fill the budget. Hold the jobs
        // until both are admitted, then reap both on a matching miss.
        let mut releases = Vec::new();
        for seed in 1..=2 {
            assert!(state.request_at(key(seed), || start, |_| None).is_none());
        }
        for seed in 3..=4 {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            releases.push(tx);
            assert!(state.request_at(key(seed), || start, |_| {
                Some(RoomLoad::Running(std::thread::spawn(move || {
                    rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    None
                })))
            }).is_none());
        }
        assert_eq!((state.failed.len(), state.jobs.len()), (2, 2));
        for tx in releases { tx.send(()).unwrap(); }
        let wait = Instant::now();
        while state.jobs.iter().any(|(_, job)| !job.is_finished()) {
            assert!(wait.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        let before = observed - Duration::from_nanos(1);
        assert!(state.request_at(key(3), || before, |_| panic!("matching failure restarted")).is_none());
        assert_eq!((state.failed.len(), state.jobs.len()), (4, 0));
        assert!(state.request_at(key(5), || before, |_| panic!("fifth key admitted")).is_none());
        assert!(state.request_at(key(5), || observed, |_| Some(RoomLoad::Ready(vec![]))).is_some());
        let retry = before + delay;
        for seed in [3, 4] {
            assert!(state.request_at(key(seed), || retry - Duration::from_nanos(1), |_| panic!("early")).is_none());
        }
        let mut attempts = 0;
        assert!(state.request_at(key(3), || retry, |_| { attempts += 1; None }).is_none());
        assert_eq!(attempts, 1);
        assert!(state.request_at(key(3), || retry + delay - Duration::from_nanos(1), |_| panic!("refusal loop")).is_none());
        let valid = vec![(2, [904, 1128, 8, 8])];
        assert_eq!(state.request_at(key(3), || retry + delay, |_| Some(RoomLoad::Ready(valid.clone()))), Some(valid.as_slice()));
        assert_eq!(state.request_at(key(3), || retry + delay, |_| panic!("lost hit")), Some(valid.as_slice()));
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn room_drain_owner_fallback_does_not_publish_a_panicked_load() {
        use std::time::{Duration, Instant};
        let limit = Duration::from_secs(5);
        let owner = std::thread::current().id();
        let state = std::sync::Mutex::new(ActRooms::default());
        let key = RoomKey { root: ".".into(), seed: 1, difficulty: 0 };
        let (release, held) = std::sync::mpsc::channel::<()>();
        let job: RoomJob = std::thread::spawn(move || {
            held.recv_timeout(limit).unwrap();
            panic!("injected room lookup failure")
        });
        assert!(state.lock().unwrap().request(key.clone(), |_| Some(RoomLoad::Running(job))).is_none());

        // The retained close runs inline on spawn refusal, with the job still running.
        drain_room_jobs(&state, owner, || panic!("owner polled a room worker"));
        let cache = state.lock().unwrap();
        assert_eq!(cache.jobs.len(), 1);
        assert!(!cache.jobs[0].1.is_finished());
        drop(cache);
        release.send(()).unwrap();
        let mut cache = state.lock().unwrap();
        let start = Instant::now();
        while !cache.jobs[0].1.is_finished() {
            assert!(start.elapsed() < limit, "room worker did not unwind");
            std::thread::yield_now();
        }
        let now = Instant::now();
        assert!(cache.request_at(key.clone(), || now, |_| panic!("relaunched on unwind")).is_none());
        assert!(cache.jobs.is_empty());
        let valid = vec![(1, [1, 2, 3, 4])];
        let retry = now + ActRooms::RETRY_DELAY;
        assert_eq!(cache.request_at(key, || retry, |_| Some(RoomLoad::Ready(valid.clone()))), Some(valid.as_slice()));
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn room_drain_worker_panic_does_not_skip_the_next_job() {
        let state = std::sync::Mutex::new(ActRooms::default());
        let owner = std::thread::current().id();
        let key = RoomKey { root: ".".into(), seed: 1, difficulty: 0 };
        let failed: RoomJob = std::thread::spawn(|| panic!("injected room lookup failure"));
        let start = std::time::Instant::now();
        while !failed.is_finished() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::yield_now();
        }
        let (pending, release) = pending_rooms();
        {
            let mut cache = state.lock().unwrap();
            assert!(cache.request(key.clone(), |_| Some(pending)).is_none());
            cache.jobs.insert(0, (RoomKey { seed: 2, ..key }, failed));
        }
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let sent = std::cell::Cell::new(false);
                drain_room_jobs(&state, owner, || {
                    assert!(state.try_lock().unwrap().jobs.is_empty());
                    if !sent.replace(true) { release.send(vec![]).unwrap(); }
                    false
                });
                assert!(sent.get());
            }).join().unwrap();
        });
        assert!(state.lock().unwrap().jobs.is_empty());
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn room_drain_native_exit_leaves_a_live_lookup_running() {
        let owner = std::thread::current().id();
        let state = std::sync::Mutex::new(ActRooms::default());
        let (load, release) = pending_rooms();
        let key = RoomKey { root: ".".into(), seed: 1, difficulty: 0 };
        assert!(state.lock().unwrap().request(key, |_| Some(load)).is_none());
        std::thread::scope(|scope| {
            scope.spawn(|| drain_room_jobs(&state, owner, || true)).join().unwrap();
        });
        assert!(state.lock().unwrap().jobs.is_empty());
        release.send(vec![]).unwrap();
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn room_jobs_failures_are_bounded_by_key_and_recover_on_demand() {
        use std::time::{Duration, Instant};
        let now = std::cell::Cell::new(Instant::now());
        let tick = || now.get();
        let k = RoomKey { root: ".".into(), seed: 1, difficulty: 0 };
        let other = RoomKey { seed: 2, ..k.clone() };
        let third = RoomKey { difficulty: 2, ..k.clone() };
        let fourth = RoomKey { root: "other".into(), ..k.clone() };
        let mut state = ActRooms::default();
        assert!(state.request_at(k.clone(), tick, |_| {
            now.set(tick() + ActRooms::RETRY_DELAY);
            None
        }).is_none());
        let retry = tick() + ActRooms::RETRY_DELAY;
        let empty = RoomKey { seed: 3, ..k.clone() };
        assert_eq!(state.request_at(empty.clone(), tick, |_| Some(RoomLoad::Ready(vec![]))), Some([].as_slice()));
        for key in [other, third, fourth] {
            let mut called = false;
            assert!(state.request_at(key, tick, |_| { called = true; None }).is_none());
            assert!(called);
        }
        let fifth = RoomKey { seed: 4, ..k.clone() };
        now.set(retry - Duration::from_nanos(1));
        for key in [k.clone(), fifth.clone()] {
            assert!(state.request_at(key, tick, |_| panic!("unbounded failure history")).is_none());
        }
        assert_eq!(state.request_at(empty, tick, |_| panic!("lost successful empty result")), Some([].as_slice()));
        now.set(retry);
        assert!(state.request_at(fifth, tick, |_| Some(RoomLoad::Ready(Vec::new()))).is_some());
        assert!(state.failed.is_empty());
        assert!(state.request_at(k, tick, |_| Some(RoomLoad::Ready(vec![(2, [1; 4])]))).is_some());
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn room_jobs_stale_failure_reaped_on_hit_does_not_replace_it_or_restart() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let mut state = ActRooms::default();
        let a = RoomKey { root: ".".into(), seed: 1, difficulty: 0 };
        let b = RoomKey { seed: 2, ..a.clone() };
        assert!(state.request_at(a.clone(), || now, |_| Some(RoomLoad::Ready(vec![]))).is_some());
        for attempt in 0..2 {
            let t = now + ActRooms::RETRY_DELAY * attempt;
            let job = std::thread::spawn(move || if attempt == 0 { None } else { Some(Vec::new()) });
            assert!(state.request_at(b.clone(), || t, |_| Some(RoomLoad::Running(job))).is_none());
            let started = Instant::now();
            while !state.jobs[0].1.is_finished() {
                assert!(started.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            }
            if attempt == 0 {
                assert!(state.request_at(a.clone(), || t, |_| panic!("lost hit")).is_some());
                assert_eq!(state.get(&b), None);
                for _ in 0..100 {
                    assert!(state.request_at(b.clone(), || t, |_| panic!("retry storm")).is_none());
                }
            } else {
                assert_eq!(state.request_at(b.clone(), || t, |_| panic!("restarted success")), Some([].as_slice()));
                assert!(state.get(&a).is_none());
            }
        }
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn room_jobs_drain_waits_only_off_owner_and_outside_cache_lock() {
        let state = std::sync::Mutex::new(ActRooms::default());
        let owner = std::thread::current().id();
        let (load, tx) = pending_rooms();
        let key = RoomKey { root: ".".into(), seed: 1, difficulty: 0 };
        assert!(state.lock().unwrap().request(key, |_| Some(load)).is_none());
        drain_room_jobs(&state, owner, || panic!("on-owner fallback cannot wait"));
        assert_eq!(state.lock().unwrap().jobs.len(), 1);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let released = std::cell::Cell::new(false);
                drain_room_jobs(&state, owner, || {
                    if !released.replace(true) {
                        assert!(state.try_lock().unwrap().jobs.is_empty());
                        tx.send(vec![]).unwrap();
                    }
                    false
                });
                assert!(released.get(), "drain polled its owned worker before returning");
            }).join().unwrap();
        });
        assert!(state.lock().unwrap().jobs.is_empty());
    }

    /// PERF.initial-load-shutdown: once the native close ends the process, a drain stops waiting for an open that is
    /// still loading and hands it back running; a finished open is still joined, and without the close the drain
    /// waits for the open to end (former behaviour).
    #[test]
    fn a_native_close_leaves_a_running_open_to_the_process_end() {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};
        use std::time::{Duration, Instant};
        let poll = Duration::from_millis(1);
        let done = std::thread::spawn(|| 7);
        while !done.is_finished() {
            std::thread::yield_now();
        }
        assert!(matches!(reap_opener(done, || true, poll), Ok(Ok(7))), "a finished open is joined");

        let (release, held) = mpsc::channel::<()>();
        let loading = std::thread::spawn(move || {
            let _ = held.recv();
            9
        });
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            flag.store(true, Ordering::SeqCst);
        });
        let t0 = Instant::now();
        let running = reap_opener(loading, || closed.load(Ordering::SeqCst), poll).expect_err("the loading open is left");
        assert!(t0.elapsed() >= Duration::from_millis(40), "the drain waited until the close");
        assert!(!running.is_finished(), "the open is still loading");
        closer.join().unwrap();
        release.send(()).unwrap();
        assert_eq!(running.join().unwrap(), 9);

        let (release, held) = mpsc::channel::<()>();
        let loading = std::thread::spawn(move || {
            let _ = held.recv();
            11
        });
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            release.send(()).unwrap();
        });
        assert!(matches!(reap_opener(loading, || false, poll), Ok(Ok(11))), "no close: the drain waits for the open");
        releaser.join().unwrap();
    }

    /// PERF.initial-load-shutdown: `D2R_EXIT_LEAVES_OPEN=0` keeps the drain waiting for the open.
    #[test]
    fn exit_leaves_open_switch() {
        assert!(leaves_open_on(None));
        assert!(leaves_open_on(Some("1")));
        assert!(!leaves_open_on(Some("0")));
        assert!(!leaves_open_on(Some(" 0 ")));
    }

    #[test]
    fn stage_keeps_native_4k_in_a_fitted_window() {
        let fitted = [1680, 945];
        let scene = Some([3840, 2160]);
        assert_eq!(first_open_extent(None, scene, fitted), scene);
        assert_eq!(first_open_extent(None, None, fitted), Some(fitted));
        assert_eq!(first_open_extent(Some([1920, 1080]), scene, fitted), Some([1920, 1080]));
        assert_eq!(first_open_extent(None, Some([7680, 4320]), fitted), Some(fitted));
        assert_eq!(first_open_extent(None, Some([3440, 1440]), fitted), Some(fitted));
        assert_eq!(first_open_extent(None, Some([1920, 1200]), fitted), Some([1920, 1200]));
    }

    #[test]
    fn hidden_door_frame_requires_a_presented_resident_uncovered_scene() {
        assert!(hidden_door_frame(true, true, true, false, false));
        assert!(!hidden_door_frame(false, true, true, false, false));
        assert!(!hidden_door_frame(true, false, true, false, false));
        assert!(!hidden_door_frame(true, true, false, false, false));
        assert!(!hidden_door_frame(true, true, true, true, false));
        assert!(!hidden_door_frame(true, true, true, false, true));
    }

    #[test]
    fn hidden_door_mode_rejects_removal_and_state_changes_during_rendering() {
        let opened = Some((2, 1));
        assert!(hidden_door_mode(2, opened, opened));
        assert!(!hidden_door_mode(5, opened, opened));
        assert!(!hidden_door_mode(2, opened, None));
        assert!(!hidden_door_mode(2, None, None));
        assert!(!hidden_door_mode(2, opened, Some((2, 3))));
    }

    #[test]
    fn surface_recovery_preserves_settled_native_and_packet_sizes() {
        let start = std::time::Instant::now();
        let ms = |n| start + std::time::Duration::from_millis(n);
        // Runtime extents clamp to 19:9 without quantization: 2560x945 clamps to 1995x945 (same packet, new native).
        let open = [1995, 945];
        for (native, packet) in [([3840, 2160], Some([3840, 2160])), ([2560, 945], None)] {
            let mut seen = Some((start, native));
            let (mut window, mut want) = (None, None);
            for at in [499, 500] {
                let owner = resize_controller(true, false);
                assert_eq!(owner, ResizeController::WaitingForSurface);
                assert!(!settle_live_resize(owner, &mut seen, &mut window, &mut want, open, ms(at)));
                assert_eq!((seen, window, want), (Some((start, native)), None, None));
            }
            let owner = resize_controller(true, true);
            assert!(settle_live_resize(owner, &mut seen, &mut window, &mut want, open, ms(501)));
            assert_eq!((seen, window.take(), want.take()), (None, Some(native), packet));
            assert!(settle_live_resize(owner, &mut seen, &mut window, &mut want, open, ms(502)));
            assert_eq!((window, want), (None, None));
        }
        let mut seen = Some((start, [3840, 2160]));
        assert_eq!(resize_controller(false, true), ResizeController::Reopen);
        assert_eq!(extent_reopen_rule(&mut seen, open, ms(500), true), Some([3840, 2160]));
    }

    /// Alt+Enter from a 1680x945 window to a 3840x2160 fullscreen reopens at 3840x2160 once
    /// the size held 500 ms; a drag's passing size, the same packet extent, or a size too small waits or stays.
    #[test]
    fn a_lasting_resize_to_4k_reopens_the_world_at_the_native_extent() {
        let t0 = std::time::Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        let mut seen = Some((t0, [3840, 2160]));
        assert_eq!(extent_reopen_rule(&mut seen, [1680, 945], ms(200), true), None, "still settling");
        assert!(seen.is_some(), "kept while settling");
        assert_eq!(extent_reopen_rule(&mut seen, [1680, 945], ms(500), true), Some([3840, 2160]));
        assert!(seen.is_none(), "consumed");
        assert_eq!(extent_reopen_rule(&mut seen, [1680, 945], ms(900), true), None, "nothing new");
        let mut same = Some((t0, [1680, 945]));
        assert_eq!(extent_reopen_rule(&mut same, [1680, 945], ms(600), true), None, "same runtime extent");
        let mut same_capped = Some((t0, [5120, 1440]));
        assert_eq!(extent_reopen_rule(&mut same_capped, [3040, 1440], ms(600), true), None, "same 19:9 capped extent");
        let mut back = Some((t0, [1920, 1017]));
        assert_eq!(extent_reopen_rule(&mut back, [3840, 2160], ms(600), true), Some([1920, 1017]), "back to the window");
        let mut tiny = Some((t0, [10, 10]));
        assert_eq!(extent_reopen_rule(&mut tiny, [1680, 945], ms(600), true), None, "below min runtime extent");
        let mut gated = Some((t0, [3840, 2160]));
        assert_eq!(extent_reopen_rule(&mut gated, [1680, 945], ms(600), false), None, "off by default (D2R_WORLD_EXTENT_REOPEN)");
    }

    #[test]
    fn alt_enter_to_4k_asks_the_live_resize_for_the_native_extent_once_settled() {
        let t0 = std::time::Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        let mut seen = Some((t0, [3840, 2160]));
        assert_eq!(live_want_rule(&mut seen, None, [1680, 945], ms(200)), None, "still settling");
        assert!(seen.is_some(), "kept while settling");
        assert_eq!(live_want_rule(&mut seen, None, [1680, 945], ms(500)), Some([3840, 2160]), "native 4K");
        assert!(seen.is_none(), "consumed");
        assert_eq!(live_want_rule(&mut seen, Some([3840, 2160]), [1680, 945], ms(900)), Some([3840, 2160]), "kept while pending");
        let mut back = Some((ms(1000), [1680, 945]));
        assert_eq!(live_want_rule(&mut back, Some([3840, 2160]), [1680, 945], ms(1600)), None, "back to the open extent cancels");
        let mut drag = Some((ms(1000), [2560, 1440]));
        assert_eq!(live_want_rule(&mut drag, Some([3840, 2160]), [1680, 945], ms(1100)), Some([3840, 2160]), "a new size settles first");
        assert_eq!(live_want_rule(&mut drag, Some([3840, 2160]), [1680, 945], ms(1500)), Some([2560, 1440]), "the latest size wins");
        let mut tiny = Some((t0, [10, 10]));
        assert_eq!(live_want_rule(&mut tiny, Some([3840, 2160]), [1680, 945], ms(600)), None, "below min runtime extent");
        let mut to_16_10 = Some((t0, [2560, 1600]));
        assert_eq!(live_want_rule(&mut to_16_10, None, [2560, 1440], ms(600)), Some([2560, 1600]), "16:9 to 16:10");
        let mut to_max1440 = Some((t0, [2560, 1369]));
        assert_eq!(live_want_rule(&mut to_max1440, None, [1600, 900], ms(600)), Some([2560, 1369]), "maximized 1440p");
        let mut to_21_9 = Some((t0, [3440, 1440]));
        assert_eq!(live_want_rule(&mut to_21_9, None, [1920, 1080], ms(600)), Some([3040, 1440]), "16:9 to 21:9 caps at 19:9");
        let mut to_32_9 = Some((t0, [5120, 1440]));
        assert_eq!(live_want_rule(&mut to_32_9, None, [3040, 1440], ms(600)), None, "21:9 to 32:9 keeps 19:9 scene extent");
        let mut to_5k = Some((t0, [5120, 2880]));
        assert_eq!(live_want_rule(&mut to_5k, None, [1920, 1080], ms(600)), Some([3861, 2172]), "5K clamps to pixel budget");
    }

    #[test]
    fn rejected_live_resize_retires_generation_for_subsequent_same_size_event() {
        use d2r_render::world_frame::ResizeOutput as Out;
        let open = [1600, 900];
        let target = [1920, 1080];
        for reason in ["preparation", "configuration"] {
            let mut active = None;
            let mut preparations = 0;
            let mut request = |size| {
                if active == size {
                    return Out::Idle;
                }
                active = size;
                let Some(size) = size else { return Out::Idle };
                preparations += 1;
                if preparations == 1 { Out::Rejected(reason.into()) } else { Out::Committed(size) }
            };
            assert!(matches!(drive_live_resize(Some(target), &mut request), Out::Rejected(_)));
            let now = std::time::Instant::now();
            let mut seen = Some((now, target));
            let retry = live_want_rule(&mut seen, None, open, now + EXTENT_SETTLE);
            assert_eq!(retry, Some(target));
            assert!(
                matches!(drive_live_resize(retry, &mut request), Out::Committed(s) if s == target),
                "same-size retry stayed idle after {reason} rejection"
            );
            assert_eq!(preparations, 2);
        }
        for result in [Out::Pending, Out::Idle, Out::Unsupported, Out::Committed(target)] {
            let mut calls = 0;
            let mut result = Some(result);
            let _ = drive_live_resize(Some(target), |_| {
                calls += 1;
                result.take().unwrap()
            });
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn runtime_render_extent_covers_native_aspects_and_caps() {
        let direct_cases = [
            [2560, 1600],
            [1920, 1200],
            [2560, 1369],
            [1366, 768],
            [1280, 960],
            [1920, 1080],
            [3840, 2160],
            [64, 64],
        ];
        for ext in direct_cases {
            let rendered = runtime_render_extent(ext).expect("direct extent");
            assert_eq!(rendered, ext, "direct zero-blit match for {ext:?}");
            let swap = swapchain_extent_for(ext, rendered, 8192, false);
            assert_eq!(rendered, swap, "direct zero-blit swap match for {ext:?}");
        }

        let capped_cases = [
            ([3440, 1440], [3040, 1440]),
            ([5120, 1440], [3040, 1440]),
            ([5120, 2160], [4095, 1940]),
            ([7680, 2160], [4095, 1940]),
            ([5120, 2880], [3861, 2172]),
            ([3840, 2400], [3663, 2289]),
        ];
        for (window, expected) in capped_cases {
            let rendered = runtime_render_extent(window).expect("capped extent");
            assert_eq!(rendered, expected, "capped render extent for {window:?}");
            assert_eq!(runtime_render_extent(rendered), Some(rendered), "idempotent for {window:?}");
            assert!(rendered[0] >= RUNTIME_MIN_DIM && rendered[1] >= RUNTIME_MIN_DIM);
            assert!(rendered[0] <= RUNTIME_MAX_DIM && rendered[1] <= RUNTIME_MAX_DIM);
            assert!(u64::from(rendered[0]) * u64::from(rendered[1]) <= RUNTIME_MAX_PIXELS);
            assert!(
                u64::from(rendered[0]) * RUNTIME_MAX_ASPECT_DEN
                    <= u64::from(rendered[1]) * RUNTIME_MAX_ASPECT_NUM
            );
            let swap = swapchain_extent_for(window, rendered, 8192, false);
            assert_eq!(swap, window);
            assert_ne!(rendered, swap, "AspectBlitter path for {window:?}");
        }

        for extreme in [[u32::MAX, 2_500_000_000], [u32::MAX, u32::MAX]] {
            let rendered = runtime_render_extent(extreme).expect("extreme extent clamps cleanly");
            assert_eq!(runtime_render_extent(rendered), Some(rendered), "idempotent for {extreme:?}");
            assert!(rendered[0] >= RUNTIME_MIN_DIM && rendered[1] >= RUNTIME_MIN_DIM);
            assert!(rendered[0] <= RUNTIME_MAX_DIM && rendered[1] <= RUNTIME_MAX_DIM);
            assert!(u64::from(rendered[0]) * u64::from(rendered[1]) <= RUNTIME_MAX_PIXELS);
            assert!(
                u64::from(rendered[0]) * RUNTIME_MAX_ASPECT_DEN
                    <= u64::from(rendered[1]) * RUNTIME_MAX_ASPECT_NUM
            );
        }

        for invalid in [[0, 0], [0, 1080], [1920, 0], [63, 64], [64, 63], [15, 9]] {
            assert_eq!(runtime_render_extent(invalid), None, "invalid extent {invalid:?}");
        }
    }

    #[test]
    fn open_extent_tracks_live_window_and_rebases_startup_size() {
        let mut rebased_to = None;
        let resolved = resolve_open_extent(None, None, [2560, 1440], Some([1680, 945]), |w| {
            rebased_to = Some(w);
            true
        });
        assert_eq!(resolved, Some([2560, 1440]));
        assert_eq!(rebased_to, Some([2560, 1440]));

        let native_16_10 = resolve_open_extent(None, None, [2560, 1600], Some([1600, 900]), |_| true);
        assert_eq!(native_16_10, Some([2560, 1600]));
        assert_eq!(swapchain_extent_for([2560, 1600], [2560, 1600], 8192, false), [2560, 1600]);

        let maximized_1440p = resolve_open_extent(None, None, [2560, 1369], Some([1600, 900]), |_| true);
        assert_eq!(maximized_1440p, Some([2560, 1369]));
        assert_eq!(swapchain_extent_for([2560, 1369], [2560, 1369], 8192, false), [2560, 1369]);

        let ultrawide = resolve_open_extent(None, None, [3440, 1440], Some([1600, 900]), |_| true);
        assert_eq!(ultrawide, Some([3040, 1440]));
        assert_eq!(swapchain_extent_for([3440, 1440], [3040, 1440], 8192, false), [3440, 1440]);
        assert_eq!(swapchain_extent_for([3440, 1440], [3040, 1440], 8192, true), [3040, 1440]);

        let five_k = resolve_open_extent(None, None, [5120, 2880], Some([1600, 900]), |_| true);
        assert_eq!(five_k, Some([3861, 2172]));
        assert_eq!(swapchain_extent_for([5120, 2880], [3861, 2172], 8192, false), [5120, 2880]);

        let explicit = resolve_open_extent(Some([3840, 2160]), None, [1600, 900], Some([1600, 900]), |_| true);
        assert_eq!(explicit, Some([3840, 2160]));

        let locked = resolve_open_extent(None, None, [2560, 1440], Some([1680, 945]), |_| false);
        assert_eq!(locked, Some([1680, 945]));
    }

    #[test]
    fn adopt_host_detects_resizes_queued_during_opening_and_aspect_mismatches() {
        assert!(!adopt_resize_needed([1920, 1080], [1920, 1080], [1920, 1080], false));
        assert!(!adopt_resize_needed([2560, 1600], [2560, 1600], [2560, 1600], false));
        assert!(!adopt_resize_needed([2560, 1369], [2560, 1369], [2560, 1369], false));
        assert!(!adopt_resize_needed([3040, 1440], [3440, 1440], [3440, 1440], false));
        assert!(!adopt_resize_needed([3861, 2172], [5120, 2880], [5120, 2880], false));
        assert!(adopt_resize_needed([1600, 900], [1600, 900], [3840, 2160], false));
        assert!(adopt_resize_needed([2560, 1440], [2560, 1440], [2560, 1600], false));
        assert!(adopt_resize_needed([1600, 900], [1600, 900], [2560, 1369], false));
        assert!(adopt_resize_needed([1920, 1080], [1920, 1080], [3440, 1440], false));
        assert!(adopt_resize_needed([3040, 1440], [3440, 1440], [5120, 1440], false));
        assert!(adopt_resize_needed([1920, 1080], [1920, 1080], [5120, 2880], false));
        assert!(!adopt_resize_needed([1600, 900], [1600, 900], [0, 0], false));
        assert!(!adopt_resize_needed([1600, 900], [1600, 900], [3840, 2160], true));
    }

    #[test]
    fn aspect_fit_mapping_preserves_aspect_and_pixel_aligned_picking() {
        for native in [[1920, 1080], [2560, 1600], [2560, 1369], [1366, 768], [1280, 960]] {
            assert_eq!(aspect_fit_rect(native, native), [0.0, 0.0, native[0] as f32, native[1] as f32]);
            assert_eq!(map_scene_point_to_swap([500.0, 300.0], native, native), [500.0, 300.0]);
            assert_eq!(map_scene_rect_to_swap([100.0, 200.0, 50.0, 80.0], native, native), [100.0, 200.0, 50.0, 80.0]);
            assert_eq!(map_swap_point_to_scene([500.0, 300.0], native, native), Some([500.0, 300.0]));
        }

        assert_eq!(aspect_fit_rect([3040, 1440], [3440, 1440]), [200.0, 0.0, 3040.0, 1440.0]);
        assert_eq!(map_scene_rect_to_swap([100.0, 200.0, 50.0, 80.0], [3040, 1440], [3440, 1440]), [300.0, 200.0, 50.0, 80.0]);
        assert_eq!(map_swap_point_to_scene([0.0, 720.0], [3040, 1440], [3440, 1440]), None);
        assert_eq!(map_swap_point_to_scene([199.5, 720.0], [3040, 1440], [3440, 1440]), None);
        assert_eq!(map_swap_point_to_scene([3240.5, 720.0], [3040, 1440], [3440, 1440]), None);
        assert_eq!(map_swap_point_to_scene([200.0, 0.0], [3040, 1440], [3440, 1440]), Some([0.0, 0.0]));
        assert_eq!(map_swap_point_to_scene([1720.0, 720.0], [3040, 1440], [3440, 1440]), Some([1520.0, 720.0]));
        assert_eq!(map_swap_point_to_scene([3240.0, 1440.0], [3040, 1440], [3440, 1440]), Some([3040.0, 1440.0]));

        assert_eq!(aspect_fit_rect([3040, 1440], [5120, 1440]), [1040.0, 0.0, 3040.0, 1440.0]);
        assert_eq!(map_swap_point_to_scene([1039.0, 720.0], [3040, 1440], [5120, 1440]), None);
        assert_eq!(map_swap_point_to_scene([4081.0, 720.0], [3040, 1440], [5120, 1440]), None);
        assert_eq!(map_swap_point_to_scene([2560.0, 720.0], [3040, 1440], [5120, 1440]), Some([1520.0, 720.0]));

        assert_eq!(aspect_fit_rect([3861, 2172], [5120, 2880]), [0.0, 0.0, 5120.0, 2880.0]);
        let center_scene = map_swap_point_to_scene([2560.0, 1440.0], [3861, 2172], [5120, 2880]).expect("5K center");
        assert_eq!(center_scene, [1930.5, 1086.0]);
        assert_eq!(map_scene_point_to_swap(center_scene, [3861, 2172], [5120, 2880]), [2560.0, 1440.0]);
        assert_eq!(map_scene_rect_to_swap([0.0, 0.0, 3861.0, 2172.0], [3861, 2172], [5120, 2880]), [0.0, 0.0, 5120.0, 2880.0]);
    }

    /// bug 2: a closed world's failure (live: `monster kind tyrael2` withheld on demand in Act IV)
    /// no longer refuses the next world's open; `D2R_CLIENT_CLOSE_REFUSES=1` keeps the former refusal.
    #[test]
    fn a_closed_worlds_failure_does_not_refuse_the_next_open() {
        assert!(!close_refuses(None) && !close_refuses(Some("0")) && close_refuses(Some("1")));
        if std::env::var_os("D2R_CLIENT_CLOSE_REFUSES").is_some() {
            return;
        }
        let failed = "monster kind tyrael2: walk: Source animation not found: walk".to_owned();
        *CLOSING.lock().unwrap_or_else(|p| p.into_inner()) = Some(WorldClose::Finished(Err(failed)));
        assert_eq!(join_close_for_open(), Ok(()), "the open goes on");
        assert!(CLOSING.lock().unwrap_or_else(|p| p.into_inner()).is_none(), "the close was joined");
        assert_eq!(join_close_for_open(), Ok(()), "no close running");
    }

    #[cfg(d2r_world_host)]
    #[test]
    #[ignore = "installed Act I generator with an isolated room cache"]
    fn installed_room_error_does_not_hide_the_camp_moor_seam() {
        use std::time::{Duration, Instant};
        let messages = [
            [0x07, 0x80, 0x03, 0x60, 0x04, 1],
            [0x07, 0x80, 0x03, 0x68, 0x04, 1],
            [0x07, 0x88, 0x03, 0x68, 0x04, 2],
        ].map(|bytes| RoomMessage::parse(&bytes).unwrap());
        let identity = WorldIdentity { act: 0, area: 1, seed: 179_150_518 };
        let camp = Position { x: 4519, y: 5656 };
        let moor = Position { x: 4520, y: 5656 };
        let read = |difficulty, player| {
            let start = Instant::now();
            loop {
                let found = act1_revealed_level(identity, difficulty, player, &messages);
                let state = ACT1_ROOMS.lock().unwrap();
                if state.jobs.is_empty() {
                    let key = RoomKey { root: world_root(), seed: identity.seed, difficulty };
                    return (found, state.get(&key).map(|rects| rects.len()));
                }
                drop(state);
                assert!(start.elapsed() < Duration::from_secs(60), "room worker did not retire");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // Unsupported difficulty takes the real resolver error path.
        let failed = read(3, camp);
        let before = read(0, camp);
        let after = read(0, moor);
        eprintln!("room error {failed:?}, camp {before:?}, moor {after:?}");
        assert_eq!((before.0, after.0), (Some(1), Some(2)));
        assert!(before.1.is_some_and(|n| n > 0));
        assert_eq!(before.1, after.1);
        assert_eq!(failed, (None, None), "resolver error became a cache hit");
    }

    #[test]
    fn mixed_reveals_follow_the_confirmed_player_through_the_live_camp_moor_seam() {
        let mut area = d2_gs::area_state::AreaState::new();
        let on_room = |bytes: &[u8]| RoomMessage::parse(bytes).unwrap();
        let camp = on_room(&[0x07, 0x80, 0x03, 0x60, 0x04, 1]); // [896, 1120]
        let camp_gate = on_room(&[0x07, 0x80, 0x03, 0x68, 0x04, 1]); // [896, 1128]
        let moor = on_room(&[0x07, 0x88, 0x03, 0x68, 0x04, 2]); // [904, 1128]
        for room in [camp, camp_gate, moor] {
            area.on_room(&room);
        }
        let same_origin_neighbour = RoomMessage { level: 3, ..moor };
        area.on_room(&same_origin_neighbour);
        area.on_room(&RoomMessage { added: false, ..same_origin_neighbour });
        assert_eq!(area.revealed_rooms().collect::<Vec<_>>(), [camp, camp_gate, moor]);

        // Matching stock generated rectangles for the recorded live act seed. The 0x07 for Moor
        // arrives while the player still stands in Camp.
        let rooms = [(1, [896, 1120, 8, 8]), (1, [896, 1128, 8, 8]), (2, [904, 1128, 8, 8])];
        let id = WorldIdentity { act: 0, area: 1, seed: 179_150_518 };
        let resolve = |seed: WorldIdentity, difficulty, player, revealed: &[RoomMessage]| {
            assert_eq!((seed, difficulty), (id, 0));
            confirmed_act1_room(player, revealed, &rooms).map(|r| r.0)
        };
        let mut snapshot = Snapshot {
            difficulty: Some(0),
            world_identity: Some(id),
            world_level: area.current_level().map(u16::from),
            world_rooms: area.revealed_rooms().collect(),
            ..Default::default()
        };
        let place = |snapshot: &mut Snapshot, x, y| {
            snapshot.world_pointer = Some(Arc::new(crate::world_pointer::PointerSnapshot {
                player: Some(Position { x, y }),
                ..Default::default()
            }));
        };
        place(&mut snapshot, 4480, 5635);
        assert_eq!(open_target_with(&snapshot, resolve, |_, _, _, _| None), Some((id, 1, 0)));
        place(&mut snapshot, 4519, 5656);
        assert_eq!(open_target_with(&snapshot, resolve, |_, _, _, _| None), Some((id, 1, 0)));
        place(&mut snapshot, 4520, 5656);
        assert_eq!(open_target_with(&snapshot, resolve, |_, _, _, _| None), Some((id, 2, 0)));
        place(&mut snapshot, 4536, 5656);
        assert_eq!(open_target_with(&snapshot, resolve, |_, _, _, _| None), Some((id, 2, 0)));
        assert_eq!(confirmed_act1_room(Position { x: 4536, y: 5656 }, &[camp, camp_gate], &rooms), None);

        // A waypoint at a level border. AUTHORED rectangles and
        // rooms (not installed data); the player position is the server's of the live run (3778, 5108).
        let border = [(110u16, [760, 1000, 240, 40]), (111, [520, 1000, 240, 40])];
        let (foothills, highlands) = (on_room(&[0x07, 0xF8, 0x02, 0xFC, 0x03, 110]), on_room(&[0x07, 0xF0, 0x02, 0xFC, 0x03, 111]));
        let act5 = WorldIdentity { act: 4, area: 109, seed: 7 };
        let mut landed = Snapshot {
            difficulty: Some(0),
            world_identity: Some(act5),
            world_level: None,
            world_rooms: vec![foothills, highlands],
            ..Default::default()
        };
        place(&mut landed, 3778, 5108);
        let never = |_: WorldIdentity, _: usize, _: Position, _: &[RoomMessage]| -> Option<u16> { panic!("not an Act I Camp/Moor reveal") };
        let by_rect = |identity: WorldIdentity, difficulty, player, revealed: &[RoomMessage]| {
            assert_eq!((identity, difficulty), (act5, 0));
            level_of_tile(player, revealed, &border)
        };
        assert_eq!(open_target_with(&landed, never, |_, _, _, _| None), None, "as before: rooms of two levels name no level");
        assert_eq!(open_target_with(&landed, never, by_rect), Some((act5, 111, 0)), "the level whose rectangle holds the player");
        place(&mut landed, 3800, 5108);
        assert_eq!(open_target_with(&landed, never, by_rect), Some((act5, 110, 0)), "one tile east: the Bloody Foothills");
        assert_eq!(room_levels(&landed.world_rooms), [110, 111]);
        let at = Position { x: 3778, y: 5108 };
        assert_eq!(level_of_tile(at, &[foothills], &border), None, "a level with no revealed room is not chosen");
        assert_eq!(level_of_tile(at, &[foothills, highlands], &[border[0], (111, [520, 1000, 240, 40]), (112, [700, 1000, 60, 40])]), Some(111), "an unrevealed level's rectangle does not count");
        let overlap = [(110u16, [700, 1000, 300, 40]), (111, [520, 1000, 240, 40])];
        assert_eq!(level_of_tile(at, &[foothills, highlands], &overlap), None, "two rectangles hold the tile: unknown");
        assert_eq!(level_of_tile(at, &[foothills, highlands], &[]), None, "no rectangles: unknown");
        assert!(!act1_mixed(act5, &landed.world_rooms));
        assert!(act1_mixed(WorldIdentity { act: 0, area: 1, seed: 7 }, &[moor]));
        assert_eq!(confirmed_act1_room(Position { x: 4536, y: 5656 }, &[moor], &[(1, [904, 1128, 8, 8])]), None);

        // A player beyond the Camp and Moor rectangles stands in the one other revealed level (live run
        // 16, Cold Plains by the Moor seam); inside a stock rectangle that is not confirmed, or with two others, none.
        let plains = RoomMessage { level: 3, tile_x: 920, tile_y: 1100, added: true };
        let far = Position { x: 4610, y: 5510 };
        assert_eq!(revealed_act1_level(far, &[moor, plains], &rooms), Some(3));
        assert_eq!(revealed_act1_level(Position { x: 4536, y: 5656 }, &[moor, plains], &rooms), Some(2));
        assert_eq!(revealed_act1_level(Position { x: 4536, y: 5656 }, &[camp, plains], &rooms), None);
        assert_eq!(revealed_act1_level(far, &[moor, plains, RoomMessage { level: 4, ..plains }], &rooms), None);
        assert_eq!(revealed_act1_level(far, &[moor, plains], &[]), None);

        let camp = open_request(&id, 1, 0, [1280, 720]);
        let moor = open_request(&id, 2, 0, [1280, 720]);
        assert!(changes_scene_target(id, &camp, id, &moor));
        assert_eq!(level_change(&camp, &moor), LevelChange::Same);
        let after_warp = WorldIdentity { act: 1, area: 40, seed: id.seed };
        assert!(changes_scene_target(id, &moor, after_warp, &open_request(&after_warp, 40, 0, [1280, 720])));
        // A same-act waypoint to Cold Plains (no act load) reopens on the plan change.
        let cold_plains = open_request(&id, 3, 0, [1280, 720]);
        assert!(changes_scene_target(id, &camp, id, &cold_plains));
        // Same when Cold Plains is in the Camp's open-border group plan (installed
        // tables), Reopen when the group is not computed (no installed data) or off.
        let same_plan = camp.plan_level() == cold_plains.plan_level();
        assert_eq!(level_change(&camp, &cold_plains), if same_plan { LevelChange::Same } else { LevelChange::Reopen });
        assert!(!changes_scene_target(id, &cold_plains, id, &cold_plains.clone()));

        // Same-act dungeon warp (Lut Gholein 40 -> Harem Level 1 50) keeps a Vis-linked
        // level-40 room in `world_rooms`; once the hero tile is inside level 50's DRLG rectangle, `open_target_with`
        // resolves 50 and `level_change` reopens instead of staying on the Lut Gholein plan in a black void.
        let act2 = WorldIdentity { act: 1, area: 40, seed: 938539311 };
        let lut_room = RoomMessage { level: 40, tile_x: 1000, tile_y: 1024, added: true };
        let harem_room = RoomMessage { level: 50, tile_x: 2000, tile_y: 1008, added: true };
        let rects = [(40u16, [980, 990, 80, 80]), (50u16, [1980, 990, 60, 60])];
        let mut warped = Snapshot::default();
        warped.world_identity = Some(act2);
        warped.difficulty = Some(0);
        warped.world_rooms = vec![lut_room, harem_room];
        place(&mut warped, 10005, 5043);
        let target = open_target_with(&warped, never, |_, _, p, r| level_of_tile(p, r, &rects));
        assert_eq!(target, Some((act2, 50, 0)));
        let open40 = open_request(&act2, 40, 0, [1280, 720]);
        let open50 = open_request(&act2, 50, 0, [1280, 720]);
        assert!(changes_scene_target(act2, &open40, act2, &open50));
        assert_eq!(level_change(&open40, &open50), LevelChange::Reopen);
    }

    /// A ready world stays visible when the focus has no drawn floor (for example, on the camp waypoint).
    /// The host gate decides before the first ready frame and when the switch is off.
    #[test]
    fn ready_world_stays_visible_without_a_floor_at_the_waypoint() {
        assert!(present_gate_rule(true, false, true), "the host's gate shows a frame before ready");
        assert!(!present_gate_rule(false, false, true), "before ready the loading screen covers a refused frame");
        assert!(present_gate_rule(false, true, true), "a ready world stays shown");
        assert!(!present_gate_rule(false, true, false), "switch off: the former gate");
        assert!(present_gate_rule(true, true, false));
    }

    #[test]
    fn hd_avatar_ready_admits_reveal_timeout_without_avatar() {
        assert!(!hd_avatar_ready(false, None));
        assert!(!hd_avatar_ready(false, Some(reveal::How::Former)));
        assert!(!hd_avatar_ready(false, Some(reveal::How::Complete)));
        assert!(hd_avatar_ready(false, Some(reveal::How::TimedOut)));
        assert!(hd_avatar_ready(true, Some(reveal::How::Complete)));
        assert!(hd_avatar_ready(true, None));
    }

    #[test]
    fn harrogath_entry_samples_the_current_local_server_placement() {
        use crate::connected_movement::ConfirmedHero;
        use crate::play::movement::MovementLane;
        use std::time::{Duration, Instant};

        let mut world = ClientWorld::new("Sage");
        let town = Arc::new(TownNpcList::default());
        let mut pointer = PointerProducer::new(Default::default(), StashBinding::new(None), None);
        let mut movement = MovementLane::new(None, true, false);
        let start = Instant::now();
        let mut tick = 0u64;
        let mut publish = |packet: &[u8]| {
            tick += 1;
            let (event, used) = decode_world(packet).unwrap().unwrap();
            assert_eq!(used, packet.len());
            world.apply(&event);
            pointer.on_event(&event, &world);
            movement.observe(&event, world.position, world.player_id, tick);
            let hero = ConfirmedHero::read(&world, pointer.identity());
            let snapshot = Snapshot {
                difficulty: Some(2),
                world_identity: pointer.identity(),
                world_level: world.current_level(),
                world_pointer: Some(pointer.publish(&world, &town, tick)),
                ..Default::default()
            };
            let view = movement.view(start);
            let focus = view.focus(start + Duration::from_millis(tick));
            (
                open_target(&snapshot).map(|(_, level, _)| level),
                snapshot.world_pointer.as_ref().unwrap().player,
                hero.map(local_hero).map(|h| h.ground_hd),
                focus.map(crate::world_feed::ground_hd),
                view.placement_epoch,
            )
        };

        // Authored first assignment and later reassignment. The first point is deliberately distinct.
        let act = [0x03, 4, 17, 0, 0, 0, 109, 0, 8, 0, 0, 0];
        let room = [0x07, 0xe8, 3, 0xe8, 3, 109];
        let mut own = [0u8; 26];
        own[..6].copy_from_slice(&[0x59, 7, 0, 0, 0, 4]);
        own[6..10].copy_from_slice(b"Sage");
        own[22..24].copy_from_slice(&5061u16.to_le_bytes());
        own[24..26].copy_from_slice(&5082u16.to_le_bytes());
        let mut place = [0x15, 0, 7, 0, 0, 0, 0, 0, 0, 0, 1];
        place[6..8].copy_from_slice(&5098u16.to_le_bytes());
        place[8..10].copy_from_slice(&5023u16.to_le_bytes());
        let mut peer = place;
        peer[2] = 9;
        let mut npc = place;
        npc[1] = 1;

        let epoch = publish(&act).4;
        let empty = (None, None, None, None, epoch);
        assert_eq!(publish(&room), empty);
        let early = publish(&own);
        let early_hd = Some([10122.0, 10164.0]);
        assert_eq!(early, (Some(109), Some(Position { x: 5061, y: 5082 }), early_hd, early_hd, epoch));
        assert_eq!(publish(&peer), early);
        assert_eq!(publish(&npc), early);
        let later = publish(&place);
        let later_hd = Some([10196.0, 10046.0]);
        assert_eq!(later, (Some(109), Some(Position { x: 5098, y: 5023 }), later_hd, later_hd, epoch));
        assert_ne!(early.2, later.2); // An already captured open-thread prime could still hold the first value.
        let retired = publish(&[0x05]);
        assert!(retired.4 > epoch);
        assert_eq!(retired, (None, None, None, None, retired.4));
        let next_epoch = publish(&act).4;
        assert!(next_epoch > retired.4);
        assert_eq!(publish(&room), (None, None, None, None, next_epoch));
        assert_eq!(publish(&peer), (None, None, None, None, next_epoch));
        assert_eq!(publish(&place), (later.0, later.1, later.2, later.3, next_epoch));
    }

    #[test]
    fn act_replacement_waits_for_a_fresh_player_and_the_players_level() {
        let inbox = CommandInbox::default();
        let npcs = Arc::new(TownNpcList::default());
        let mut pointer = PointerProducer::new(Default::default(), StashBinding::new(None), Some(inbox.clone()));
        let mut world = ClientWorld::new("Sage");
        let mut now_ms = 0;
        let mut publish = |packets: &[&[u8]]| {
            for bytes in packets {
                let (event, used) = decode_world(bytes).unwrap().unwrap();
                assert_eq!(used, bytes.len());
                world.apply(&event);
                pointer.on_event(&event, &world);
            }
            now_ms += 1;
            let snapshot = Snapshot {
                difficulty: Some(0),
                world_identity: pointer.identity(),
                world_level: world.current_level(),
                world_pointer: Some(pointer.publish(&world, &npcs, now_ms)),
                ..Default::default()
            };
            (snapshot, world.player_id)
        };

        let mut player = [0; 26];
        player[..6].copy_from_slice(&[0x59, 7, 0, 0, 0, 1]);
        player[6..10].copy_from_slice(b"Sage");
        player[22..26].copy_from_slice(&[0x88, 0x13, 0xEC, 0x13]);
        let act_i = [0x03, 0, 7, 0, 0, 0, 1, 0, 8, 0, 0, 0];
        let act_ii = [0x03, 1, 7, 0, 0, 0, 40, 0, 8, 0, 0, 0];
        let room_i = [0x07, 100, 0, 200, 0, 1];
        let room_ii_town = [0x07, 110, 0, 210, 0, 40];
        let room_ii_other = [0x07, 120, 0, 220, 0, 41];
        let remove_town = [0x08, 110, 0, 210, 0, 40];
        let other_player = [0x15, 0, 8, 0, 0, 0, 0x98, 0x13, 0xFC, 0x13, 1];
        let local_player = [0x15, 0, 7, 0, 0, 0, 0x98, 0x13, 0xFC, 0x13, 1];

        let (mut first, id) = publish(&[&act_i, &room_i, &player]);
        assert_eq!(id, Some(7));
        let (old, level, difficulty) = open_target(&first).unwrap();
        assert_eq!((old.act, level, difficulty), (0, 1, 0));
        let old_actor = ActorKey { id: ServerUnitId(12), spawn: 1 };
        Arc::make_mut(first.world_pointer.as_mut().unwrap()).units.push(PointerUnit {
            key: old_actor, depth: 1., hoverable: true,  corpse: false, allied_pet: false, owned_pet_assignment: None, pet: false, interact: false, title: None,
        });
        let old_bounds = FrameBounds {
            units: vec![((1u64 << 32) | 12, [100., 100., 40., 40.])],
            ..Default::default()
        };
        let picks = |snapshot: &Snapshot| frame_picks(snapshot.world_pointer.as_deref(), Some(&old_bounds), [1280., 720.]);
        assert_eq!(hover(&picks(&first).unwrap(), [120., 120.], &[]), Some(WorldPick::Monster(old_actor)));
        let extent = [1280, 720];
        let first = open_request(&old, level, difficulty, extent);

        let (unloaded, id) = publish(&[&[0x05]]);
        assert_eq!(id, Some(7));
        assert_eq!(unloaded.world_level, None);
        assert_eq!(unloaded.world_pointer.as_ref().unwrap().player, None);
        assert!(open_target(&unloaded).is_none());
        assert!(picks(&unloaded).is_none());

        let (loading, _) = publish(&[&act_ii]);
        let next = loading.world_identity.unwrap();
        assert_eq!((next.act, next.area, next.seed), (1, 40, old.seed));
        assert!(open_target(&loading).is_none());
        assert!(inbox.drain_for_world(old).is_none(), "the old host cannot consume the next reset");

        let (room_only, _) = publish(&[&room_ii_other, &other_player]);
        assert_eq!(room_only.world_level, Some(41));
        assert!(open_target(&room_only).is_none(), "another player's position cannot place us");
        let (ambiguous, _) = publish(&[&room_ii_town, &local_player]);
        assert_eq!(ambiguous.world_pointer.as_ref().unwrap().player, Some(Position { x: 5016, y: 5116 }));
        assert!(open_target(&ambiguous).is_none(), "mixed rooms cannot select a level");

        let (ready, _) = publish(&[&remove_town]);
        let (identity, level, difficulty) = open_target(&ready).unwrap();
        assert_eq!((identity, level), (next, 41));
        let replacement = open_request(&identity, level, difficulty, extent);
        assert_eq!((replacement.level.as_str(), replacement.seed, replacement.extent), ("41", old.seed, extent));
        assert!(hover(&picks(&ready).unwrap(), [120., 120.], &[]).is_none(),
                "the old actor cannot be joined to its old bounds after the act reset");
        assert_eq!(level_change(&first, &replacement), LevelChange::Reopen);
        assert!(frame_picks(ready.world_pointer.as_deref(), None, [1280., 720.]).is_none(),
                "the replacement exposes no picks before its own ready frame");
        assert!(matches!(inbox.drain_for_world(next).unwrap().as_slice(),
            [UnitCommand::Reset(Some(identity))] if *identity == next));

        // A fresh 0x03 also clears placement if a stream has no preceding 0x05.
        let (direct, _) = publish(&[&act_i, &room_i]);
        assert_eq!(direct.world_level, Some(1));
        assert!(open_target(&direct).is_none());
    }

    #[test]
    fn overlay_slot_router_isolates_hd_and_legacy_serials_across_roundtrip_and_fallback() {
        use std::collections::BTreeMap;
        use crate::wire::unit_overlay_visual::{asset_attachment, OverlayCommand, OverlayRecipient};
        use crate::world::SkillOwner;
        use d2r_render::world_frame::unit_overlay::{OverlayPose, StagedOverlayOwner, StagedOverlays};

        struct MockBackend {
            next_serial: u64,
            active: BTreeMap<u64, u16>,
            started: Vec<(u64, u16)>,
            cut: Vec<u64>,
            foreign_calls: usize,
        }

        impl MockBackend {
            fn new() -> Self {
                Self {
                    next_serial: 1,
                    active: BTreeMap::new(),
                    started: Vec::new(),
                    cut: Vec::new(),
                    foreign_calls: 0,
                }
            }
        }

        impl StagedOverlays for MockBackend {
            fn overlay_pose(&self, owner: StagedOverlayOwner) -> Option<OverlayPose> {
                matches!(owner, StagedOverlayOwner::Local(7))
                    .then(|| OverlayPose::new([100.0, 0.0, 80.0], 0.0, false))
                    .flatten()
            }
            fn overlay_ready(&self, _row: u16) -> bool { true }
            fn overlay_playing(&self, serial: u64) -> bool { self.active.contains_key(&serial) }
            fn start_overlay(&mut self, row: u16, _pose: OverlayPose) -> Option<u64> {
                let s = self.next_serial;
                self.next_serial += 1;
                self.active.insert(s, row);
                self.started.push((s, row));
                Some(s)
            }
            fn follow_overlay(&mut self, serial: u64, _pose: OverlayPose) {
                if !self.active.contains_key(&serial) {
                    self.foreign_calls += 1;
                }
            }
            fn cut_overlay(&mut self, serial: u64) {
                if self.active.remove(&serial).is_none() {
                    self.foreign_calls += 1;
                }
                self.cut.push(serial);
            }
        }

        let owner_assign = SkillOwner::for_test(7, 1);
        let hero = OverlayRecipient::Local { id: 7, assignment: owner_assign };
        let hold_a = asset_attachment(hero, 1).expect("overlay row 1");
        let hold_b = asset_attachment(hero, 42).expect("overlay row 42");
        let once_c = asset_attachment(hero, 26).expect("overlay row 26");

        let mut router = OverlaySlotRouter::default();
        let mut hd = MockBackend::new();
        let mut legacy = MockBackend::new();

        // 1. HD frame starts hold_a with HD serial 1.
        router.render_hd(vec![OverlayCommand::Hold(hold_a)], &mut hd, Some(owner_assign));
        assert_eq!(hd.active.len(), 1);
        assert_eq!(hd.active[&1], 1);
        assert!(legacy.active.is_empty());

        // 2. Switch HD -> Classic: legacy receives hold_a + hold_b with its own serials 1 & 2.
        let cmds = vec![OverlayCommand::Hold(hold_b)];
        router.render_legacy(&cmds, &mut legacy, Some(owner_assign));
        router.commit_legacy(&cmds);
        assert_eq!(legacy.active.len(), 2);
        assert!(legacy.active.values().any(|&r| r == 1));
        assert!(legacy.active.values().any(|&r| r == 42));

        // 3. While in Classic, cut hold_a; only hold_b remains active in Classic.
        let cut_a = vec![OverlayCommand::Cut(hero, 1)];
        router.render_legacy(&cut_a, &mut legacy, Some(owner_assign));
        router.commit_legacy(&cut_a);
        assert_eq!(legacy.active.len(), 1);
        assert!(legacy.active.values().all(|&r| r == 42));

        // 4. Return Classic -> HD: legacy clears all classic serials; HD cuts old serial 1 (hold_a) and starts only hold_b.
        router.clear_legacy(&mut legacy, Some(owner_assign));
        assert!(legacy.active.is_empty());
        router.render_hd(Vec::new(), &mut hd, Some(owner_assign));
        assert_eq!(hd.cut, vec![1], "prior 3D overlay serial 1 must be cut cleanly");
        assert_eq!(hd.active.len(), 1);
        assert_eq!(*hd.active.values().next().unwrap(), 42);

        // 5. Failed legacy frame falls back to HD without double-applying commands or leaking legacy serials.
        let fallback_cmds = vec![OverlayCommand::Once(once_c)];
        router.render_legacy(&fallback_cmds, &mut legacy, Some(owner_assign));
        assert!(!legacy.active.is_empty());
        router.clear_legacy(&mut legacy, Some(owner_assign));
        assert!(legacy.active.is_empty());
        let hd_starts_before = hd.started.len();
        router.render_hd(fallback_cmds, &mut hd, Some(owner_assign));
        let new_once_starts = hd.started[hd_starts_before..].iter().filter(|&&(_, r)| r == 26).count();
        assert_eq!(new_once_starts, 1, "fallback must apply once_c exactly once on HD");
        assert_eq!(hd.foreign_calls, 0);
        assert_eq!(legacy.foreign_calls, 0);
    }
    #[test]
    fn world_ui_mode_distinguishes_classic_active_from_hd_fallback() {
        use d2r_render::d2r_legacy::blit::LegacyAspectMode;
        use d2r_render::world_host::legacy::LegacyUiViewport;
        use d2r_ui::assets::UiMode;

        let vp = LegacyUiViewport {
            rect: [240.0, 0.0, 1440.0, 1080.0],
            ref_size: [800.0, 600.0],
            aspect: LegacyAspectMode::Pillarbox4x3,
        };
        assert_eq!(
            world_ui_mode(true, Some(vp)),
            UiMode::classic(d2r_ui::draw::Rect::new(240.0, 0.0, 1440.0, 1080.0), [800.0, 600.0])
        );
        let wide_vp = LegacyUiViewport {
            rect: [0.6, 0.0, 1918.8, 1080.0],
            ref_size: [1066.0, 600.0],
            aspect: LegacyAspectMode::WidescreenFit,
        };
        assert_eq!(
            world_ui_mode(true, Some(wide_vp)),
            UiMode::classic(d2r_ui::draw::Rect::new(0.6, 0.0, 1918.8, 1080.0), [1066.0, 600.0])
        );
        // Open world that fell back to 3D HD reports UiMode::Hd instead of None.
        assert_eq!(world_ui_mode(false, Some(vp)), UiMode::Hd);
        assert_eq!(world_ui_mode(false, Some(wide_vp)), UiMode::Hd);
        assert_eq!(world_ui_mode(false, None), UiMode::Hd);
        assert_eq!(world_ui_mode(true, None), UiMode::Hd);
    }

    static LEGACY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn legacy_2d_frame_refreshes_the_frame_watchdog_heartbeat() {
        use d2r_render::world_limits::{heartbeat_beat, heartbeat_ms};
        use std::time::Duration;

        let _guard = LEGACY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        heartbeat_beat();
        let armed = heartbeat_ms();
        assert_ne!(armed, 0);
        std::thread::sleep(Duration::from_millis(30));
        let mut gate = Legacy2dGate::default();
        note_legacy_frame_presented(&mut gate, true, || {});
        assert!(heartbeat_ms() >= armed + 30, "{} after {armed}", heartbeat_ms());
    }

    #[test]
    fn legacy_2d_travel_and_respawn_clears_loadscreen_pauses_uploads_and_resumes_hd() {
        use d2r_render::map_particles::castspawn;

        let _guard = LEGACY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        castspawn::set_legacy_2d(false);
        castspawn::terrain([1246.0, 926.0], true);
        castspawn::terrain([306.0, 536.0], false);
        assert!(castspawn::travelling());
        assert!(crate::ui::spawn_waiting());

        let mut gate = Legacy2dGate::default();
        let mut pauses = 0usize;
        note_legacy_frame_presented(&mut gate, false, || pauses += 1);
        assert_eq!(pauses, 1);
        assert!(!castspawn::travelling());
        assert!(!crate::ui::spawn_waiting());

        note_legacy_frame_presented(&mut gate, true, || pauses += 1);
        assert_eq!(pauses, 1);
        assert!(!crate::ui::spawn_waiting());

        gate.exit();
        assert!(!castspawn::legacy_2d());
        assert!(!castspawn::travelling());
        assert!(!crate::ui::spawn_waiting());

        castspawn::terrain([306.0, 536.0], true);
        castspawn::terrain([1500.0, 900.0], false);
        assert!(castspawn::travelling());
        castspawn::terrain([1500.0, 900.0], true);
        assert!(!castspawn::travelling());

        {
            let mut scoped = Legacy2dGate::default();
            scoped.enter();
            assert!(castspawn::legacy_2d());
        }
        assert!(!castspawn::legacy_2d(), "dropping Legacy2dGate restores HD gating");
    }

    #[test]
    fn legacy_target_reuse_tracks_extent_format_and_zero_size() {
        let fmt = wgpu::TextureFormat::Bgra8UnormSrgb;
        let alt = wgpu::TextureFormat::Rgba8UnormSrgb;
        assert!(!legacy_target_matches(None, [1920, 1080], fmt));
        assert!(legacy_target_matches(Some(([1920, 1080], fmt)), [1920, 1080], fmt));
        assert!(!legacy_target_matches(Some(([1920, 1080], fmt)), [2560, 1440], fmt));
        assert!(!legacy_target_matches(Some(([1920, 1080], fmt)), [1920, 1080], alt));
        assert!(!legacy_target_matches(Some(([0, 1080], fmt)), [0, 1080], fmt));
        assert!(!legacy_target_matches(Some(([1920, 0], fmt)), [1920, 0], fmt));
    }

    #[test]
    fn legacy_present_mode_selects_direct_copy_or_blit_fallback() {
        let fmt = wgpu::TextureFormat::Bgra8UnormSrgb;
        let alt = wgpu::TextureFormat::Rgba8Unorm;
        let copy_dst = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST;
        let render_only = wgpu::TextureUsages::RENDER_ATTACHMENT;

        assert_eq!(
            legacy_present_mode([1920, 1080], fmt, [1920, 1080], fmt, copy_dst),
            LegacyPresentMode::DirectCopy
        );
        assert_eq!(
            legacy_present_mode([1920, 1080], fmt, [2560, 1440], fmt, copy_dst),
            LegacyPresentMode::Blit
        );
        assert_eq!(
            legacy_present_mode([1920, 1080], fmt, [1920, 1080], alt, copy_dst),
            LegacyPresentMode::Blit
        );
        assert_eq!(
            legacy_present_mode([1920, 1080], fmt, [1920, 1080], fmt, render_only),
            LegacyPresentMode::Blit
        );
    }

    #[test]
    fn world_present_mode_defaults_to_fifo_and_respects_overrides() {
        let fifo_only = [wgpu::PresentMode::Fifo];
        let all = [wgpu::PresentMode::Fifo, wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox];

        assert_eq!(select_world_present_mode(None, &all), WorldPresentChoice::Default);
        assert_eq!(select_world_present_mode(None, &all).mode(), wgpu::PresentMode::Fifo);
        assert_eq!(select_world_present_mode(Some("unknown"), &all), WorldPresentChoice::Default);
        assert_eq!(select_world_present_mode(Some("  FIFO "), &fifo_only), WorldPresentChoice::Override(wgpu::PresentMode::Fifo));
        assert_eq!(select_world_present_mode(Some("vsync"), &fifo_only), WorldPresentChoice::Override(wgpu::PresentMode::Fifo));
        assert_eq!(select_world_present_mode(Some("immediate"), &all), WorldPresentChoice::Override(wgpu::PresentMode::Immediate));
        assert_eq!(select_world_present_mode(Some("Mailbox"), &all), WorldPresentChoice::Override(wgpu::PresentMode::Mailbox));
        assert_eq!(select_world_present_mode(Some("novsync"), &fifo_only), WorldPresentChoice::Override(wgpu::PresentMode::AutoNoVsync));

        let unsupported_imm = select_world_present_mode(Some("immediate"), &fifo_only);
        assert_eq!(unsupported_imm, WorldPresentChoice::Unsupported(wgpu::PresentMode::Immediate));
        assert_eq!(unsupported_imm.mode(), wgpu::PresentMode::Fifo);

        let unsupported_mb = select_world_present_mode(Some("mailbox"), &fifo_only);
        assert_eq!(unsupported_mb, WorldPresentChoice::Unsupported(wgpu::PresentMode::Mailbox));
        assert_eq!(unsupported_mb.mode(), wgpu::PresentMode::Fifo);
    }

    #[test]
    fn portal_anomaly_frustum_rejects_far_and_offscreen_portals() {
        // Ortho column-major VP mapping +/-40 HD units in X and +/-24 HD units in Z to NDC +/-1.
        let vp = [
            1.0 / 40.0, 0.0, 0.0, 0.0,
            0.0, 1.0 / 24.0, 0.0, 0.0,
            0.0, 1.0 / 24.0, 0.0, 0.0,
            0.0, 0.0, 0.5, 1.0,
        ];
        let focus = [0.0, 0.0];
        assert!(portal_in_visible_frustum([10.0, 6.0], focus, &vp));
        assert!(!portal_in_visible_frustum([60.0, 0.0], focus, &vp), "30 subtiles exceeds 25-subtile cap");
        assert!(!portal_in_visible_frustum([0.0, 30.0], focus, &vp), "15 subtiles in Z falls outside vertical frustum");
        assert!(!portal_in_visible_frustum([0.0, 0.0], focus, &[0.0; 16]), "degenerate zero VP rejected");
    }
}
