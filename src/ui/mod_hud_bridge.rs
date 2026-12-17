//! Host of the generic `mod:hud.*` services: retained HUD layers, floats, unit and hero snapshots, and the throttled `hud.tick`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use d2_mod::binary::WORLD_UNIT_FLAG_CORPSE;
use d2_mod::hooks::{HookFlow, HookPoint, HookRegistry, HudTick, HudTickPayload, Phase, SerializedHookOutcome};
use d2_mod::ui_abi::{
    ClearLayer, FloatText, HudCommand, HudHeroSnapshot, HudUnitSnapshot, QueryHeroRequest, QueryUnitsRequest,
    QueryUnitsResponse, SetLayer, SpawnFloats, UiAbiCodec, MAX_ACTIVE_STATES, MAX_ID_BYTES, MAX_LAYER_COMMANDS,
    MAX_QUERY_UNITS, SVC_HUD_CLEAR_LAYER, SVC_HUD_QUERY_HERO, SVC_HUD_QUERY_UNITS, SVC_HUD_SET_LAYER,
    SVC_HUD_SPAWN_FLOAT, UI_ABI_VERSION,
};
use d2r_ui::mod_hud::{draw_layers, AnchorRects, FloatTextPool, HudLayer, UnitScreenInfo};
use d2r_ui::ui::Ui;

use crate::monster_view::GameplayView;

/// Plugin id the host services are registered under on the [`HookRegistry`].
pub const HOST_ID: &str = "d2r-client.hud-host";
/// Hook id of the throttled per-frame HUD callback.
pub const HOOK_HUD_TICK: &str = <HudTick as HookPoint>::ID;
/// Owner of a layer or float a service call created outside every [`enter_caller`] scope.
pub const UNATTRIBUTED_PLUGIN_ID: &str = "unattributed";
/// Shortest time between two `hud.tick` dispatches (10 Hz).
pub const TICK_INTERVAL: Duration = Duration::from_millis(100);
/// Most retained layers one plugin may hold at once.
pub const MAX_LAYERS_PER_PLUGIN: usize = 64;

const SERVICES: [&str; 5] =
    [SVC_HUD_SET_LAYER, SVC_HUD_CLEAR_LAYER, SVC_HUD_SPAWN_FLOAT, SVC_HUD_QUERY_UNITS, SVC_HUD_QUERY_HERO];

thread_local! {
    static CALLERS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Restores the previous caller on drop; see [`enter_caller`].
#[must_use = "the caller scope ends when the guard is dropped"]
pub struct CallerGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for CallerGuard {
    fn drop(&mut self) {
        CALLERS.with(|c| {
            c.borrow_mut().pop();
        });
    }
}

/// Attributes the `mod:hud.*` calls this thread makes until the guard drops to `plugin_id` (the payloads carry no owner).
pub fn enter_caller(plugin_id: &str) -> CallerGuard {
    CALLERS.with(|c| c.borrow_mut().push(plugin_id.to_owned()));
    CallerGuard { _not_send: std::marker::PhantomData }
}

fn current_caller() -> String {
    CALLERS
        .with(|c| c.borrow().last().cloned())
        .or_else(|| d2_mod::hooks::current_dispatch_caller().map(|id| id.as_str().to_owned()))
        .unwrap_or_else(|| UNATTRIBUTED_PLUGIN_ID.to_owned())
}

/// Per-frame facts `hud.tick` hands to its callbacks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HudFrame {
    pub frame_index: u64,
    pub screen_w: u32,
    pub screen_h: u32,
    pub area_id: u32,
}

#[derive(Default)]
struct State {
    layers: Vec<HudLayer>,
    floats: HashMap<String, FloatTextPool>,
    raw_units: Vec<HudUnitSnapshot>,
    units: Vec<HudUnitSnapshot>,
    hero: Option<HudHeroSnapshot>,
    /// Plugins that set layers through a service call, and whether a hook of theirs was ever seen registered.
    owners: HashMap<String, bool>,
}

impl State {
    fn work(&self) -> usize {
        self.layers.len() + self.floats.values().map(FloatTextPool::len).sum::<usize>()
    }

    fn store_layer(&mut self, plugin_id: &str, layer_id: &str, z: i32, commands: Vec<HudCommand>) -> Result<(), String> {
        if plugin_id.is_empty() || plugin_id.len() > MAX_ID_BYTES {
            return Err(format!("plugin id must be 1..={MAX_ID_BYTES} bytes"));
        }
        if layer_id.len() > MAX_ID_BYTES {
            return Err(format!("layer id is {} bytes (max {MAX_ID_BYTES})", layer_id.len()));
        }
        if commands.len() > MAX_LAYER_COMMANDS {
            return Err(format!("layer has {} commands (max {MAX_LAYER_COMMANDS})", commands.len()));
        }
        let at = self.layers.iter().position(|l| l.plugin_id == plugin_id && l.layer_id == layer_id);
        if commands.is_empty() {
            if let Some(i) = at {
                self.layers.remove(i);
            }
            return Ok(());
        }
        match at {
            Some(i) => {
                self.layers[i].z = z;
                self.layers[i].commands = commands;
            }
            None => {
                if self.layers.iter().filter(|l| l.plugin_id == plugin_id).count() >= MAX_LAYERS_PER_PLUGIN {
                    return Err(format!("plugin '{plugin_id}' already holds {MAX_LAYERS_PER_PLUGIN} layers"));
                }
                self.layers.push(HudLayer::new(plugin_id, layer_id, z, commands));
            }
        }
        Ok(())
    }

    fn clear_layer(&mut self, plugin_id: &str, layer_id: &str) -> bool {
        let before = self.layers.len();
        self.layers.retain(|l| !(l.plugin_id == plugin_id && l.layer_id == layer_id));
        self.layers.len() < before
    }

    fn clear_plugin(&mut self, plugin_id: &str) -> usize {
        let before = self.layers.len();
        self.layers.retain(|l| l.plugin_id != plugin_id);
        let floats = self.floats.remove(plugin_id).map_or(0, |p| p.len());
        self.owners.remove(plugin_id);
        before - self.layers.len() + floats
    }

    fn spawn_floats(&mut self, plugin_id: &str, floats: Vec<FloatText>, now_ms: u64) {
        if !floats.is_empty() {
            self.floats.entry(plugin_id.to_owned()).or_default().spawn_batch(floats, now_ms);
        }
    }

    fn prune_floats(&mut self, now_ms: u64) {
        self.floats.retain(|_, pool| {
            pool.prune(now_ms);
            !pool.is_empty()
        });
    }

    fn query_units(&self, req: &QueryUnitsRequest) -> QueryUnitsResponse {
        let units = self
            .units
            .iter()
            .filter(|u| req.include_corpses || u.flags & WORLD_UNIT_FLAG_CORPSE == 0)
            .filter(|u| !req.hovered_only || u.hovered)
            .take(usize::from(req.max_units))
            .cloned()
            .collect();
        QueryUnitsResponse { units }
    }
}

struct Shared {
    state: Mutex<State>,
    work: AtomicUsize,
    now_ms: AtomicU64,
    tick_ns: AtomicU64,
}

impl Shared {
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut guard: MutexGuard<'_, State> = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let out = f(&mut guard);
        self.work.store(guard.work(), Ordering::Relaxed);
        out
    }

    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::Relaxed)
    }
}

fn ok_outcome() -> Result<SerializedHookOutcome, String> {
    Ok(SerializedHookOutcome::Mutated { payload_json: vec![UI_ABI_VERSION, 1], flow: HookFlow::Continue })
}

/// Converts the published unit snapshot into the per-frame facts `d2r_ui::mod_hud` draws bars and floats from.
pub fn unit_screen_infos(units: &[HudUnitSnapshot]) -> Vec<UnitScreenInfo> {
    units
        .iter()
        .map(|u| UnitScreenInfo {
            unit_id: u.unit_id,
            x: u.screen_x,
            y: u.screen_y,
            life_frac: if u.max_hp > 0 { (u.hp as f32 / u.max_hp as f32).clamp(0., 1.) } else { 0. },
            rarity: u.rarity,
            hovered: u.hovered,
        })
        .collect()
}

/// Screen pixel of a server subtile, `up` HD units above the ground plane; the exact [`GameplayView::project`].
pub fn world_to_screen(view: &GameplayView, subtile: [f32; 2], up: f32) -> Option<[f32; 2]> {
    view.project(subtile, up)
}

/// The world-point projector [`FloatTextPool::draw`] takes: float anchors are server subtiles on the ground plane.
pub fn float_projector(view: &GameplayView) -> impl Fn(f32, f32) -> Option<[f32; 2]> + '_ {
    move |x, y| world_to_screen(view, [x, y], 0.)
}

pub fn project_units_with(units: &mut Vec<HudUnitSnapshot>, mut project: impl FnMut([f32; 2]) -> Option<[f32; 2]>) {
    units.retain_mut(|u| match project([u.world_x as f32, u.world_y as f32]) {
        Some([x, y]) if x.is_finite() && y.is_finite() => {
            u.screen_x = x;
            u.screen_y = y;
            true
        }
        _ => false,
    });
}

/// Fills `screen_x` / `screen_y` of every unit from its subtile and drops the units the view cannot project.
pub fn project_units(view: &GameplayView, units: &mut Vec<HudUnitSnapshot>) {
    project_units_with(units, |subtile| world_to_screen(view, subtile, 0.));
}

/// The `mod:hud.*` host: five `Phase::Replace` sync services on one [`HookRegistry`] over one retained HUD state.
pub struct HudHost {
    hooks: Arc<HookRegistry>,
    shared: Arc<Shared>,
}

impl HudHost {
    /// Registers the five services on `hooks`; a second host on the same registry serves nothing.
    pub fn new(hooks: Arc<HookRegistry>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            work: AtomicUsize::new(0),
            now_ms: AtomicU64::new(0),
            tick_ns: AtomicU64::new(0),
        });
        if hooks.plugin_hook_count(HOST_ID) == 0 {
            register_services(&hooks, &shared);
        }
        Self { hooks, shared }
    }

    /// Whether any layer, float or `hud.tick` hook exists; atomics only while nothing but this host's services is hooked.
    pub fn has_active_work(&self) -> bool {
        self.shared.work.load(Ordering::Relaxed) != 0
            || (self.hooks.total_hook_count() > SERVICES.len() && self.hooks.has_hooks(HOOK_HUD_TICK))
    }

    /// Replaces (or with no commands removes) the layer `layer_id` of `plugin_id`, drawn in ascending `z`.
    pub fn set_layer(&self, plugin_id: &str, layer_id: &str, z: i32, commands: Vec<HudCommand>) -> Result<(), String> {
        self.shared.with_state(|st| st.store_layer(plugin_id, layer_id, z, commands))
    }

    /// Removes one layer; whether it existed.
    pub fn clear_layer(&self, plugin_id: &str, layer_id: &str) -> bool {
        self.shared.with_state(|st| st.clear_layer(plugin_id, layer_id))
    }

    /// Spawns one float owned by `plugin_id` at the host clock ([`Self::tick`]).
    pub fn spawn_float(&self, plugin_id: &str, float: FloatText) {
        self.spawn_floats(plugin_id, vec![float]);
    }

    /// Spawns a batch of floats owned by `plugin_id` at the host clock.
    pub fn spawn_floats(&self, plugin_id: &str, floats: Vec<FloatText>) {
        let now = self.shared.now_ms();
        self.shared.with_state(|st| st.spawn_floats(plugin_id, floats, now));
    }

    /// Drops every layer and float of `plugin_id` and leaves every other plugin's alone; the number removed.
    pub fn clear_plugin(&self, plugin_id: &str) -> usize {
        self.shared.with_state(|st| st.clear_plugin(plugin_id))
    }

    /// A mod was disabled or unregistered: [`Self::clear_plugin`].
    pub fn on_plugin_disabled(&self, plugin_id: &str) -> usize {
        self.clear_plugin(plugin_id)
    }

    /// Clears the plugins that set layers by service call, once had a hook registered and now have none; the number removed.
    pub fn reap_unhooked_plugins(&self) -> usize {
        let owners: Vec<String> = self.shared.with_state(|st| st.owners.keys().cloned().collect());
        if owners.is_empty() {
            return 0;
        }
        let counts: Vec<(String, usize)> = owners
            .into_iter()
            .map(|id| {
                let n = self.hooks.plugin_hook_count(&id);
                (id, n)
            })
            .collect();
        self.shared.with_state(|st| {
            let mut removed = 0;
            for (id, hooks) in counts {
                let seen = st.owners.get(&id).copied();
                match seen {
                    Some(_) if hooks > 0 => {
                        st.owners.insert(id, true);
                    }
                    Some(true) => removed += st.clear_plugin(&id),
                    _ => {}
                }
            }
            removed
        })
    }

    /// Publishes the units the world projected this frame, at most [`MAX_QUERY_UNITS`]; call only while [`Self::has_active_work`].
    pub fn publish_unit_snapshot(&self, mut units: Vec<HudUnitSnapshot>) {
        units.truncate(MAX_QUERY_UNITS);
        self.shared.with_state(|st| {
            st.raw_units.clone_from(&units);
            st.units = units;
        });
    }

    /// Publishes raw unprojected units and pre-projected units together so Legacy 2D never loses units culled by HD 3D.
    pub fn publish_unit_snapshot_raw_and_projected(&self, mut raw: Vec<HudUnitSnapshot>, mut projected: Vec<HudUnitSnapshot>) {
        raw.truncate(MAX_QUERY_UNITS);
        projected.truncate(MAX_QUERY_UNITS);
        self.shared.with_state(|st| {
            st.raw_units = raw;
            st.units = projected;
        });
    }

    pub fn sync_frame_units(&self, project: &dyn Fn(f32, f32) -> Option<[f32; 2]>, hovered_unit_id: Option<u32>) {
        self.shared.with_state(|st| Self::project_state_units(st, project, hovered_unit_id));
    }

    fn project_state_units(st: &mut State, project: &dyn Fn(f32, f32) -> Option<[f32; 2]>, hovered_unit_id: Option<u32>) {
        if st.raw_units.is_empty() {
            st.units.clear();
            return;
        }
        let mut projected = st.raw_units.clone();
        project_units_with(&mut projected, |[x, y]| project(x, y));
        for u in &mut projected {
            u.hovered = hovered_unit_id == Some(u.unit_id);
        }
        st.units = projected;
    }

    /// Publishes the local hero (None before the server places it); call only while [`Self::has_active_work`].
    pub fn publish_hero_snapshot(&self, mut hero: Option<HudHeroSnapshot>) {
        if let Some(h) = hero.as_mut() {
            h.active_states.truncate(MAX_ACTIVE_STATES);
        }
        self.shared.with_state(|st| st.hero = hero);
    }

    /// What `mod:hud.query_units` answers `req` with.
    pub fn query_units(&self, req: &QueryUnitsRequest) -> QueryUnitsResponse {
        self.shared.with_state(|st| st.query_units(req))
    }

    /// What `mod:hud.query_hero` answers with; None until a hero is published.
    pub fn query_hero(&self) -> Option<HudHeroSnapshot> {
        self.shared.with_state(|st| st.hero.clone())
    }

    /// The retained layers in storage order (clone; draw through [`Self::draw`] or [`Self::with_layers`]).
    pub fn layers(&self) -> Vec<HudLayer> {
        self.with_layers(<[HudLayer]>::to_vec)
    }

    /// Runs `f` over the retained layers, in the slice shape `d2r_ui::mod_hud::draw_layers` takes.
    pub fn with_layers<R>(&self, f: impl FnOnce(&[HudLayer]) -> R) -> R {
        self.shared.with_state(|st| f(&st.layers))
    }

    pub fn layer_count(&self) -> usize {
        self.with_layers(<[HudLayer]>::len)
    }

    /// Live floats of every plugin.
    pub fn float_count(&self) -> usize {
        self.shared.with_state(|st| st.floats.values().map(FloatTextPool::len).sum())
    }

    /// Live floats of `plugin_id`.
    pub fn plugin_float_count(&self, plugin_id: &str) -> usize {
        self.shared.with_state(|st| st.floats.get(plugin_id).map_or(0, FloatTextPool::len))
    }

    /// Runs `f` over the float pool of `plugin_id` (an empty pool when it has none), for native callers that draw or inspect it.
    pub fn with_float_pool<R>(&self, plugin_id: &str, f: impl FnOnce(&mut FloatTextPool) -> R) -> R {
        self.shared.with_state(|st| f(st.floats.entry(plugin_id.to_owned()).or_default()))
    }

    /// One frame step (clock, float expiry, unhooked-plugin reaping, `hud.tick` at most every [`TICK_INTERVAL`]); whether `hud.tick` was dispatched.
    pub fn tick(&self, now_ms: u64, dt: Duration, frame: HudFrame) -> bool {
        self.shared.now_ms.store(now_ms, Ordering::Relaxed);
        if !self.has_active_work() {
            if self.shared.tick_ns.load(Ordering::Relaxed) != 0 {
                self.shared.tick_ns.store(0, Ordering::Relaxed);
            }
            return false;
        }
        self.reap_unhooked_plugins();
        self.shared.with_state(|st| st.prune_floats(now_ms));
        if !self.hooks.has_hooks(HOOK_HUD_TICK) {
            self.shared.tick_ns.store(0, Ordering::Relaxed);
            return false;
        }
        let dt_ns = u64::try_from(dt.as_nanos()).unwrap_or(u64::MAX);
        let total = self.shared.tick_ns.load(Ordering::Relaxed).saturating_add(dt_ns);
        if total < TICK_INTERVAL.as_nanos() as u64 {
            self.shared.tick_ns.store(total, Ordering::Relaxed);
            return false;
        }
        self.shared.tick_ns.store(0, Ordering::Relaxed);
        self.dispatch_tick(Duration::from_nanos(total), frame);
        true
    }

    fn dispatch_tick(&self, dt: Duration, frame: HudFrame) {
        let payload = HudTickPayload {
            frame_index: frame.frame_index,
            dt_seconds: dt.as_secs_f32(),
            screen_w: frame.screen_w,
            screen_h: frame.screen_h,
            area_id: frame.area_id,
        };
        let Ok(mut bytes) = serde_json::to_vec(&payload) else { return };
        let report = self.hooks.dispatch_serialized(HOOK_HUD_TICK, &mut bytes);
        if !report.errors.is_empty() {
            crate::mods::record_dispatch_errors(&report);
        }
    }

    /// Draws the retained layers back to front, then every plugin's floats; `project` maps a float's world anchor to pixels.
    pub fn draw(&self, ui: &mut Ui<'_>, anchors: &AnchorRects, project: &dyn Fn(f32, f32) -> Option<[f32; 2]>, now_ms: u64) {
        self.draw_projected(ui, anchors, project, None, false, now_ms);
    }

    /// Draws layers and floats; when `reproject_units` is true, refreshes unit projection and hover under the draw lock
    /// so a concurrent `publish_unit_snapshot` from the session thread cannot clobber the frame's coordinates or hover state.
    pub fn draw_projected(
        &self,
        ui: &mut Ui<'_>,
        anchors: &AnchorRects,
        project: &dyn Fn(f32, f32) -> Option<[f32; 2]>,
        hovered_unit_id: Option<u32>,
        reproject_units: bool,
        now_ms: u64,
    ) {
        if self.shared.work.load(Ordering::Relaxed) == 0 {
            return;
        }
        self.shared.with_state(|st| {
            if reproject_units {
                Self::project_state_units(st, project, hovered_unit_id);
            }
            let units = unit_screen_infos(&st.units);
            draw_layers(ui, &st.layers, anchors, &units, now_ms);
            if !st.floats.is_empty() {
                let mut float_units = units;
                if let Some(hero) = st.hero.as_ref()
                    && !float_units.iter().any(|u| u.unit_id == hero.unit_id)
                    && let Some([x, y]) = project(hero.world_x as f32, hero.world_y as f32)
                    && x.is_finite()
                    && y.is_finite()
                {
                    float_units.push(UnitScreenInfo {
                        unit_id: hero.unit_id,
                        x,
                        y,
                        life_frac: if hero.max_hp > 0 { (hero.hp as f32 / hero.max_hp as f32).clamp(0., 1.) } else { 0. },
                        rarity: 0,
                        hovered: false,
                    });
                }
                for pool in st.floats.values_mut() {
                    pool.draw(ui, &float_units, project, now_ms);
                }
                st.prune_floats(now_ms);
            }
        });
    }
}

fn register_services(hooks: &HookRegistry, shared: &Arc<Shared>) {
    let s = Arc::clone(shared);
    hooks.register_serialized(SVC_HUD_SET_LAYER, HOST_ID, Phase::Replace, 0, move |bytes| {
        let req = SetLayer::decode(bytes)?;
        let plugin = current_caller();
        s.with_state(|st| {
            st.store_layer(&plugin, &req.layer_id, 0, req.commands)?;
            if plugin != UNATTRIBUTED_PLUGIN_ID {
                st.owners.entry(plugin).or_insert(false);
            }
            Ok::<(), String>(())
        })?;
        ok_outcome()
    });

    let s = Arc::clone(shared);
    hooks.register_serialized(SVC_HUD_CLEAR_LAYER, HOST_ID, Phase::Replace, 0, move |bytes| {
        let req = ClearLayer::decode(bytes)?;
        let plugin = current_caller();
        s.with_state(|st| st.clear_layer(&plugin, &req.layer_id));
        ok_outcome()
    });

    let s = Arc::clone(shared);
    hooks.register_serialized(SVC_HUD_SPAWN_FLOAT, HOST_ID, Phase::Replace, 0, move |bytes| {
        let req = SpawnFloats::decode(bytes)?;
        let plugin = current_caller();
        let now = s.now_ms();
        s.with_state(|st| st.spawn_floats(&plugin, req.floats, now));
        ok_outcome()
    });

    let s = Arc::clone(shared);
    hooks.register_serialized(SVC_HUD_QUERY_UNITS, HOST_ID, Phase::Replace, 0, move |bytes| {
        let req = QueryUnitsRequest::decode(bytes)?;
        let resp = s.with_state(|st| st.query_units(&req));
        Ok(SerializedHookOutcome::Mutated { payload_json: resp.encode()?, flow: HookFlow::Continue })
    });

    let s = Arc::clone(shared);
    hooks.register_serialized(SVC_HUD_QUERY_HERO, HOST_ID, Phase::Replace, 0, move |bytes| {
        QueryHeroRequest::decode(bytes)?;
        let hero = s.with_state(|st| st.hero.clone()).ok_or("no hero snapshot published")?;
        Ok(SerializedHookOutcome::Mutated { payload_json: hero.encode()?, flow: HookFlow::Continue })
    });
}

static GLOBAL_HOST: OnceLock<HudHost> = OnceLock::new();

/// The process-wide host over `d2_mod::global_hooks()`, registering its services on first use.
pub fn global_host() -> &'static HudHost {
    GLOBAL_HOST.get_or_init(|| HudHost::new(Arc::clone(d2_mod::global_hooks())))
}

/// The process-wide host once [`global_host`] created it; None (and no registration) before.
pub fn live_host() -> Option<&'static HudHost> {
    GLOBAL_HOST.get()
}

/// Publishes the unit snapshot beside `WorldFeed::sync`; `build` runs only while a mod needs the HUD.
pub fn publish_live_units(build: impl FnOnce() -> Vec<HudUnitSnapshot>) {
    if let Some(host) = live_host().filter(|h| h.has_active_work()) {
        host.publish_unit_snapshot(build());
    }
}

/// Publishes raw unprojected units alongside HD-projected units so Legacy 2D re-projection keeps all live monsters.
pub fn publish_live_units_raw_and_projected(build: impl FnOnce() -> (Vec<HudUnitSnapshot>, Vec<HudUnitSnapshot>)) {
    if let Some(host) = live_host().filter(|h| h.has_active_work()) {
        let (raw, projected) = build();
        host.publish_unit_snapshot_raw_and_projected(raw, projected);
    }
}

/// Publishes the hero snapshot beside `WorldFeed::sync`; `build` runs only while a mod needs the HUD.
pub fn publish_live_hero(build: impl FnOnce() -> Option<HudHeroSnapshot>) {
    if let Some(host) = live_host().filter(|h| h.has_active_work()) {
        host.publish_hero_snapshot(build());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2gs::Position;
    use d2_mod::ui_abi::golden;
    use std::sync::Mutex as StdMutex;

    use crate::monster_view::ViewPan;

    fn host() -> (Arc<HookRegistry>, HudHost) {
        let hooks = Arc::new(HookRegistry::new());
        let host = HudHost::new(Arc::clone(&hooks));
        (hooks, host)
    }

    fn call(hooks: &HookRegistry, service: &str, request: &[u8]) -> Result<Vec<u8>, String> {
        let mut bytes = request.to_vec();
        let report = hooks.dispatch_serialized(service, &mut bytes);
        match report.errors.first() {
            Some(err) => Err(err.message.clone()),
            None => Ok(bytes),
        }
    }

    fn ticks(hooks: &HookRegistry, plugin: &str) -> Arc<StdMutex<Vec<f32>>> {
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        hooks.register::<HudTick, _>(plugin, Phase::After, 0, move |p| {
            sink.lock().unwrap().push(p.dt_seconds);
            HookFlow::Continue
        });
        seen
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn registers_exactly_the_five_services_under_the_host_id() {
        let (hooks, _host) = host();
        assert_eq!(hooks.plugin_hook_count(HOST_ID), 5);
        for svc in SERVICES {
            assert_eq!(hooks.hook_count(svc), 1, "{svc}");
        }
        let second = HudHost::new(Arc::clone(&hooks));
        assert_eq!(hooks.plugin_hook_count(HOST_ID), 5, "a second host must not register again");
        drop(second);
    }

    #[test]
    fn set_layer_round_trips_the_golden_bytes_per_caller() {
        let (hooks, host) = host();
        {
            let _scope = enter_caller("plug-a");
            let resp = call(&hooks, SVC_HUD_SET_LAYER, golden::SET_LAYER_BYTES).unwrap();
            assert_eq!(resp, vec![UI_ABI_VERSION, 1]);
        }
        let layers = host.layers();
        assert_eq!(layers.len(), 1);
        let want = golden::set_layer();
        assert_eq!((layers[0].plugin_id.as_str(), layers[0].layer_id.as_str()), ("plug-a", "hud"));
        assert_eq!(layers[0].commands, want.commands);
        {
            let _scope = enter_caller("plug-b");
            call(&hooks, SVC_HUD_SET_LAYER, golden::SET_LAYER_BYTES).unwrap();
        }
        assert_eq!(host.layer_count(), 2, "the same layer id of another plugin is a separate layer");
        {
            let _scope = enter_caller("plug-a");
            call(&hooks, SVC_HUD_SET_LAYER, golden::SET_LAYER_BYTES).unwrap();
        }
        assert_eq!(host.layer_count(), 2, "setting a layer again replaces it");
    }

    #[test]
    fn set_layer_without_a_caller_scope_is_unattributed() {
        let (hooks, host) = host();
        call(&hooks, SVC_HUD_SET_LAYER, golden::SET_LAYER_BYTES).unwrap();
        assert_eq!(host.layers()[0].plugin_id, UNATTRIBUTED_PLUGIN_ID);
        assert_eq!(host.reap_unhooked_plugins(), 0);
    }

    #[test]
    fn caller_scopes_nest_and_restore() {
        let _outer = enter_caller("outer");
        {
            let _inner = enter_caller("inner");
            assert_eq!(current_caller(), "inner");
        }
        assert_eq!(current_caller(), "outer");
        drop(_outer);
        assert_eq!(current_caller(), UNATTRIBUTED_PLUGIN_ID);
    }

    #[test]
    fn clear_layer_round_trips_the_golden_bytes_and_only_hits_the_caller() {
        let (hooks, host) = host();
        for who in ["plug-a", "plug-b"] {
            let _scope = enter_caller(who);
            call(&hooks, SVC_HUD_SET_LAYER, golden::SET_LAYER_BYTES).unwrap();
        }
        {
            let _scope = enter_caller("plug-a");
            let resp = call(&hooks, SVC_HUD_CLEAR_LAYER, golden::CLEAR_LAYER_BYTES).unwrap();
            assert_eq!(resp, vec![UI_ABI_VERSION, 1]);
        }
        let left = host.layers();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].plugin_id, "plug-b");
        let _scope = enter_caller("plug-a");
        call(&hooks, SVC_HUD_CLEAR_LAYER, golden::CLEAR_LAYER_BYTES).unwrap();
        assert_eq!(host.layer_count(), 1, "clearing a layer that is not there is a no-op");
    }

    #[test]
    fn empty_layer_removes_it() {
        let (hooks, host) = host();
        let _scope = enter_caller("plug-a");
        call(&hooks, SVC_HUD_SET_LAYER, golden::SET_LAYER_BYTES).unwrap();
        let empty = SetLayer { layer_id: "hud".to_owned(), commands: Vec::new() }.encode().unwrap();
        call(&hooks, SVC_HUD_SET_LAYER, &empty).unwrap();
        assert_eq!(host.layer_count(), 0);
        assert!(!host.has_active_work());
    }

    #[test]
    fn spawn_float_round_trips_the_golden_bytes_and_expires() {
        let (hooks, host) = host();
        host.tick(1_000, ms(16), HudFrame::default());
        {
            let _scope = enter_caller("plug-a");
            let resp = call(&hooks, SVC_HUD_SPAWN_FLOAT, golden::SPAWN_FLOATS_BYTES).unwrap();
            assert_eq!(resp, vec![UI_ABI_VERSION, 1]);
        }
        assert_eq!(host.float_count(), 2);
        assert_eq!(host.plugin_float_count("plug-a"), 2);
        host.tick(1_900, ms(16), HudFrame::default());
        assert_eq!(host.float_count(), 1, "the 800 ms float expired, the 1500 ms one lives");
        host.tick(2_600, ms(16), HudFrame::default());
        assert_eq!(host.float_count(), 0);
    }

    #[test]
    fn query_units_round_trips_the_golden_bytes() {
        let (hooks, host) = host();
        let want = golden::query_units_response();
        host.publish_unit_snapshot(want.units.clone());
        let resp = call(&hooks, SVC_HUD_QUERY_UNITS, golden::QUERY_UNITS_REQUEST_BYTES).unwrap();
        assert_eq!(resp, golden::QUERY_UNITS_RESPONSE_BYTES);
        assert_eq!(QueryUnitsResponse::decode(&resp).unwrap(), want);
    }

    #[test]
    fn query_units_filters_by_corpse_hover_and_max() {
        let (hooks, host) = host();
        let base = golden::query_units_response().units[0].clone();
        let unit = |id: u32, flags: u8, hovered: bool| HudUnitSnapshot { unit_id: id, flags, hovered, ..base.clone() };
        host.publish_unit_snapshot(vec![unit(1, 1, false), unit(2, 2, false), unit(3, 1, true), unit(4, 1, true)]);
        let ask = |max, corpses, hovered| {
            let req = QueryUnitsRequest { max_units: max, include_corpses: corpses, hovered_only: hovered }.encode().unwrap();
            let bytes = call(&hooks, SVC_HUD_QUERY_UNITS, &req).unwrap();
            QueryUnitsResponse::decode(&bytes).unwrap().units.iter().map(|u| u.unit_id).collect::<Vec<_>>()
        };
        assert_eq!(ask(64, false, false), [1, 3, 4]);
        assert_eq!(ask(64, true, false), [1, 2, 3, 4]);
        assert_eq!(ask(64, false, true), [3, 4]);
        assert_eq!(ask(1, true, false), [1]);
        assert_eq!(ask(0, true, false), Vec::<u32>::new());
    }

    #[test]
    fn query_units_with_nothing_published_is_empty() {
        let (hooks, _host) = host();
        let bytes = call(&hooks, SVC_HUD_QUERY_UNITS, golden::QUERY_UNITS_REQUEST_BYTES).unwrap();
        assert!(QueryUnitsResponse::decode(&bytes).unwrap().units.is_empty());
    }

    #[test]
    fn query_hero_round_trips_the_golden_bytes() {
        let (hooks, host) = host();
        let req = QueryHeroRequest.encode().unwrap();
        assert!(call(&hooks, SVC_HUD_QUERY_HERO, &req).is_err(), "no hero published yet");
        host.publish_hero_snapshot(Some(golden::query_hero_response()));
        let resp = call(&hooks, SVC_HUD_QUERY_HERO, &req).unwrap();
        assert_eq!(resp, golden::QUERY_HERO_RESPONSE_BYTES);
        assert_eq!(HudHeroSnapshot::decode(&resp).unwrap(), golden::query_hero_response());
        host.publish_hero_snapshot(None);
        assert!(call(&hooks, SVC_HUD_QUERY_HERO, &req).is_err());
    }

    #[test]
    fn published_snapshots_are_capped() {
        let (_hooks, host) = host();
        let base = golden::query_units_response().units[0].clone();
        host.publish_unit_snapshot(vec![base; MAX_QUERY_UNITS + 10]);
        let all = host.query_units(&QueryUnitsRequest { max_units: MAX_QUERY_UNITS as u16, include_corpses: true, hovered_only: false });
        assert_eq!(all.units.len(), MAX_QUERY_UNITS);
        let mut hero = golden::query_hero_response();
        hero.active_states = vec![7; MAX_ACTIVE_STATES + 5];
        host.publish_hero_snapshot(Some(hero));
        assert_eq!(host.query_hero().unwrap().active_states.len(), MAX_ACTIVE_STATES);
    }

    #[test]
    fn malformed_payloads_are_rejected_and_change_nothing() {
        let (hooks, host) = host();
        let mut wrong_version = golden::SET_LAYER_BYTES.to_vec();
        wrong_version[0] = 2;
        let mut trailing = golden::SET_LAYER_BYTES.to_vec();
        trailing.push(0);
        let truncated = &golden::SET_LAYER_BYTES[..golden::SET_LAYER_BYTES.len() - 3];
        let mut bad_tag = golden::SET_LAYER_BYTES.to_vec();
        bad_tag[8] = 0xEE;
        for bad in [&wrong_version[..], &trailing[..], truncated, &bad_tag[..], &[][..], &[UI_ABI_VERSION][..]] {
            assert!(call(&hooks, SVC_HUD_SET_LAYER, bad).is_err(), "set_layer accepted {bad:?}");
        }
        assert_eq!(host.layer_count(), 0);

        let mut clear_trailing = golden::CLEAR_LAYER_BYTES.to_vec();
        clear_trailing.push(9);
        assert!(call(&hooks, SVC_HUD_CLEAR_LAYER, &clear_trailing).is_err());
        assert!(call(&hooks, SVC_HUD_CLEAR_LAYER, &[]).is_err());

        let mut float_bad_anchor = golden::SPAWN_FLOATS_BYTES.to_vec();
        float_bad_anchor[3] = 9;
        let float_truncated = &golden::SPAWN_FLOATS_BYTES[..20];
        assert!(call(&hooks, SVC_HUD_SPAWN_FLOAT, &float_bad_anchor).is_err());
        assert!(call(&hooks, SVC_HUD_SPAWN_FLOAT, float_truncated).is_err());
        assert!(call(&hooks, SVC_HUD_SPAWN_FLOAT, &[2, 0, 0]).is_err());
        assert_eq!(host.float_count(), 0);

        let mut units_wrong = golden::QUERY_UNITS_REQUEST_BYTES.to_vec();
        units_wrong[0] = 0;
        assert!(call(&hooks, SVC_HUD_QUERY_UNITS, &units_wrong).is_err());
        assert!(call(&hooks, SVC_HUD_QUERY_UNITS, &golden::QUERY_UNITS_REQUEST_BYTES[..3]).is_err());
        let over = [UI_ABI_VERSION, 0x01, 0x04, 0, 0];
        assert!(call(&hooks, SVC_HUD_QUERY_UNITS, &over).is_err(), "max_units above the cap");

        assert!(call(&hooks, SVC_HUD_QUERY_HERO, &[UI_ABI_VERSION, 0]).is_err());
        assert!(call(&hooks, SVC_HUD_QUERY_HERO, &[]).is_err());
    }

    #[test]
    fn a_plugin_cannot_hold_more_than_the_layer_cap() {
        let (_hooks, host) = host();
        let cmd = golden::set_layer().commands;
        for i in 0..MAX_LAYERS_PER_PLUGIN {
            host.set_layer("greedy", &format!("l{i}"), 0, cmd.clone()).unwrap();
        }
        assert!(host.set_layer("greedy", "one-too-many", 0, cmd.clone()).is_err());
        host.set_layer("greedy", "l0", 5, cmd.clone()).expect("replacing an existing layer stays allowed");
        host.set_layer("other", "l0", 0, cmd).expect("the cap is per plugin");
        assert!(host.set_layer("", "x", 0, golden::set_layer().commands).is_err());
        assert!(host.set_layer("p", &"x".repeat(MAX_ID_BYTES + 1), 0, golden::set_layer().commands).is_err());
    }

    #[test]
    fn disabling_a_plugin_clears_its_layers_and_floats_only() {
        let (hooks, host) = host();
        for who in ["plug-a", "plug-b"] {
            let _scope = enter_caller(who);
            call(&hooks, SVC_HUD_SET_LAYER, golden::SET_LAYER_BYTES).unwrap();
            call(&hooks, SVC_HUD_SPAWN_FLOAT, golden::SPAWN_FLOATS_BYTES).unwrap();
        }
        host.set_layer("native", "n", 3, golden::set_layer().commands).unwrap();
        assert_eq!((host.layer_count(), host.float_count()), (3, 4));
        assert_eq!(host.on_plugin_disabled("plug-a"), 3);
        assert_eq!((host.layer_count(), host.plugin_float_count("plug-a")), (2, 0));
        assert_eq!(host.plugin_float_count("plug-b"), 2);
        let owners: Vec<String> = host.layers().into_iter().map(|l| l.plugin_id).collect();
        assert!(owners.contains(&"plug-b".to_owned()) && owners.contains(&"native".to_owned()));
        assert_eq!(host.clear_plugin("plug-a"), 0, "clearing twice removes nothing more");
        host.clear_plugin("plug-b");
        host.clear_plugin("native");
        assert!(!host.has_active_work());
    }

    #[test]
    fn unregistering_a_hooked_plugin_clears_its_layers_on_the_next_tick() {
        let (hooks, host) = host();
        let _seen = ticks(&hooks, "wasm-a");
        hooks.register_json("lifecycle.startup", "wasm-b", Phase::After, 0, |_| HookFlow::Continue);
        for who in ["wasm-a", "wasm-b", "never-hooked"] {
            let _scope = enter_caller(who);
            call(&hooks, SVC_HUD_SET_LAYER, golden::SET_LAYER_BYTES).unwrap();
        }
        host.tick(10, ms(16), HudFrame::default());
        assert_eq!(host.layer_count(), 3);
        assert_eq!(hooks.deregister_plugin("wasm-a"), 1);
        host.tick(30, ms(16), HudFrame::default());
        let owners: Vec<String> = host.layers().into_iter().map(|l| l.plugin_id).collect();
        assert_eq!(owners, ["wasm-b", "never-hooked"]);
        assert_eq!(hooks.deregister_plugin("wasm-b"), 1);
        host.tick(50, ms(16), HudFrame::default());
        assert_eq!(host.layers().len(), 1, "a plugin that never had a hook needs an explicit disable");
        host.on_plugin_disabled("never-hooked");
        assert!(!host.has_active_work());
    }

    #[test]
    fn hud_tick_is_throttled_to_ten_hertz_and_accumulates_dt() {
        let (hooks, host) = host();
        let seen = ticks(&hooks, "wasm-a");
        let frame = HudFrame { frame_index: 7, screen_w: 1920, screen_h: 1080, area_id: 40 };
        for i in 0..6 {
            assert!(!host.tick(i * 16, ms(16), frame), "sub-100 ms ticks accumulate");
        }
        assert!(seen.lock().unwrap().is_empty());
        assert!(host.tick(112, ms(16), frame), "6 x 16 + 16 = 112 ms");
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!((seen.lock().unwrap()[0] - 0.112).abs() < 1e-6);
        assert!(!host.tick(120, ms(99), frame));
        assert!(host.tick(130, ms(1), frame), "99 + 1 reaches exactly 100 ms");
        assert!((seen.lock().unwrap()[1] - 0.1).abs() < 1e-6);
        assert!(host.tick(500, ms(400), frame), "a long stall dispatches once with the whole dt");
        assert!((seen.lock().unwrap()[2] - 0.4).abs() < 1e-6);
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn hud_tick_payload_carries_the_frame_facts() {
        let (hooks, host) = host();
        let got = Arc::new(StdMutex::new(None));
        let sink = Arc::clone(&got);
        hooks.register::<HudTick, _>("wasm-a", Phase::After, 0, move |p| {
            *sink.lock().unwrap() = Some(p.clone());
            HookFlow::Continue
        });
        let frame = HudFrame { frame_index: 99, screen_w: 800, screen_h: 450, area_id: 3 };
        assert!(host.tick(1, ms(100), frame));
        let p = got.lock().unwrap().clone().unwrap();
        assert_eq!((p.frame_index, p.screen_w, p.screen_h, p.area_id), (99, 800, 450, 3));
        assert!((p.dt_seconds - 0.1).abs() < 1e-6);
    }

    #[test]
    fn dropping_the_tick_hook_resets_the_accumulator() {
        let (hooks, host) = host();
        let seen = ticks(&hooks, "wasm-a");
        assert!(!host.tick(1, ms(60), HudFrame::default()));
        hooks.deregister_plugin("wasm-a");
        assert!(!host.tick(2, ms(60), HudFrame::default()));
        let seen2 = ticks(&hooks, "wasm-b");
        assert!(!host.tick(3, ms(60), HudFrame::default()), "the 120 ms from before the gap must not count");
        assert!(host.tick(4, ms(40), HudFrame::default()));
        assert!((seen2.lock().unwrap()[0] - 0.1).abs() < 1e-6);
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn idle_host_has_no_active_work_and_tick_dispatches_nothing() {
        let (hooks, host) = host();
        assert!(!host.has_active_work());
        assert!(!host.tick(1, ms(500), HudFrame::default()));
        hooks.register_json("lifecycle.startup", "other", Phase::After, 0, |_| HookFlow::Continue);
        assert!(!host.has_active_work(), "an unrelated hook is not HUD work");
    }

    #[test]
    fn has_active_work_follows_hooks_layers_and_floats() {
        let (hooks, host) = host();
        assert!(!host.has_active_work());

        let _seen = ticks(&hooks, "wasm-a");
        assert!(host.has_active_work(), "a hud.tick hook");
        hooks.deregister_plugin("wasm-a");
        assert!(!host.has_active_work());

        host.set_layer("native", "n", 0, golden::set_layer().commands).unwrap();
        assert!(host.has_active_work(), "a retained layer");
        assert!(host.clear_layer("native", "n"));
        assert!(!host.has_active_work());

        host.tick(1_000, ms(16), HudFrame::default());
        host.spawn_float("native", golden::spawn_floats().floats[0].clone());
        assert!(host.has_active_work(), "a live float");
        host.tick(2_400, ms(16), HudFrame::default());
        assert!(host.has_active_work(), "the 1500 ms float still lives at +1400 ms");
        host.tick(2_600, ms(16), HudFrame::default());
        assert!(!host.has_active_work(), "expired");
        assert_eq!(host.float_count(), 0);
    }

    #[test]
    fn live_publish_helpers_skip_the_build_without_a_global_host() {
        publish_live_units(|| panic!("no global host yet"));
        publish_live_hero(|| panic!("no global host yet"));
        assert!(live_host().is_none());
    }

    #[test]
    fn unit_screen_infos_derive_life_and_position() {
        let base = golden::query_units_response().units[0].clone();
        let dead = HudUnitSnapshot { hp: 0, ..base.clone() };
        let weird = HudUnitSnapshot { max_hp: 0, ..base.clone() };
        let over = HudUnitSnapshot { hp: 5000, ..base.clone() };
        let infos = unit_screen_infos(&[base, dead, weird, over]);
        assert_eq!(infos[0], UnitScreenInfo { unit_id: 0x0102_0304, x: 320.5, y: 240., life_frac: 0.75, rarity: 2, hovered: true });
        assert_eq!(infos[1].life_frac, 0.);
        assert_eq!(infos[2].life_frac, 0.);
        assert_eq!(infos[3].life_frac, 1.);
    }

    #[test]
    fn projection_matches_gameplay_view() {
        let view = GameplayView::new(Some(Position { x: 5000, y: 5100 }), [1920., 1080.], ViewPan::Closed).unwrap();
        let at_focus = world_to_screen(&view, view.focus, 0.).unwrap();
        assert_eq!(Some(at_focus), view.origin());
        let off = [view.focus[0] + 3., view.focus[1] - 2.];
        assert_eq!(world_to_screen(&view, off, 12.), view.project(off, 12.));
        assert_eq!((float_projector(&view))(off[0], off[1]), view.project(off, 0.));

        let base = golden::query_units_response().units[0].clone();
        let mut units = vec![
            HudUnitSnapshot { world_x: 5000, world_y: 5100, screen_x: 0., screen_y: 0., ..base.clone() },
            HudUnitSnapshot { world_x: 5003, world_y: 5098, ..base },
        ];
        project_units(&view, &mut units);
        assert_eq!([units[0].screen_x, units[0].screen_y], at_focus);
        assert_eq!(Some([units[1].screen_x, units[1].screen_y]), view.project(off, 0.));

        let panel = GameplayView::new(Some(Position { x: 5000, y: 5100 }), [1920., 1080.], ViewPan::Unresolved).unwrap();
        assert_eq!(world_to_screen(&panel, panel.focus, 0.), None);
        project_units(&panel, &mut units);
        assert!(units.is_empty(), "an unprojectable view drops the units");
    }

    #[test]
    fn native_float_pool_access_matches_the_engine_pool() {
        let (_hooks, host) = host();
        host.tick(100, ms(16), HudFrame::default());
        host.spawn_floats("native", golden::spawn_floats().floats);
        assert_eq!(host.with_float_pool("native", |pool| pool.len()), 2);
        host.with_float_pool("native", |pool| pool.clear());
        assert_eq!(host.float_count(), 0);
        assert!(!host.has_active_work());
    }

    #[test]
    fn sync_frame_units_reprojects_and_tracks_hover_without_losing_offscreen_units() {
        let (_hooks, host) = host();
        let base = golden::query_units_response().units[0].clone();
        let u1 = HudUnitSnapshot { unit_id: 10, world_x: 150, world_y: 90, screen_x: 999., screen_y: 999., hovered: false, ..base.clone() };
        let u2 = HudUnitSnapshot { unit_id: 20, world_x: 200, world_y: 90, screen_x: 999., screen_y: 999., hovered: false, ..base };
        host.publish_unit_snapshot(vec![u1, u2]);

        let legacy_project_a = |x: f32, y: f32| {
            let sx = 400.0 + (x - 150.0) * 16.0;
            let sy = 225.0 + (y - 90.0) * 8.0;
            (100.0..=700.0).contains(&sx).then_some([sx, sy])
        };
        host.sync_frame_units(&legacy_project_a, Some(10));
        let hovered = host.query_units(&QueryUnitsRequest { max_units: 16, include_corpses: false, hovered_only: true });
        assert_eq!(hovered.units.len(), 1);
        assert_eq!(hovered.units[0].unit_id, 10);
        assert_eq!([hovered.units[0].screen_x, hovered.units[0].screen_y], [400.0, 225.0]);
        assert!(hovered.units[0].hovered);

        let legacy_project_b = |x: f32, y: f32| {
            let sx = 400.0 + (x - 200.0) * 16.0;
            let sy = 225.0 + (y - 90.0) * 8.0;
            (100.0..=700.0).contains(&sx).then_some([sx, sy])
        };
        host.sync_frame_units(&legacy_project_b, Some(20));
        let hovered_b = host.query_units(&QueryUnitsRequest { max_units: 16, include_corpses: false, hovered_only: true });
        assert_eq!(hovered_b.units.len(), 1);
        assert_eq!(hovered_b.units[0].unit_id, 20);
        assert_eq!([hovered_b.units[0].screen_x, hovered_b.units[0].screen_y], [400.0, 225.0]);

        // Raw + empty HD-projected snapshot (e.g. session publish while HD view is absent) preserves raw units for Legacy 2D.
        let raw = vec![HudUnitSnapshot { unit_id: 30, world_x: 200, world_y: 90, screen_x: 0., screen_y: 0., hovered: false, ..golden::query_units_response().units[0].clone() }];
        host.publish_unit_snapshot_raw_and_projected(raw, Vec::new());
        assert!(host.query_units(&QueryUnitsRequest { max_units: 16, include_corpses: false, hovered_only: false }).units.is_empty());
        host.sync_frame_units(&legacy_project_b, Some(30));
        let reprojected = host.query_units(&QueryUnitsRequest { max_units: 16, include_corpses: false, hovered_only: true });
        assert_eq!(reprojected.units.len(), 1);
        assert_eq!(reprojected.units[0].unit_id, 30);
        assert_eq!([reprojected.units[0].screen_x, reprojected.units[0].screen_y], [400.0, 225.0]);
    }
}
