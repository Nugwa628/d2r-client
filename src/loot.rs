//! Window-side presentation of confirmed ground items. Filtering never changes item state.
use crate::ground_pick::{GroundItemView, GroundKey};
use d2_mod::HookPoint as _;
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

#[cfg(test)]
mod integration;
pub mod advanced;
pub mod bh;
pub mod facts;
pub mod native;
pub mod plugy;
pub mod sounds;
pub mod store;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub code: String,
    pub name: String,
    pub base_name: Option<String>,
    pub types: Vec<String>,
    pub armor: Option<bool>,
    pub weapon: Option<bool>,
    pub runeword: Option<bool>,
    pub rarity: Option<String>,
    pub tier: Option<String>,
    pub categories: Vec<String>,
    pub equipment: Option<bool>,
    pub sockets: Option<u32>,
    pub ethereal: Option<bool>,
    pub identified: Option<bool>,
    pub level: Option<u32>,
    pub size: Option<[u8; 2]>,
    pub difficulty: Option<usize>,
    pub character_level: Option<u32>,
    pub gold: Option<u32>,
    pub defense: Option<i64>,
    pub stats: BTreeMap<u16, i64>,
}

const ALERT_LIMIT: usize = 4;
const ALERT_DURATION: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct Decision {
    facts: Facts,
    visible: bool,
    name: Option<String>,
    alert: Option<String>,
    sound: Option<String>,
    glow: bool,
    current: bool,
    prefix_only: Option<&'static str>,
}

// JSON overrides individual actions. Glow has no "unspecified" state, so
// either source can request it.
fn combine(mut json: advanced::Outcome, plugin: advanced::Outcome) -> advanced::Outcome {
    json.show = json.show.or(plugin.show);
    json.name = json.name.or(plugin.name);
    json.alert = json.alert.or(plugin.alert);
    json.sound = json.sound.or(plugin.sound);
    json.color = json.color.or(plugin.color);
    json.glow |= plugin.glow;
    json
}

fn rarity_to_quality(rarity: Option<&str>) -> u8 {
    match rarity.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("lowquality" | "low" | "inferior") => 1,
        Some("normal") => 2,
        Some("hiquality" | "superior") => 3,
        Some("magic") => 4,
        Some("set") => 5,
        Some("rare") => 6,
        Some("unique") => 7,
        Some("crafted") => 8,
        Some("tempered") => 9,
        _ => 0,
    }
}

impl Decision {
    fn evaluate(settings: &store::Settings, facts: &Facts) -> Self {
        let hooks = d2_mod::has_global_hooks().then(|| d2_mod::global_hooks().as_ref());
        Self::evaluate_with_hooks(settings, facts, hooks)
    }

    fn evaluate_with_hooks(
        settings: &store::Settings,
        facts: &Facts,
        hooks: Option<&d2_mod::HookRegistry>,
    ) -> Self {
        let mut outcome = if settings.advanced_enabled {
            let plugin = settings.plugin.as_ref().and_then(|plugin| plugin.evaluate(facts));
            settings.advanced.evaluate_with_plugin(facts, plugin)
        } else {
            advanced::Outcome::default()
        };
        let mut visible = outcome
            .show
            .unwrap_or_else(|| !settings.enabled || settings.native.visible(facts));

        if let Some(registry) = hooks
            && registry.has_hooks(d2_mod::LootEvaluate::ID)
        {
            let mut payload = d2_mod::LootEvaluatePayload {
                item_code: facts.code.clone(),
                item_name: facts.name.clone(),
                quality: rarity_to_quality(facts.rarity.as_deref()),
                item_level: facts.level.unwrap_or(0).min(u32::from(u8::MAX)) as u8,
                rarity: facts.rarity.clone(),
                sockets: facts.sockets,
                visible,
                glow: outcome.glow,
                label: outcome.name.clone(),
                alert: outcome.alert.clone(),
                highlight_color: outcome.color.clone(),
                sound_cue: outcome.sound.clone(),
            };
            let report = registry.dispatch::<d2_mod::LootEvaluate>(&mut payload);
            if report.invoked > 0 {
                visible = payload.visible;
                outcome.glow = payload.glow;
                outcome.name = payload.label;
                outcome.alert = payload.alert;
                outcome.color = payload.highlight_color;
                outcome.sound = payload.sound_cue;
            }
        }

        let prefix_only = outcome
            .name
            .is_none()
            .then(|| outcome.color.as_deref().and_then(advanced::color_code))
            .flatten();
        let mut name = outcome.name;
        if let Some(prefix) = outcome.color.as_deref().and_then(advanced::color_code) {
            let text = name.as_deref().unwrap_or(&facts.name);
            if !text.is_empty() {
                name = Some(format!("{prefix}{text}"));
            }
        }
        Self {
            facts: facts.clone(),
            visible,
            name,
            alert: outcome.alert,
            sound: outcome.sound,
            glow: outcome.glow,
            current: true,
            prefix_only,
        }
    }
}

#[derive(Debug)]
pub struct Runtime {
    pub settings: store::Settings,
    decisions: BTreeMap<GroundKey, Decision>,
    last_arrival: u64,
    last_loot_hook_count: usize,
    alerts: VecDeque<(Instant, String)>,
    sounds: VecDeque<String>,
    glow_arrivals: Vec<GroundKey>,
}

impl Default for Runtime {
    fn default() -> Self {
        #[cfg(test)]
        let settings = store::Settings::default();
        #[cfg(not(test))]
        let settings = store::load().unwrap_or_else(|error| {
            eprintln!("Could not load loot settings: {error}");
            store::Settings::default()
        });
        Self {
            settings,
            decisions: BTreeMap::new(),
            last_arrival: 0,
            last_loot_hook_count: 0,
            alerts: VecDeque::new(),
            sounds: VecDeque::new(),
            glow_arrivals: Vec::new(),
        }
    }
}

impl Runtime {
    /// Invalidate presentation but keep the arrival sequence across edits.
    pub fn changed(&mut self) {
        self.decisions.clear();
        self.alerts.clear();
        self.sounds.clear();
        self.glow_arrivals.clear();
    }

    pub fn reset(&mut self) {
        self.changed();
        self.last_arrival = 0;
    }

    pub fn update(
        &mut self,
        items: &[GroundItemView],
        facts: Option<&BTreeMap<GroundKey, Facts>>,
        now: Instant,
    ) {
        let hooks = d2_mod::has_global_hooks().then(|| d2_mod::global_hooks().as_ref());
        self.update_with_hooks(items, facts, now, hooks);
    }

    /// Evaluates ground items against loot settings and an explicit [`d2_mod::HookRegistry`].
    pub fn update_with_hooks(
        &mut self,
        items: &[GroundItemView],
        facts: Option<&BTreeMap<GroundKey, Facts>>,
        now: Instant,
        hooks: Option<&d2_mod::HookRegistry>,
    ) {
        self.alerts.retain(|(start, _)| now.saturating_duration_since(*start) < ALERT_DURATION);
        let loot_hook_count = hooks.map_or(0, |h| h.hook_count(d2_mod::LootEvaluate::ID));
        if loot_hook_count != self.last_loot_hook_count {
            self.decisions.clear();
            self.last_loot_hook_count = loot_hook_count;
        }
        let has_loot_hooks = loot_hook_count > 0;
        let active_hooks = hooks.filter(|_| has_loot_hooks);

        for decision in self.decisions.values_mut() {
            decision.current = false;
        }

        // Revisions increase across the game, but a snapshot is ordered by item key.
        // Consume even disabled or unresolved arrivals so later edits can't replay them.
        let previous = self.last_arrival;
        for item in items {
            self.last_arrival = self.last_arrival.max(item.arrival);
            if !self.settings.enabled && !self.settings.advanced_enabled && !has_loot_hooks {
                continue;
            }
            let Some(input) = facts.and_then(|map| map.get(&item.key)) else {
                continue;
            };
            let decision = self
                .decisions
                .entry(item.key)
                .or_insert_with(|| Decision::evaluate_with_hooks(&self.settings, input, active_hooks));
            if decision.facts != *input {
                *decision = Decision::evaluate_with_hooks(&self.settings, input, active_hooks);
            }
            decision.current = true;
            if item.arrival > previous && !item.held_drop && !item.refusal_replay && item.fresh_drop() {
                if decision.visible && decision.glow {
                    self.glow_arrivals.push(item.key);
                }
                if let Some(text) = &decision.alert {
                    if self.alerts.len() == ALERT_LIMIT {
                        self.alerts.pop_front();
                    }
                    self.alerts.push_back((now, text.clone()));
                }
                if let Some(sound) = &decision.sound {
                    queue_sound(&mut self.sounds, sound);
                }
            }
        }
        self.decisions.retain(|_, decision| decision.current);
        self.glow_arrivals.retain(|key| self.decisions.get(key).is_some_and(|d| d.visible && d.glow));
    }

    pub fn visible(&self, key: GroundKey) -> bool {
        self.decisions.get(&key).is_none_or(|d| d.visible)
    }

    pub fn name(&self, key: GroundKey) -> Option<&str> {
        self.decisions.get(&key)?.name.as_deref()
    }

    /// Tint-only rules must retain the renderer's amount and multiline base name.
    pub fn style_label(&self, key: GroundKey, label: &mut String) {
        if let Some(prefix) = self.decisions.get(&key).and_then(|d| d.prefix_only) {
            label.insert_str(0, prefix);
        } else if let Some(name) = self.name(key) {
            name.clone_into(label);
        }
    }

    pub fn alerts(&self) -> impl Iterator<Item = &str> {
        self.alerts.iter().map(|(_, text)| text.as_str())
    }

    pub fn take_sounds(&mut self) -> Vec<String> {
        self.sounds.drain(..).collect()
    }

    /// Drain fresh drops separately from the persistent selection returned by `glowing`.
    pub fn take_glow_arrivals(&mut self) -> Vec<GroundKey> {
        std::mem::take(&mut self.glow_arrivals)
    }

    pub fn glowing(&self) -> impl Iterator<Item = GroundKey> + '_ {
        self.decisions.iter().filter_map(|(&key, d)| (d.visible && d.glow).then_some(key))
    }
}

// Up to four requests per update. An unlisted row key never plays, so it takes
// no slot; installed alert rows and valid custom filenames both queue here. At
// the limit, drop a request the sender would deduplicate anyway before evicting
// a distinct cue.
fn queue_sound(queue: &mut VecDeque<String>, sound: &str) {
    if !sounds::is_playable(sound) {
        return;
    }
    if queue.len() == ALERT_LIMIT {
        let same = |a: &String, b: &str| a.eq_ignore_ascii_case(b);
        if queue.iter().any(|queued| same(queued, sound)) {
            return;
        }
        let repeated = (0..queue.len()).find(|&i| queue.iter().skip(i + 1).any(|later| same(later, &queue[i])));
        queue.remove(repeated.unwrap_or(0));
    }
    queue.push_back(sound.to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_items::items::{ItemAction, ItemMode};

    fn drop_view(id: u32) -> GroundItemView {
        GroundItemView {
            key: GroundKey { id, spawn: 1 },
            arrival: u64::from(id),
            subtile: [0; 2],
            depth: 0.0,
            code: Some("r01".into()),
            label: Some("El Rune".into()),
            art: None,
            hover: Default::default(),
            action: ItemAction::AddToGround,
            mode: Some(ItemMode::Dropping),
            held_drop: false,
            refusal_replay: false,
            table: None,
            amount: Default::default(),
            size: None,
            quality: None,
            quality_row: None,
        }
    }

    fn rune() -> Facts {
        Facts {
            code: "r01".into(),
            name: "El Rune".into(),
            equipment: Some(false),
            ..Facts::default()
        }
    }

    fn runtime() -> Runtime {
        let mut runtime = Runtime::default();
        runtime.settings.enabled = true;
        runtime.settings.native.rules.push(native::Rule::for_code("Hide", "r01", false, false).unwrap());
        runtime.settings.advanced_enabled = true;
        runtime.settings.advanced = advanced::Script::parse(
            br#"{"rules":[{"when":{"code":"r01"},"show":true,"name":"[%name]","alert":"%name","sound":"item_gold"}]}"#,
        ).unwrap();
        runtime
    }

    #[test]
    fn plugin_overrides_native_only_when_advanced_rules_are_enabled() {
        let mut rt = Runtime::default();
        rt.settings.enabled = true;
        rt.settings.native.rules.push(native::Rule::for_code("Show", "r01", false, true).unwrap());
        rt.settings.plugin = Some(store::Plugin::Plugy(plugy::Filter::parse(b"Hide\n").unwrap()));
        let item = rune();
        assert!(Decision::evaluate(&rt.settings, &item).visible);
        rt.settings.advanced_enabled = true;
        assert!(!Decision::evaluate(&rt.settings, &item).visible);
        rt.settings.advanced = advanced::Script::parse(
            br#"{"rules":[{"when":{},"show":true}]}"#,
        ).unwrap();
        assert!(Decision::evaluate(&rt.settings, &item).visible);
    }

    #[test]
    fn json_overrides_only_supplied_actions() {
        let json = advanced::Outcome {
            show: Some(false),
            name: Some("JSON".into()),
            sound: Some("first".into()),
            ..Default::default()
        };
        let plugin = advanced::Outcome {
            show: Some(true),
            name: Some("Plugin".into()),
            alert: Some("Found".into()),
            sound: Some("second".into()),
            glow: true,
            color: Some("red".into()),
        };
        let result = combine(json, plugin);
        assert_eq!(result.show, Some(false));
        assert_eq!(result.name.as_deref(), Some("JSON"));
        assert_eq!(result.alert.as_deref(), Some("Found"));
        assert_eq!(result.sound.as_deref(), Some("first"));
        assert_eq!(result.color.as_deref(), Some("red"));
        assert!(result.glow);
    }

    #[test]
    fn separate_tint_counts_toward_the_rendered_json_name_limit() {
        let mut rt = runtime();
        let item = rune();
        let red = advanced::color_code("red").unwrap();
        let exact = 512 - red.len() - item.name.len();
        for extra in [0, 1] {
            let pad = "x".repeat(exact + extra);
            let json = format!(r#"{{"rules":[{{"when":{{}},"name":"{pad}%name","color":"red","alert":"%name","show":true}}]}}"#);
            rt.settings.advanced = advanced::Script::parse(json.as_bytes()).unwrap();
            let key = drop_view(1).key;
            let decision = Decision::evaluate(&rt.settings, &item);
            assert!(decision.visible);
            assert_eq!(decision.alert.as_deref(), Some(item.name.as_str()));
            rt.decisions.insert(key, decision);
            let mut label = "Formatted base".to_owned();
            rt.style_label(key, &mut label);
            if extra == 0 {
                assert_eq!(label, format!("{red}{pad}{}", item.name));
                assert_eq!(label.len(), 512);
            } else {
                assert_eq!(label, format!("{red}Formatted base"));
                let plugin = advanced::Outcome { name: Some("Spare".into()), ..Default::default() };
                let fallback = rt.settings.advanced.evaluate_with_plugin(&item, Some(plugin));
                assert_eq!(fallback.name.as_deref(), Some("Spare"));
            }
        }
    }

    #[test]
    fn separate_json_tint_bounds_bh_and_plugy_replacements() {
        let mut rt = runtime();
        let key = drop_view(1).key;
        let red = advanced::color_code("red").unwrap();
        let exact = 512 - red.len();
        rt.settings.advanced = advanced::Script::parse(
            br#"{"rules":[{"when":{},"color":"red","alert":"%name"}]}"#,
        ).unwrap();
        for bytes in [exact, exact + 1, 512] {
            let replacement = "x".repeat(bytes);
            for source in [
                format!("ItemDisplay[r01]: {replacement}"),
                format!("Show\n SetName {replacement}"),
            ] {
                rt.settings.plugin = Some(store::Plugin::parse(source.as_bytes()).unwrap());
                let decision = Decision::evaluate(&rt.settings, &rune());
                assert!(decision.visible);
                assert_eq!(decision.alert.as_deref(), Some("El Rune"));
                rt.decisions.insert(key, decision);
                let mut label = "Formatted\nBase".to_owned();
                rt.style_label(key, &mut label);
                if bytes == exact {
                    assert_eq!(label, format!("{red}{replacement}"));
                    assert_eq!(label.len(), 512);
                } else {
                    assert_eq!(label, format!("{red}Formatted\nBase"));
                }
            }
        }
    }

    #[test]
    fn combined_tint_checks_fallback_without_losing_json_precedence() {
        let red = advanced::color_code("red").unwrap();
        let long = "x".repeat(513 - red.len());
        for (json, plugin, expected) in [
            ("Winner", long.as_str(), Some("Winner")),
            (long.as_str(), "Spare", Some("Spare")),
            (long.as_str(), long.as_str(), None),
            ("%name", "Spare", None),
        ] {
            let source = format!(r#"{{"rules":[{{"when":{{}},"name":"{json}","color":"red"}}]}}"#);
            let script = advanced::Script::parse(source.as_bytes()).unwrap();
            let fallback = advanced::Outcome {
                name: Some(plugin.to_owned()),
                glow: true,
                ..Default::default()
            };
            let result = script.evaluate_with_plugin(&rune(), Some(fallback));
            assert_eq!(result.name.as_deref(), expected);
            assert_eq!(result.color.as_deref(), Some("red"));
            assert!(result.glow);
        }
    }

    #[test]
    fn color_uses_original_or_replacement_and_only_visible_items_glow() {
        let mut rt = runtime();
        rt.settings.advanced = advanced::Script::parse(
            br#"{"rules":[
                {"when":{"code":"r01"},"color":"gold","glow":true,"show":true},
                {"when":{"code":"r02"},"color":"gold","glow":true,"name":"New"},
                {"when":{},"glow":true,"show":false}
            ]}"#,
        ).unwrap();
        let items = [drop_view(1), drop_view(2), drop_view(3)];
        let map = BTreeMap::from([
            (items[0].key, rune()),
            (items[1].key, Facts { code: "r02".into(), ..rune() }),
            (items[2].key, Facts { code: "r03".into(), ..rune() }),
        ]);
        let now = Instant::now();
        rt.update(&items, Some(&map), now);
        assert_eq!(rt.name(items[0].key), Some("\u{ff}c4El Rune"));
        assert_eq!(rt.name(items[1].key), Some("\u{ff}c4New"));
        let mut text = String::from("325 Gold");
        rt.style_label(items[0].key, &mut text);
        assert_eq!(text, "\u{ff}c4325 Gold");
        assert_eq!(rt.glowing().collect::<Vec<_>>(), [items[0].key, items[1].key]);
        rt.update(&[], None, now);
        assert_eq!(rt.glowing().count(), 0);
    }

    #[test]
    fn settings_and_fact_changes_recompute_without_replaying() {
        let mut rt = runtime();
        let now = Instant::now();
        let items = [drop_view(1)];
        let key = items[0].key;
        let mut map = BTreeMap::from([(key, rune())]);
        rt.settings.advanced_enabled = false;
        rt.update(&items, Some(&map), now);
        assert!(!rt.visible(key));
        assert_eq!(rt.name(key), None);
        rt.settings.advanced_enabled = true;
        rt.changed();
        rt.update(&items, Some(&map), now);
        assert!(rt.visible(key));
        assert_eq!(rt.name(key), Some("[El Rune]"));
        assert_eq!(rt.alerts().count(), 0);
        assert!(rt.take_sounds().is_empty());
        map.get_mut(&key).unwrap().code = "r02".into();
        rt.update(&items, Some(&map), now);
        assert!(rt.visible(key));
        assert_eq!(rt.name(key), None);
        rt.update(&items, None, now);
        assert!(rt.decisions.is_empty());
        assert!(rt.visible(key));
    }

    #[test]
    fn only_new_world_drops_alert_and_reset_starts_a_new_game() {
        let mut rt = runtime();
        let now = Instant::now();
        let mut items = [drop_view(1)];
        let map = BTreeMap::from([(items[0].key, rune())]);
        items[0].action = ItemAction::OnGround;
        items[0].mode = Some(ItemMode::OnGround);
        rt.update(&items, Some(&map), now);
        items[0] = drop_view(1);
        for (arrival, held, refusal) in [(2, true, false), (3, true, true), (4, false, true)] {
            items[0].arrival = arrival;
            items[0].held_drop = held;
            items[0].refusal_replay = refusal;
            rt.update(&items, Some(&map), now);
        }
        assert_eq!(rt.alerts().count(), 0);
        assert!(rt.take_sounds().is_empty());
        items[0].arrival = 5;
        items[0].refusal_replay = false;
        rt.update(&items, Some(&map), now);
        rt.update(&items, Some(&map), now);
        assert_eq!(rt.alerts().collect::<Vec<_>>(), ["El Rune"]);
        assert_eq!(rt.take_sounds(), ["item_gold"]);
        assert!(rt.take_sounds().is_empty());
        rt.update(&[], None, now + ALERT_DURATION);
        assert!(rt.decisions.is_empty());
        rt.update(&items, Some(&map), now + ALERT_DURATION);
        assert_eq!(rt.alerts().count(), 0);
        assert!(rt.take_sounds().is_empty());
        rt.reset();
        rt.update(&[drop_view(1)], Some(&map), now + ALERT_DURATION);
        assert_eq!(rt.alerts().count(), 1);
        assert_eq!(rt.take_sounds(), ["item_gold"]);
    }

    #[test]
    fn glow_arrivals_drain_once_for_visible_drops_independently_of_sound() {
        let mut rt = runtime();
        rt.settings.advanced = advanced::Script::parse(
            br#"{"rules":[{"when":{"code":"r01"},"show":true,"glow":true}]}"#,
        ).unwrap();
        let now = Instant::now();
        let items: Vec<_> = (1..=6).rev().map(drop_view).collect();
        let facts = items.iter().map(|item| (item.key, rune())).collect();
        rt.update(&items, Some(&facts), now);
        rt.update(&items, Some(&facts), now);
        assert!(rt.take_sounds().is_empty());
        assert_eq!(rt.take_glow_arrivals(), items.iter().map(|item| item.key).collect::<Vec<_>>());
        assert!(rt.take_glow_arrivals().is_empty());
        assert_eq!(rt.glowing().count(), items.len());

        let mut next = drop_view(7);
        for (arrival, held, refusal) in [(7, true, false), (8, false, true), (9, true, true)] {
            next.arrival = arrival;
            next.held_drop = held;
            next.refusal_replay = refusal;
            let map = BTreeMap::from([(next.key, rune())]);
            rt.update(std::slice::from_ref(&next), Some(&map), now);
            assert!(rt.take_glow_arrivals().is_empty());
        }
    }

    #[test]
    fn glow_arrivals_do_not_replay_after_edits_late_facts_or_pickup() {
        let mut rt = runtime();
        rt.settings.advanced = advanced::Script::parse(
            br#"{"rules":[{"when":{"code":"r01","sockets":4},"show":true,"glow":true}]}"#,
        ).unwrap();
        let now = Instant::now();
        let mut items = [drop_view(1)];
        let key = items[0].key;
        let mut map = BTreeMap::from([(key, rune())]);
        rt.update(&items, Some(&map), now);
        map.get_mut(&key).unwrap().sockets = Some(4);
        rt.update(&items, Some(&map), now);
        assert_eq!(rt.glowing().next(), Some(key));
        assert!(rt.take_glow_arrivals().is_empty());

        items[0].arrival = 2;
        rt.update(&items, Some(&map), now);
        rt.changed();
        rt.update(&items, Some(&map), now);
        assert_eq!(rt.glowing().next(), Some(key));
        assert!(rt.take_glow_arrivals().is_empty());

        items[0].arrival = 3;
        rt.update(&items, Some(&map), now);
        rt.update(&[], None, now);
        assert!(rt.take_glow_arrivals().is_empty());
        items[0].arrival = 4;
        rt.update(&items, Some(&map), now);
        assert_eq!(rt.take_glow_arrivals(), [key]);
    }

    #[test]
    fn sound_slots_keep_distinct_playable_cues() {
        let mut queue = VecDeque::new();
        for key in ["item_gem", "item_rune", "item_rune", "item_rune", "ITEM_RUNE", "Drop_1"] {
            queue_sound(&mut queue, key);
        }
        // A fifth rune and an uninstalled key never push the gem out.
        assert_eq!(queue, ["item_gem", "item_rune", "item_rune", "item_rune"]);
        queue_sound(&mut queue, "item_gold");
        assert_eq!(queue, ["item_gem", "item_rune", "item_rune", "item_gold"]);
        queue_sound(&mut queue, "item_ring");
        assert_eq!(queue, ["item_gem", "item_rune", "item_gold", "item_ring"]);
        // Four distinct cues: the oldest makes room as before.
        queue_sound(&mut queue, "item_charm");
        assert_eq!(queue, ["item_rune", "item_gold", "item_ring", "item_charm"]);
        let mut fresh = VecDeque::new();
        queue_sound(&mut fresh, "Drop_1");
        assert!(fresh.is_empty());
    }

    #[test]
    fn unordered_batch_and_disabled_arrivals() {
        let mut rt = runtime();
        let now = Instant::now();
        let items: Vec<_> = (1..=6).rev().map(drop_view).collect();
        let map = items.iter().map(|item| {
            (item.key, Facts { name: item.key.id.to_string(), ..rune() })
        }).collect();
        rt.update(&items, Some(&map), now);
        assert_eq!(rt.alerts().collect::<Vec<_>>(), ["4", "3", "2", "1"]);
        assert_eq!(rt.sounds.len(), ALERT_LIMIT);
        rt.reset();
        assert!(rt.take_sounds().is_empty());
        rt.settings.enabled = false;
        rt.settings.advanced_enabled = false;
        rt.update(&items, Some(&map), now);
        assert_eq!(rt.name(items[0].key), None);
        rt.settings.advanced_enabled = true;
        rt.changed();
        rt.update(&items, Some(&map), now);
        assert_eq!(rt.name(items[0].key), Some("[6]"));
        assert_eq!(rt.alerts().count(), 0);
    }
}
