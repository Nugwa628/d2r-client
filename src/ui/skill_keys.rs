//! The client's skill keys and the Display Active Skill Bindings row.
//!
//! **Keys**. The client's Controls page lists one row for every keyboard command the client carries out, with the keys it
//! dispatches by default; [`client_keys`] applies those rows to the game's bindings after `window::load_keys`.
//! 1. The client's Controls page has its own document `keybindings-client.json` (settings folder, beside the viewer's
//!    `keybindings.json`) with the client's defaults ([`client_defaults`], `options::HostKeys`). The document holds only the
//!    rows the user changed (an explicit unbind is `[null, null]`) and is stamped with [`DEFAULTS_REVISION`]; an older full
//!    dump is upgraded against [`previous_defaults`], where a row still at its old default counts as untouched.
//! 2. [`CLIENT_KEYS`] is the table of the defaults: F1–F8 ([`SKILL_KEYS`]) for Skills 1–8, 1–4 ([`BELT_KEYS`]) for Belt 1–4,
//!    `` ` `` ([`BELT_SHOW_KEY`]) for Show Belt, F ([`ZOOM_KEY`]) for Zoom, W ([`SWAP_KEY`]) for Swap Weapons, P / O
//!    ([`HOST_SCREEN_KEYS`]) for Party / Mercenary, and the screens, movement, phrase, Show Items and automap rows the
//!    client dispatches. Every other row keeps its viewer default minus the table's inputs, so no input appears twice.
//! 3. An explicit row (a Controls row that differs from [`client_defaults`], an unbind included) replaces the keys of the
//!    game command it targets ([`target_id`]) exactly, also when it was rebound to a key that is the viewer's default.
//! 4. Every other input holder gives up the inputs of every explicit row: an untouched Controls default, a command of the
//!    installed `.key` file and the hidden aliases (`GameKeys::yield_inputs`), so an explicit key is never stolen by a
//!    default that the dispatch looks at first. Rows the client reads itself ([`target_id`] is None: HUD, Chat, Mini Map,
//!    Legacy Toggle, Loot Filter, Show Items (Unfiltered)) claim their inputs the same way.
//! 5. Untouched Skill 1–8 rows use F1–F8 as Key 1 and keep a distinct `.key` file binding as Key 2 unless an explicit row
//!    claims it. Skill 9–16 keep the key file's keys. Untouched Belt 1–4 rows yield any key a skill holds.
//!
//! `D2R_CLIENT_SKILL_KEYS=0` keeps the game key file alone (F1-F8, belt 1-4, show belt `` ` ``).
//!
//! **Bind row** ([`bind_row`]): the always-shown skill bar of the Gameplay row Display Active Skill Bindings
//! (`gameplay.skill_bindings`, default on; installed tooltip "display active hotkey bound skills on the in-game UI").
//! Display Active Skill Bindings is independent of Quick Cast. Even
//! without Quick Cast the bar shows every skill that has a key binding. Quick Cast Skills ([`super::quick_cast`]) only
//! changes what a key does (select vs cast), not the bar. The row lists the skills on the server's hotkey slots that
//! have a key, in slot order, drawn by `d2r_ui::playtest_hud::draw_skill_binds` (the installed `hudpanelhd.json`
//! `SkillBindTemplate`: rect (690, 80) scale 0.9 in the HUD panel, `skillsOnRow` 13; at 3840x2160 the first icon
//! starts at (1156, 1828), 117 px, and the ref's first icon at (1157, 1826) of the same size confirms it). Skills the
//! use check forbids draw red ([`super::skill_use`]). `D2R_CLIENT_SKILL_BINDS=0` hides it.
use d2r_ui::bindings::game_keys::{self, GameCommand, GameKeys, KEY_FILE_ROWS};
use d2r_ui::bindings::{Bindings, Input, COMMANDS};
use d2r_ui::playtest_hud::{Icon, SkillSlot};

use crate::presentation::Snapshot;

/// The skill key rule's off switch (module note).
pub const ENV: &str = "D2R_CLIENT_SKILL_KEYS";
/// The bind row's off switch.
pub const BINDS_ENV: &str = "D2R_CLIENT_SKILL_BINDS";
/// The client's Controls document (module note, step 1).
pub const DOC: &str = "keybindings-client.json";
/// Skill 1-8 of the client's defaults (F1-F8).
pub const SKILL_KEYS: [u16; 8] = [0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77];
/// Default Show Belt key (Backquote / tilde).
pub const BELT_SHOW_KEY: u16 = 0xC0;
/// Default Use Belt 1-4 keys (1-4).
pub const BELT_KEYS: [u16; 4] = [0x31, 0x32, 0x33, 0x34];
/// Default Zoom key (id 57, F).
pub const ZOOM_KEY: u16 = 0x46;
/// Default Swap Weapons key (W).
pub const SWAP_KEY: u16 = 0x57;

fn row(id: &str) -> Option<usize> {
    COMMANDS.iter().position(|c| c.id == id)
}

/// Client commands from the applied Controls document. No inferred key-file ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LootAction {
    OpenFilter,
    ShowUnfiltered,
}

/// Resolve one exact input after modal and modifier gating. Keep both user slots and
/// other game bindings authoritative, including aliases absent from the Controls list.
pub fn loot_action(keys: &GameKeys, bindings: &Bindings, input: Input) -> Option<LootAction> {
    let open = row("loot_filter")?;
    let show = row("show_items_unfiltered")?;
    let assigned = |ci| (0..2).any(|slot| bindings.get(ci, slot) == Some(input));
    let action = if assigned(open) {
        LootAction::OpenFilter
    } else if assigned(show) {
        LootAction::ShowUnfiltered
    } else {
        return None;
    };
    (!keys.uses_input(input)).then_some(action)
}

/// Default screen bindings and key file ids for Party (id 2 = P) and Mercenary (id 54 = O).
pub const HOST_SCREEN_KEYS: [(&str, u16); 2] = [("party", 0x50), ("hireling", 0x4F)];

const fn k(vk: u16) -> Option<Input> {
    Some(Input::Key(vk))
}

/// The client's Controls defaults (module note, step 2): row id -> [Key 1, Key 2], what the client dispatches.
pub const CLIENT_KEYS: &[(&str, [Option<Input>; 2])] = &[
    ("skill1", [k(SKILL_KEYS[0]), None]),
    ("skill2", [k(SKILL_KEYS[1]), None]),
    ("skill3", [k(SKILL_KEYS[2]), None]),
    ("skill4", [k(SKILL_KEYS[3]), None]),
    ("skill5", [k(SKILL_KEYS[4]), None]),
    ("skill6", [k(SKILL_KEYS[5]), None]),
    ("skill7", [k(SKILL_KEYS[6]), None]),
    ("skill8", [k(SKILL_KEYS[7]), None]),
    ("skill_prev", [Some(Input::WheelUp), None]),
    ("skill_next", [Some(Input::WheelDown), None]),
    ("belt_show", [k(BELT_SHOW_KEY), None]),
    ("belt1", [k(BELT_KEYS[0]), None]),
    ("belt2", [k(BELT_KEYS[1]), None]),
    ("belt3", [k(BELT_KEYS[2]), None]),
    ("belt4", [k(BELT_KEYS[3]), None]),
    ("zoom", [k(ZOOM_KEY), None]),
    ("weapons", [k(SWAP_KEY), None]),
    ("party", [k(HOST_SCREEN_KEYS[0].1), None]),
    ("hireling", [k(HOST_SCREEN_KEYS[1].1), None]),
    ("character", [k(0x41), k(0x43)]),
    ("inventory", [k(0x49), k(0x42)]),
    ("message_log", [k(0x4D), None]),
    ("quest_log", [k(0x51), None]),
    ("skill_tree", [k(0x54), None]),
    ("skill_pick", [k(0x53), None]),
    ("automap", [k(0x09), Some(Input::Mouse(3))]),
    ("minimap", [k(0x56), None]),
    ("chat", [k(0x0D), None]),
    ("clear_screen", [k(0x20), None]),
    ("toggle_renderer", [k(0x47), None]),
    ("run", [k(0x11), None]),
    ("run_lock", [k(0x52), None]),
    ("stand_still", [k(0x10), None]),
    ("force_move", [k(0x45), None]),
    ("fly_forward", [None, None]),
    ("fly_right", [None, None]),
    ("fly_back", [None, None]),
    ("fly_left", [None, None]),
    ("show_items", [k(0x12), Some(Input::Mouse(4))]),
    ("show_items_unfiltered", [k(0xDC), None]),
    ("say0", [k(0x60), None]),
    ("say1", [k(0x61), None]),
    ("say2", [k(0x62), None]),
    ("say3", [k(0x63), None]),
    ("say4", [k(0x64), None]),
    ("say5", [k(0x65), None]),
    ("say6", [k(0x66), None]),
    ("say7", [k(0x67), None]),
];

/// The client's Controls defaults: [`CLIENT_KEYS`] over the viewer's rows, which lose every input the table holds.
pub fn client_defaults() -> Bindings {
    let mut b = Bindings::default();
    let mut taken = Vec::new();
    for (id, slots) in CLIENT_KEYS {
        if let Some(ci) = row(id) {
            b.slots[ci] = *slots;
            taken.push(ci);
        }
    }
    let used: Vec<Input> = taken.iter().flat_map(|&ci| b.slots[ci].into_iter().flatten()).collect();
    for (ci, slots) in b.slots.iter_mut().enumerate() {
        if taken.contains(&ci) {
            continue;
        }
        for x in slots.iter_mut() {
            if x.is_some_and(|i| used.contains(&i)) {
                *x = None;
            }
        }
    }
    b
}

/// Revision of [`client_defaults`] (the document's `defaults_revision`). 1: every client game command has a row.
pub const DEFAULTS_REVISION: u32 = 1;

/// The client defaults before revision 1 (F1-F8, ` / 1-4, F, W, P, O over the viewer rows). Frozen: never edit.
fn client_defaults_r0() -> Bindings {
    let mut b = Bindings::default();
    let mut taken = Vec::new();
    for (n, vk) in SKILL_KEYS.iter().enumerate() {
        if let Some(ci) = row(&format!("skill{}", n + 1)) {
            b.slots[ci] = [Some(Input::Key(*vk)), None];
            taken.push(ci);
        }
    }
    if let Some(ci) = row("belt_show") {
        b.slots[ci] = [Some(Input::Key(BELT_SHOW_KEY)), None];
        taken.push(ci);
    }
    for (n, vk) in BELT_KEYS.iter().enumerate() {
        if let Some(ci) = row(&format!("belt{}", n + 1)) {
            b.slots[ci] = [Some(Input::Key(*vk)), None];
            taken.push(ci);
        }
    }
    if let Some(ci) = row("zoom") {
        b.slots[ci] = [Some(Input::Key(ZOOM_KEY)), None];
        taken.push(ci);
    }
    if let Some(ci) = row("weapons") {
        b.slots[ci] = [Some(Input::Key(SWAP_KEY)), None];
        taken.push(ci);
    }
    // Party (id 2 = P) and Mercenary (id 54 = O) claim their installed defaults from viewer-only rows.
    for (id, vk) in HOST_SCREEN_KEYS {
        if let Some(ci) = row(id) {
            b.slots[ci] = [Some(Input::Key(vk)), None];
            taken.push(ci);
        }
    }
    let used: Vec<Input> = taken.iter().flat_map(|&ci| b.slots[ci].into_iter().flatten()).collect();
    for (ci, slots) in b.slots.iter_mut().enumerate() {
        if taken.contains(&ci) {
            continue;
        }
        for x in slots.iter_mut() {
            if x.is_some_and(|i| used.contains(&i)) {
                *x = None;
            }
        }
    }
    b
}

/// The client defaults of an older [`DEFAULTS_REVISION`], to tell the rows an old full-dump document left untouched.
pub fn previous_defaults(revision: u32) -> Option<Bindings> {
    (revision == 0).then(client_defaults_r0)
}

/// The key file command id a Controls row sets (`None`: the client reads the row itself).
pub fn target_id(ci: usize) -> Option<u32> {
    COMMANDS.get(ci)?.game_name.and_then(game_keys::key_file_id)
}

/// [`target_id`] of the row `id`.
pub fn target_id_of(id: &str) -> Option<u32> {
    row(id).and_then(target_id)
}

/// The explicit rows (module note, step 3) and the key file ids they set.
struct Explicit {
    rows: Vec<usize>,
    kept: Vec<u32>,
}

/// Module note, step 3: every row that differs from [`client_defaults`] replaces the keys of its target exactly.
fn apply_explicit_rows(keys: &mut GameKeys, bindings: &Bindings) -> Explicit {
    let d = client_defaults();
    let rows: Vec<usize> = bindings.slots.iter().enumerate().filter(|(ci, s)| d.slots.get(*ci) != Some(*s)).map(|(ci, _)| ci).collect();
    let mut kept = Vec::new();
    for &ci in &rows {
        if let Some(id) = target_id(ci) {
            keys.set_by_id(id, bindings.slots[ci]);
            kept.push(id);
            keys.notes.push(format!("override: {} from the client's Controls tab", COMMANDS[ci].id));
        }
    }
    Explicit { rows, kept }
}

/// Module note, step 3 only: returns the Skill numbers an explicit row set.
pub fn apply_client_overrides(keys: &mut GameKeys, bindings: &Bindings) -> Vec<u8> {
    let explicit = apply_explicit_rows(keys, bindings);
    (1..=16u8).filter(|n| GameCommand::Skill(*n).id().is_some_and(|id| explicit.kept.contains(&id))).collect()
}

/// Measured defaults of the movement commands (key file ids and virtual keys): run Ctrl, run lock R, stand still Shift,
/// force move E. They count while the key file has no key for the command (`window::move_input` module note).
pub const MOVEMENT_DEFAULTS: [(u32, u16); 4] = [(34, 0x11), (35, 0x52), (36, 0x10), (59, 0x45)];

static KEY_FILE: std::sync::RwLock<Option<GameKeys>> = std::sync::RwLock::new(None);

/// Keeps the keys of the game's key file for [`hidden_inputs`].
pub fn keep_key_file(keys: &GameKeys) {
    *KEY_FILE.write().unwrap_or_else(|e| e.into_inner()) = Some(keys.clone());
}

/// Key file commands without a [`GameCommand`] that the client acts on, with their string keys. A key file also holds
/// commands the client does nothing with, such as Help or the spoken messages. Their keys are free.
const MORE_COMMANDS: [(u32, &str); 10] = [
    (3, "CfgMessageLog"), (34, "CfgRun"), (35, "CfgRunLock"), (36, "CfgStandStill"), (37, "CfgShowItems"), (59, "CfgForceMove"),
    (63, "CfgMoveUp"), (64, "CfgMoveRight"), (65, "CfgMoveDown"), (66, "CfgMoveLeft"),
];

/// Every input the client uses with these Controls bindings, also those no row shows, such as F1-F8 for Skill 1-8.
/// Each has its command's string key. The default keys of mods stay away from them.
pub fn hidden_inputs(bindings: &Bindings) -> Vec<(Input, String)> {
    let file = KEY_FILE.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let keys = client_keys(file, bindings);
    let name = |id: u32| {
        let more = || KEY_FILE_ROWS.iter().chain(&MORE_COMMANDS).find(|r| r.0 == id).map(|r| r.1.to_string());
        GameCommand::from_id(id).map(|c| c.game_name()).or_else(more)
    };
    let movement = MOVEMENT_DEFAULTS.into_iter().filter(|d| keys.by_id(d.0) == [None, None]).map(|(id, vk)| (id, Input::Key(vk)));
    let show_items = d2r_ui::ground_labels::show_items_keys(&keys).into_iter().flatten().map(|input| (37, input));
    let chat = (Input::Key(0x0D), "CfgChat".to_string());
    keys.bound().filter(|b| b.0 != 37).chain(movement).chain(show_items).filter_map(|(id, input)| Some((input, name(id)?))).chain([chat]).collect()
}

/// The game's keys with the client's Controls rows (module note). Notes go to `keys.notes`.
pub fn client_keys(mut keys: GameKeys, bindings: &Bindings) -> GameKeys {
    if !super::switch_on(ENV) {
        keys.notes.push(format!("skill keys: the key file alone ({ENV}=0)"));
        return keys;
    }
    let file: Vec<_> = (1..=8u8).map(|n| keys.inputs(GameCommand::Skill(n))).collect();
    let explicit = apply_explicit_rows(&mut keys, bindings);
    let set_by_row = |c: GameCommand| c.id().is_some_and(|id| explicit.kept.contains(&id));
    let assigned_inputs: Vec<Input> = bindings.slots.iter().flatten().flatten().copied().collect();
    for n in 1..=8u8 {
        if set_by_row(GameCommand::Skill(n)) {
            continue;
        }
        let primary = Some(Input::Key(SKILL_KEYS[usize::from(n - 1)]));
        let alias = file[usize::from(n - 1)]
            .iter()
            .flatten()
            .copied()
            .find(|i| Some(*i) != primary && !assigned_inputs.contains(i));
        keys.set_inputs(GameCommand::Skill(n), [primary, alias]);
    }
    let skill: Vec<_> = (1..=16u8).flat_map(|n| keys.inputs(GameCommand::Skill(n))).flatten().collect();
    for c in 1..=4u8 {
        if set_by_row(GameCommand::Belt(c)) {
            continue;
        }
        let belt = keys.inputs(GameCommand::Belt(c));
        let kept = belt.map(|i| i.filter(|i| !skill.contains(i)));
        if kept != belt {
            keys.set_inputs(GameCommand::Belt(c), kept);
            keys.notes.push(format!("skill keys: Belt {c} gave {:?} to a skill key", belt.iter().flatten().filter(|i| skill.contains(i)).collect::<Vec<_>>()));
        }
    }
    let claimed: Vec<Input> = explicit.rows.iter().flat_map(|&ci| bindings.slots[ci].into_iter().flatten()).collect();
    for (id, input) in keys.yield_inputs(&claimed, &explicit.kept) {
        keys.notes.push(format!("skill keys: command {id} gave {input:?} to a Controls row"));
    }
    keys.notes.push("skill keys: the client's Controls rows over the key file (Skill 1-8 F1-F8, Belt 1-4 1-4, Show Belt `)".into());
    keys
}

/// Whether the applied Controls bindings changed since the last call (the window reloads its keys then).
pub fn bindings_changed(seen: &mut Option<Vec<[Option<d2r_ui::bindings::Input>; 2]>>, bindings: &Bindings) -> bool {
    if seen.as_ref() == Some(&bindings.slots) {
        return false;
    }
    let first = seen.is_none();
    *seen = Some(bindings.slots.clone());
    !first
}

/// Whether the bind row shows (module note): the Display Active Skill Bindings row is on and the switch allows it;
/// Quick Cast plays no part.
pub fn binds_shown(store: &d2r_ui::options::store::Shared) -> bool {
    super::switch_on(BINDS_ENV)
        && store.read().is_ok_and(|s| s.get_bool(d2r_ui::options::store::gameplay::ids::SKILL_BINDINGS))
}

/// The bind row's buttons (module note): the server's hotkey slots with a skill and a key, in slot order, each with
/// its installed icon (`icon_of`, the window's skill tables), key name, quantity and the use check (`unusable` of the
/// skill and its owner, [`super::skill_use::Rule`]). Empty while hidden.
pub fn bind_row<'a>(shown: bool, snapshot: &Snapshot, icon_of: impl Fn(u16) -> Option<Icon<'a>>, unusable: impl Fn(u16, Option<u32>) -> bool, skill_keys: &'a [Option<String>; 16]) -> Vec<SkillSlot<'a>> {
    let Some(view) = snapshot.skills.as_deref().filter(|_| shown) else { return Vec::new() };
    view.hotkeys
        .iter()
        .zip(skill_keys)
        .filter_map(|(slot, key)| {
            let h = (*slot)?;
            let key = key.as_deref().filter(|k| !k.trim().is_empty())?;
            let icon = icon_of(h.skill)?;
            let quantity = view.selectable.iter().find(|s| s.id == h.skill && s.source == h.source).and_then(|s| s.quantity).map(u32::from);
            Some(SkillSlot { icon: Some(icon), hotkey: Some(key), quantity, unusable: unusable(h.skill, h.source) })
        })
        .collect()
}

#[cfg(test)]
mod loot_tests {
    use super::*;
    use d2r_ui::options::Options;

    #[test]
    fn loot_capture_apply_reload_and_conflict_use_the_client_document() {
        let open = row("loot_filter").unwrap();
        let show = row("show_items_unfiltered").unwrap();
        let mut options = Options::in_memory();
        options.set_host(super::super::support::CLIENT);
        let before = options.bindings().clone();
        assert_eq!(before, client_defaults());
        options.begin_edit();
        options.start_capture(open, 1);
        options.capture_key(Input::Key(0x10));
        options.capture_key(Input::Key(0xdb));
        options.start_capture(show, 0);
        options.capture_key(Input::Mouse(5));
        assert_eq!(options.bindings(), &before);
        options.apply();
        options.reload();
        let saved = options.bindings();
        let keys = client_keys(GameKeys::defaults(), saved);
        assert_eq!(loot_action(&keys, saved, Input::ShiftKey(0xdb)), Some(LootAction::OpenFilter));
        assert_eq!(loot_action(&keys, saved, Input::Key(0xdb)), None);
        assert_eq!(loot_action(&keys, saved, Input::Mouse(5)), Some(LootAction::ShowUnfiltered));
        assert_eq!(loot_action(&keys, saved, Input::Key(0xdc)), None);
        for (i, slots) in before.slots.iter().enumerate() {
            if i != open && i != show {
                assert_eq!(&saved.slots[i], slots, "{}", COMMANDS[i].id);
            }
        }
        options.begin_edit();
        options.start_capture(open, 0);
        options.capture_key(Input::Mouse(5));
        options.apply();
        options.reload();
        let saved = options.bindings();
        assert!(saved.unbound(show));
        assert_eq!(loot_action(&keys, saved, Input::Mouse(5)), Some(LootAction::OpenFilter));
        assert_eq!(loot_action(&keys, saved, Input::Key(0xdc)), None, "an explicit unbind has no Backslash fallback");
        let applied = saved.clone();
        options.begin_edit();
        options.defaults(d2r_ui::options::Page::KeyBindings);
        options.discard();
        assert_eq!(options.bindings(), &applied);
        options.defaults(d2r_ui::options::Page::KeyBindings);
        options.apply();
        options.reload();
        assert_eq!(options.bindings(), &before);
    }

    #[test]
    fn loot_wheel_reassignment_leaves_the_other_skill_cycle_direction_intact() {
        let mut b = client_defaults();
        b.assign(row("show_items_unfiltered").unwrap(), 1, Input::WheelUp);
        let mut keys = GameKeys::defaults();
        apply_client_overrides(&mut keys, &b);
        assert_eq!(loot_action(&keys, &b, Input::WheelUp), Some(LootAction::ShowUnfiltered));
        assert_eq!(loot_action(&keys, &b, Input::WheelDown), None);
        assert!(keys.inputs(GameCommand::SkillNext).contains(&Some(Input::WheelDown)));
    }

    #[test]
    fn loot_backslash_yields_to_other_bindings_and_both_user_slots() {
        let mut b = client_defaults();
        let mut keys = client_keys(GameKeys::defaults(), &b);
        let open = row("loot_filter").unwrap();
        let show = row("show_items_unfiltered").unwrap();
        let slash = Input::Key(0xdc);
        assert_eq!(loot_action(&keys, &b, slash), Some(LootAction::ShowUnfiltered));
        for vk in [b'C', b'L', b'U'] {
            assert_eq!(loot_action(&keys, &b, Input::Key(vk.into())), None);
        }
        keys.set_by_id(1000, [None, Some(slash)]);
        assert_eq!(loot_action(&keys, &b, slash), None);
        keys.set_by_id(1000, [None, None]);
        b.assign(row("record").unwrap(), 1, slash);
        assert_eq!(loot_action(&keys, &b, slash), None);
        b.assign(open, 0, slash);
        assert_eq!(loot_action(&keys, &b, slash), Some(LootAction::OpenFilter));
        b.clear(open, 0);
        b.assign(show, 1, Input::Key(0xdd));
        assert_eq!(loot_action(&keys, &b, slash), None);
        assert_eq!(loot_action(&keys, &b, Input::Key(0xdd)), Some(LootAction::ShowUnfiltered));
        b.assign(show, 0, slash);
        assert_eq!(loot_action(&keys, &b, slash), Some(LootAction::ShowUnfiltered));
        assert_eq!(loot_action(&keys, &b, Input::Key(0xdd)), Some(LootAction::ShowUnfiltered));
    }

    #[test]
    fn an_older_document_row_on_backslash_keeps_it_and_the_loot_row_yields() {
        let base = client_defaults();
        let text = r#"{"bindings":{"record":["key:0xdc",null]}}"#;
        let b = Bindings::from_text_host(text, &base, DEFAULTS_REVISION, previous_defaults);
        assert_eq!(b.get(row("record").unwrap(), 0), Some(Input::Key(0xdc)));
        assert!(b.unbound(row("loot_filter").unwrap()));
        assert!(b.unbound(row("show_items_unfiltered").unwrap()), "the explicit record row holds Backslash");
        assert_eq!(loot_action(&GameKeys::defaults(), &b, Input::Key(0xdc)), None);
    }

    #[test]
    fn client_overrides_apply_viewer_default_rebinds_side_mouse_numpad_and_reset() {
        let mut b = client_defaults();
        let weapons = row("weapons").unwrap();
        let zoom = row("zoom").unwrap();
        let skill1 = row("skill1").unwrap();
        let skill2 = row("skill2").unwrap();

        // Rebinding Swap Weapons to G (0x47, viewer default) and Zoom to J (0x4A, viewer default) must apply.
        b.assign(weapons, 0, Input::Key(0x47));
        b.assign(zoom, 0, Input::Key(0x4A));
        // Rebinding Skill 1 to Mouse 4 and Skill 2 to Numpad 3 must survive client_keys().
        b.assign(skill1, 0, Input::Mouse(4));
        b.assign(skill2, 0, Input::Key(0x63));

        let keys = client_keys(GameKeys::defaults(), &b);
        assert_eq!(keys.inputs(GameCommand::SwapWeapons), [Some(Input::Key(0x47)), None]);
        assert_eq!(keys.inputs(GameCommand::Zoom), [Some(Input::Key(0x4A)), None]);
        assert_eq!(keys.inputs(GameCommand::Skill(1)), [Some(Input::Mouse(4)), None]);
        assert_eq!(keys.inputs(GameCommand::Skill(2)), [Some(Input::Key(0x63)), None]);

        // Unbinding Swap Weapons clears it completely instead of falling back to W.
        b.clear(weapons, 0);
        let keys_unbound = client_keys(GameKeys::defaults(), &b);
        assert_eq!(keys_unbound.inputs(GameCommand::SwapWeapons), [None, None]);

        // Resetting to client_defaults restores W (Swap Weapons), F (Zoom), and default F1-F8 skill keys.
        let reset = client_keys(GameKeys::defaults(), &client_defaults());
        assert_eq!(reset.inputs(GameCommand::SwapWeapons), [Some(Input::Key(SWAP_KEY)), None]);
        assert_eq!(reset.inputs(GameCommand::Zoom), [Some(Input::Key(ZOOM_KEY)), None]);
        assert_eq!(reset.inputs(GameCommand::Skill(1))[0], Some(Input::Key(SKILL_KEYS[0])));
    }

    #[test]
    fn client_defaults_assign_function_skills_and_belt_with_zero_overlap() {
        let b = client_defaults();
        for n in 1..=8u8 {
            let expected = Input::Key(0x6F + u16::from(n));
            assert_eq!(b.slots[row(&format!("skill{n}")).unwrap()], [Some(expected), None], "skill{n}");
        }
        for n in 9..=16u8 {
            assert_eq!(b.slots[row(&format!("skill{n}")).unwrap()], [None, None], "skill{n}");
        }
        for c in 1..=4u8 {
            let expected = Input::Key(0x30 + u16::from(c));
            assert_eq!(b.slots[row(&format!("belt{c}")).unwrap()], [Some(expected), None], "belt{c}");
        }
        assert_eq!(b.slots[row("belt_show").unwrap()], [Some(Input::Key(BELT_SHOW_KEY)), None]);
        for (id, slots) in [("character", [k(0x41), k(0x43)]), ("automap", [k(0x09), Some(Input::Mouse(3))]), ("show_items", [k(0x12), Some(Input::Mouse(4))]), ("say7", [k(0x67), None]), ("fly_left", [None, None])] {
            assert_eq!(b.slots[row(id).unwrap()], slots, "{id}");
        }
        let mut seen = Vec::new();
        for (ci, slots) in b.slots.iter().enumerate() {
            for input in slots.iter().flatten() {
                assert!(!seen.contains(input), "duplicate default {input:?} on {}", COMMANDS[ci].id);
                seen.push(*input);
            }
        }
    }

    #[test]
    fn belt_rebind_clear_and_hidden_alias_precedence() {
        let mut b = client_defaults();
        let belt1 = row("belt1").unwrap();
        b.assign(belt1, 0, Input::Key(0x51));
        let keys = client_keys(GameKeys::defaults(), &b);
        assert_eq!(keys.command_of(Input::Key(0x51), &[GameCommand::Belt(1), GameCommand::Skill(1)]), Some(GameCommand::Belt(1)));
        assert_eq!(keys.command_of(Input::Key(0x31), &[GameCommand::Belt(1), GameCommand::Skill(1)]), None);

        // Explicit Belt 1 Controls binding overrides a hidden key-file alias on untouched Skill 1.
        let mut file_keys = GameKeys::defaults();
        file_keys.set_inputs(GameCommand::Skill(1), [Some(Input::Key(0x51)), None]);
        let merged = client_keys(file_keys, &b);
        assert_eq!(merged.inputs(GameCommand::Belt(1)), [Some(Input::Key(0x51)), None]);
        assert_eq!(merged.inputs(GameCommand::Skill(1)), [Some(Input::Key(0x70)), None]);
        assert_eq!(merged.command_of(Input::Key(0x51), &[GameCommand::Skill(1), GameCommand::Belt(1)]), Some(GameCommand::Belt(1)));

        b.clear(belt1, 0);
        let cleared = client_keys(GameKeys::defaults(), &b);
        assert_eq!(cleared.inputs(GameCommand::Belt(1)), [None, None]);
        assert_eq!(cleared.command_of(Input::Key(0x31), &[GameCommand::Belt(1)]), None);
    }

    #[test]
    fn legacy_json_skill1_on_digit1_yields_belt1_without_collision() {
        let legacy = r#"{"version":1,"bindings":{"skill1":["key:0x31",null]}}"#;
        let b = Bindings::from_text_over(legacy, client_defaults());
        assert_eq!(b.slots[row("skill1").unwrap()], [Some(Input::Key(0x31)), None]);
        assert_eq!(b.slots[row("belt1").unwrap()], [None, None]);
        let keys = client_keys(GameKeys::defaults(), &b);
        assert_eq!(keys.inputs(GameCommand::Skill(1)), [Some(Input::Key(0x31)), None]);
        assert_eq!(keys.inputs(GameCommand::Belt(1)), [None, None]);
        assert_eq!(keys.command_of(Input::Key(0x31), &[GameCommand::Belt(1), GameCommand::Skill(1)]), Some(GameCommand::Skill(1)));
    }

    #[test]
    fn hidden_key_file_alias_never_collides_with_untouched_controls_defaults() {
        let bindings = client_defaults();
        let mut from_file = GameKeys::defaults();
        from_file.set_inputs(GameCommand::Skill(1), [Some(Input::Key(0x31)), Some(Input::Key(0x71))]); // 1 and F2
        from_file.set_inputs(GameCommand::Skill(3), [Some(Input::Key(0x59)), None]); // Y (free)
        from_file.set_inputs(GameCommand::Skill(4), [Some(Input::Key(0x47)), None]); // G (Legacy Toggle's default)
        let keys = client_keys(from_file, &bindings);

        // Skill 1 must not adopt digit 1 (Belt 1 default) or F2 (Skill 2 default) as a hidden alias.
        assert_eq!(keys.inputs(GameCommand::Skill(1)), [Some(Input::Key(0x70)), None]);
        assert_eq!(keys.inputs(GameCommand::Skill(2)), [Some(Input::Key(0x71)), None]);
        assert_eq!(keys.inputs(GameCommand::Belt(1)), [Some(Input::Key(0x31)), None]);
        assert_eq!(keys.command_of(Input::Key(0x31), &[GameCommand::Belt(1), GameCommand::Skill(1)]), Some(GameCommand::Belt(1)));
        assert_eq!(keys.command_of(Input::Key(0x71), &[GameCommand::Skill(1), GameCommand::Skill(2)]), Some(GameCommand::Skill(2)));
        // A genuinely free .key file binding (Y) can still serve as Skill 3's hidden alias; G is a Controls default.
        assert_eq!(keys.inputs(GameCommand::Skill(3)), [Some(Input::Key(0x72)), Some(Input::Key(0x59))]);
        assert_eq!(keys.inputs(GameCommand::Skill(4)), [Some(Input::Key(0x73)), None]);
    }

    #[test]
    fn reset_to_defaults_restores_skills_and_belt_with_zero_overlap() {
        let mut options = Options::in_memory();
        options.set_host(super::super::support::CLIENT);
        options.begin_edit();
        options.start_capture(row("belt1").unwrap(), 0);
        options.capture_key(Input::Key(0x51));
        options.start_capture(row("skill1").unwrap(), 0);
        options.capture_key(Input::Key(0x31));
        options.apply();

        options.begin_edit();
        options.defaults(d2r_ui::options::Page::KeyBindings);
        options.apply();

        let b = options.bindings();
        let keys = client_keys(GameKeys::defaults(), b);
        for n in 1..=8u8 {
            assert_eq!(keys.inputs(GameCommand::Skill(n)), [Some(Input::Key(0x6F + u16::from(n))), None]);
        }
        for c in 1..=4u8 {
            assert_eq!(keys.inputs(GameCommand::Belt(c)), [Some(Input::Key(0x30 + u16::from(c))), None]);
        }
        assert_eq!(keys.inputs(GameCommand::BeltShow), [Some(Input::Key(BELT_SHOW_KEY)), None]);
        let mut seen = Vec::new();
        for slots in &b.slots {
            for input in slots.iter().flatten() {
                assert!(!seen.contains(input), "duplicate after reset: {input:?}");
                seen.push(*input);
            }
        }
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;
    use d2r_ui::options::store::{MemBackend, Shared, Store};
    use d2r_ui::options::Options;
    use serde_json::{json, Value};

    fn id_row(id: &str) -> usize {
        row(id).unwrap_or_else(|| panic!("no Controls row {id}"))
    }

    /// The default keys of every command the client dispatches, written out apart from [`CLIENT_KEYS`].
    const EXPECTED: &[(&str, [Option<Input>; 2])] = &[
        ("skill1", [k(0x70), None]),
        ("skill2", [k(0x71), None]),
        ("skill3", [k(0x72), None]),
        ("skill4", [k(0x73), None]),
        ("skill5", [k(0x74), None]),
        ("skill6", [k(0x75), None]),
        ("skill7", [k(0x76), None]),
        ("skill8", [k(0x77), None]),
        ("skill_prev", [Some(Input::WheelUp), None]),
        ("skill_next", [Some(Input::WheelDown), None]),
        ("belt_show", [k(0xC0), None]),
        ("belt1", [k(0x31), None]),
        ("belt2", [k(0x32), None]),
        ("belt3", [k(0x33), None]),
        ("belt4", [k(0x34), None]),
        ("zoom", [k(0x46), None]),
        ("weapons", [k(0x57), None]),
        ("party", [k(0x50), None]),
        ("hireling", [k(0x4F), None]),
        ("character", [k(0x41), k(0x43)]),
        ("inventory", [k(0x49), k(0x42)]),
        ("message_log", [k(0x4D), None]),
        ("quest_log", [k(0x51), None]),
        ("skill_tree", [k(0x54), None]),
        ("skill_pick", [k(0x53), None]),
        ("automap", [k(0x09), Some(Input::Mouse(3))]),
        ("minimap", [k(0x56), None]),
        ("chat", [k(0x0D), None]),
        ("clear_screen", [k(0x20), None]),
        ("toggle_renderer", [k(0x47), None]),
        ("run", [k(0x11), None]),
        ("run_lock", [k(0x52), None]),
        ("stand_still", [k(0x10), None]),
        ("force_move", [k(0x45), None]),
        ("fly_forward", [None, None]),
        ("fly_right", [None, None]),
        ("fly_back", [None, None]),
        ("fly_left", [None, None]),
        ("show_items", [k(0x12), Some(Input::Mouse(4))]),
        ("show_items_unfiltered", [k(0xDC), None]),
        ("say0", [k(0x60), None]),
        ("say1", [k(0x61), None]),
        ("say2", [k(0x62), None]),
        ("say3", [k(0x63), None]),
        ("say4", [k(0x64), None]),
        ("say5", [k(0x65), None]),
        ("say6", [k(0x66), None]),
        ("say7", [k(0x67), None]),
    ];

    /// Every row that existed before the client listed each game command it carries out, at the released defaults.
    const R0: &[(&str, [Option<Input>; 2])] = &[
        ("skill1", [k(0x70), None]),
        ("skill2", [k(0x71), None]),
        ("skill3", [k(0x72), None]),
        ("skill4", [k(0x73), None]),
        ("skill5", [k(0x74), None]),
        ("skill6", [k(0x75), None]),
        ("skill7", [k(0x76), None]),
        ("skill8", [k(0x77), None]),
        ("skill9", [None, None]),
        ("skill10", [None, None]),
        ("skill11", [None, None]),
        ("skill12", [None, None]),
        ("skill13", [None, None]),
        ("skill14", [None, None]),
        ("skill15", [None, None]),
        ("skill16", [None, None]),
        ("skill_prev", [k(0x26), Some(Input::WheelUp)]),
        ("skill_next", [k(0x28), Some(Input::WheelDown)]),
        ("avatar", [k(0x56), None]),
        ("weapons", [k(0x57), None]),
        ("automap", [k(0x4D), None]),
        ("automap_layout", [Some(Input::ShiftKey(0x4D)), None]),
        ("hud", [k(0x48), None]),
        ("terror", [k(0x54), None]),
        ("record", [k(0x4B), None]),
        ("nr", [k(0x4E), None]),
        ("nr_preset", [None, None]),
        ("nr_preset_prev", [Some(Input::ShiftKey(0x50)), None]),
        ("nr_style", [k(0x4C), None]),
        ("nr_style_prev", [Some(Input::ShiftKey(0x4C)), None]),
        ("zoom_in", [k(0x21), k(0x5A)]),
        ("zoom_out", [k(0x22), k(0x58)]),
        ("view", [k(0x24), None]),
        ("zoom", [k(0x46), None]),
        ("fly", [k(0x09), None]),
        ("fly_toggle", [None, None]),
        ("fly_forward", [None, None]),
        ("fly_back", [k(0x53), None]),
        ("fly_left", [k(0x41), None]),
        ("fly_right", [k(0x44), None]),
        ("fly_up", [k(0x20), k(0x45)]),
        ("fly_down", [k(0x11), k(0x51)]),
        ("fly_fast", [k(0x10), None]),
        ("fly_faster", [k(0xBB), k(0x6B)]),
        ("fly_slower", [k(0xBD), k(0x6D)]),
        ("camera_reset", [k(0x52), None]),
        ("spawn_mode", [k(0x43), None]),
        ("spawn_density", [k(0x42), None]),
        ("reset", [k(0x08), None]),
        ("party", [k(0x50), None]),
        ("hireling", [k(0x4F), None]),
        ("loot_filter", [None, None]),
        ("show_items_unfiltered", [None, None]),
        ("belt_show", [k(0xC0), None]),
        ("belt1", [k(0x31), None]),
        ("belt2", [k(0x32), None]),
        ("belt3", [k(0x33), None]),
        ("belt4", [k(0x34), None]),
    ];

    /// The game commands whose rows the client's Controls list now owns (rebound and unbound in `keybindings-client.json`).
    const NEW_ROWS: &[&str] = &[
        "character", "inventory", "quest_log", "skill_tree", "skill_pick", "clear_screen", "message_log", "show_items", "force_move",
        "run", "run_lock", "stand_still", "toggle_renderer", "automap", "chat", "minimap", "say0", "say1", "say2", "say3", "say4",
        "say5", "say6", "say7",
    ];

    /// Move Up / Right / Down / Left: unbound by default, the client reads them (key file ids 63-66).
    const MOVE_ROWS: &[&str] = &["fly_forward", "fly_right", "fly_back", "fly_left"];

    fn with(id: &str, slots: [Option<Input>; 2]) -> Bindings {
        let mut b = client_defaults();
        b.slots[id_row(id)] = slots;
        b
    }

    fn client_options(doc: Option<&str>) -> (Options, Shared) {
        let mut backend = MemBackend::default();
        if let Some(text) = doc {
            backend.docs.insert(DOC.into(), text.into());
        }
        let shared: Shared = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(backend), |_| None)));
        let mut options = Options::new(shared.clone());
        options.set_host(super::super::support::CLIENT);
        (options, shared)
    }

    fn written(shared: &Shared) -> Value {
        let text = shared.write().unwrap().held_doc(DOC).unwrap().expect("the Controls document");
        serde_json::from_str(&text).unwrap()
    }

    fn written_rows(shared: &Shared) -> Vec<String> {
        let mut rows: Vec<String> = written(shared)["bindings"].as_object().unwrap().keys().cloned().collect();
        rows.sort();
        rows
    }

    #[test]
    fn client_defaults_cover_every_dispatched_command_without_duplicates() {
        let b = client_defaults();
        assert_eq!(CLIENT_KEYS, EXPECTED);
        for (id, slots) in EXPECTED {
            assert_eq!(b.slots[id_row(id)], *slots, "{id}");
        }
        for c in COMMANDS.iter().filter(|c| c.game_name.is_some()) {
            let listed = EXPECTED.iter().any(|(id, _)| *id == c.id);
            let skill_9_16 = c.id.strip_prefix("skill").and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| n >= 9);
            assert!(listed || skill_9_16 || c.id == "loot_filter", "{} has a game name and no client default", c.id);
        }
        for id in ["loot_filter", "skill9", "skill16"] {
            assert_eq!(b.slots[id_row(id)], [None, None], "{id}");
        }
        let mut seen: Vec<(Input, &str)> = Vec::new();
        for (ci, slots) in b.slots.iter().enumerate() {
            for input in slots.iter().flatten() {
                if let Some((_, other)) = seen.iter().find(|(i, _)| i == input) {
                    panic!("{input:?} is on {} and on {other}", COMMANDS[ci].id);
                }
                seen.push((*input, COMMANDS[ci].id));
            }
        }
        // viewer-only rows that collided with a client command give the key up (Move rows stay unbound on purpose)
        for id in ["fly_toggle", "avatar", "terror", "fly", "fly_up", "fly_down", "fly_fast", "camera_reset", "spawn_mode", "spawn_density", "nr_preset"] {
            assert_eq!(b.slots[id_row(id)], [None, None], "{id}");
        }
        // viewer-only rows without a collision keep their keys
        for (id, slots) in [
            ("nr", [k(0x4E), None]),
            ("nr_preset_prev", [Some(Input::ShiftKey(0x50)), None]),
            ("nr_style", [k(0x4C), None]),
            ("nr_style_prev", [Some(Input::ShiftKey(0x4C)), None]),
            ("zoom_in", [k(0x21), k(0x5A)]),
            ("zoom_out", [k(0x22), k(0x58)]),
            ("view", [k(0x24), None]),
            ("fly_faster", [k(0xBB), k(0x6B)]),
            ("fly_slower", [k(0xBD), k(0x6D)]),
            ("reset", [k(0x08), None]),
            ("hud", [k(0x48), None]),
            ("record", [k(0x4B), None]),
            ("automap_layout", [Some(Input::ShiftKey(0x4D)), None]),
        ] {
            assert_eq!(b.slots[id_row(id)], slots, "{id}");
        }
        for (a, c) in CLIENT_KEYS.iter().enumerate() {
            assert!(CLIENT_KEYS[a + 1..].iter().all(|(id, _)| *id != c.0), "{} twice in CLIENT_KEYS", c.0);
        }
    }

    #[test]
    fn client_defaults_r0_is_frozen() {
        let r0 = client_defaults_r0();
        assert_eq!(R0.len(), id_row("character"), "R0 lists every row before the game commands were added");
        assert_eq!(r0.slots.len(), COMMANDS.len());
        for (id, slots) in R0 {
            assert_eq!(r0.slots[id_row(id)], *slots, "{id}");
        }
        for ci in R0.len()..COMMANDS.len() {
            assert_eq!(r0.slots[ci], [None, None], "{}", COMMANDS[ci].id);
        }
        assert_eq!(previous_defaults(0), Some(r0));
        assert_eq!(previous_defaults(DEFAULTS_REVISION), None);
        assert_eq!(DEFAULTS_REVISION, 1);
    }

    #[test]
    fn untouched_rows_dispatch_what_the_list_shows() {
        let defaults = client_defaults();
        let keys = client_keys(GameKeys::defaults(), &defaults);
        let mut targeted = 0;
        for (ci, c) in COMMANDS.iter().enumerate() {
            match target_id(ci) {
                Some(id) => {
                    targeted += 1;
                    assert_eq!(keys.by_id(id), defaults.slots[ci], "{} (key file id {id})", c.id);
                }
                None => assert!(c.game_name.is_none() || ["loot_filter", "show_items_unfiltered", "chat", "minimap", "toggle_renderer"].contains(&c.id), "{}", c.id),
            }
        }
        assert_eq!(targeted, 52);
        for (id, target) in [("character", 0), ("inventory", 1), ("message_log", 3), ("automap", 7), ("fly_left", 66), ("say7", 55), ("show_items", 37), ("zoom", 57)] {
            assert_eq!(target_id_of(id), Some(target), "{id}");
        }
        for id in ["hud", "chat", "minimap", "toggle_renderer", "loot_filter", "show_items_unfiltered", "no_such_row"] {
            assert_eq!(target_id_of(id), None, "{id}");
        }
    }

    #[test]
    fn explicit_rows_win_over_untouched_defaults_and_key_file_aliases() {
        let b = with("hud", [k(0x49), None]);
        let keys = client_keys(GameKeys::defaults(), &b);
        assert_eq!(keys.by_id(1), [None, k(0x42)], "HUD on I: Inventory keeps B only");
        assert!(!keys.uses_input(Input::Key(0x49)));
        assert!(super::super::hud::is_hud_key(&b, Input::Key(0x49)), "I reaches the HUD row");

        let mut moved = client_defaults();
        moved.assign(id_row("hud"), 0, Input::Key(0x49));
        assert_eq!(client_keys(GameKeys::defaults(), &moved).by_id(1), [None, k(0x42)]);

        for id in ["minimap", "chat", "toggle_renderer", "loot_filter"] {
            let keys = client_keys(GameKeys::defaults(), &with(id, [k(0x49), None]));
            assert_eq!(keys.by_id(1), [None, k(0x42)], "{id} on I");
        }

        let keys = client_keys(GameKeys::defaults(), &with("skill1", [k(0x11), None]));
        assert_eq!(keys.inputs(GameCommand::Skill(1)), [k(0x11), None]);
        assert_eq!(keys.by_id(34), [None, None], "Skill 1 on Ctrl: Run yields it");
        assert_eq!(keys.by_id(35), [k(0x52), None], "the other movement commands keep theirs");

        for (id, key_id) in [("run", 34), ("run_lock", 35), ("stand_still", 36), ("force_move", 59), ("message_log", 3), ("say3", 30), ("show_items", 37), ("character", 0)] {
            let keys = client_keys(GameKeys::defaults(), &with(id, [None, None]));
            assert_eq!(keys.by_id(key_id), [None, None], "{id} unbound stays unbound");
        }

        let keys = client_keys(GameKeys::defaults(), &with("show_items", [k(0x51), Some(Input::Mouse(4))]));
        assert_eq!(keys.by_id(37), [k(0x51), Some(Input::Mouse(4))]);
        assert_eq!(keys.by_id(4), [None, None], "Show Items on Q: Quest Log loses Q");

        let mut file = GameKeys::defaults();
        file.set_by_id(0, [k(0x48), k(0x43)]);
        let keys = client_keys(file, &with("hud", [None, k(0x48)]));
        assert_eq!(keys.by_id(0), [None, k(0x43)], "a key file alias yields to an explicit HUD key");
        assert!(keys.notes.iter().any(|n| n.contains("gave")), "{:?}", keys.notes);

        let keys = client_keys(GameKeys::defaults(), &with("skill1", [Some(Input::CtrlKey(0x31)), None]));
        assert_eq!(keys.inputs(GameCommand::Skill(1)), [Some(Input::CtrlKey(0x31)), None]);
        assert_eq!(keys.inputs(GameCommand::Belt(1)), [k(0x31), None], "a chord leaves the plain key on Belt 1");

        let b = with("show_items_unfiltered", [None, None]);
        assert_eq!(loot_action(&client_keys(GameKeys::defaults(), &b), &b, Input::Key(0xdc)), None);
    }

    #[test]
    fn upgrade_from_1_0_16_document() {
        let mut rows = serde_json::Map::new();
        for (id, slots) in R0 {
            rows.insert((*id).into(), json!([slots[0].map(|i| i.token()), slots[1].map(|i| i.token())]));
        }
        rows.insert("skill1".into(), json!(["key:0x51", null]));
        rows.insert("fly_down".into(), json!(["key:0x11", null])); // auto-displaced when the user bound Q in rev 0
        rows.insert("weapons".into(), json!([null, null]));
        let doc = json!({ "ui": "key bindings (Key 1, Key 2) of the d2rvs viewer", "version": 1, "bindings": rows }).to_string();

        let (mut options, shared) = client_options(Some(&doc));
        let b = options.bindings().clone();
        let defaults = client_defaults();
        let changed = [id_row("skill1"), id_row("weapons"), id_row("quest_log")];
        for (ci, slots) in b.slots.iter().enumerate() {
            if !changed.contains(&ci) {
                assert_eq!(slots, &defaults.slots[ci], "{}", COMMANDS[ci].id);
            }
        }
        assert_eq!(b.slots[id_row("skill1")], [k(0x51), None]);
        assert_eq!(b.slots[id_row("weapons")], [None, None]);
        assert_eq!(b.slots[id_row("quest_log")], [None, None], "Q went to the user's Skill 1");
        assert_eq!(b.slots[id_row("skill9")], [None, None]);
        for id in ["fly_left", "fly_back", "fly_right", "fly_forward"] {
            assert_eq!(b.slots[id_row(id)], [None, None], "{id}");
        }

        let keys = client_keys(GameKeys::defaults(), &b);
        assert_eq!(keys.by_id(0), [k(0x41), k(0x43)], "Character keeps A and C");
        assert_eq!(keys.by_id(13), [k(0x53), None], "Skill Pick keeps S");
        assert_eq!(keys.by_id(3), [k(0x4D), None], "Message Log keeps M");
        assert_eq!(keys.by_id(7), [k(0x09), Some(Input::Mouse(3))], "AutoMap keeps Tab and Mouse 3");
        assert_eq!(keys.by_id(4), [None, None]);
        assert_eq!(keys.by_id(44), [None, None], "Swap Weapons stays unbound");
        assert_eq!(keys.inputs(GameCommand::Skill(1)), [k(0x51), None]);
        assert_eq!(keys.inputs(GameCommand::Skill(2)), [k(0x71), None]);
        assert_eq!(keys.by_id(39), [Some(Input::WheelUp), None]);

        options.apply();
        let v = written(&shared);
        assert_eq!(v["defaults_revision"], json!(DEFAULTS_REVISION));
        assert_eq!(written_rows(&shared), ["quest_log", "skill1", "weapons"], "the document is sparse now");
        assert_eq!(v["bindings"]["weapons"], json!([null, null]));
        options.reload();
        assert_eq!(options.bindings(), &b);
        let mut restart = Options::new(shared.clone());
        restart.set_host(super::super::support::CLIENT);
        assert_eq!(restart.bindings(), &b);
    }

    #[test]
    fn rebinding_and_unbinding_the_game_commands_persist_in_the_client_document() {
        let f9 = Input::Key(0x78);
        let defaults = client_defaults();
        for &id in NEW_ROWS.iter().chain(MOVE_ROWS) {
            let ci = id_row(id);
            let (mut options, shared) = client_options(None);
            options.begin_edit();
            options.start_capture(ci, 0);
            options.capture_key(f9);
            options.apply();
            options.reload();
            let saved = options.bindings().clone();
            assert_eq!(saved.get(ci, 0), Some(f9), "{id}");
            assert_eq!(saved.get(ci, 1), defaults.slots[ci][1], "{id}: Key 2 stays");
            assert_eq!(written_rows(&shared), [id], "{id}: only the changed row is written");
            let keys = client_keys(GameKeys::defaults(), &saved);
            if let Some(key_id) = target_id(ci) {
                assert_eq!(keys.by_id(key_id), saved.slots[ci], "{id}");
            }
            for old in defaults.slots[ci][..1].iter().flatten() {
                assert!(!super::super::menu::command_key(&saved, id, *old), "{id}: the old key no longer fires it");
            }
            let mut restart = Options::new(shared.clone());
            restart.set_host(super::super::support::CLIENT);
            assert_eq!(restart.bindings(), &saved, "{id}: a restart reads the same bindings");
        }
        for &id in NEW_ROWS {
            let ci = id_row(id);
            let (mut options, shared) = client_options(None);
            options.begin_edit();
            options.edit.clear(ci, 0);
            options.edit.clear(ci, 1);
            options.apply();
            options.reload();
            let saved = options.bindings().clone();
            assert!(saved.unbound(ci), "{id}");
            assert_eq!(written_rows(&shared), [id], "{id}");
            assert_eq!(written(&shared)["bindings"][id], json!([null, null]), "{id}: an unbind is stored as null");
            let keys = client_keys(GameKeys::defaults(), &saved);
            if let Some(key_id) = target_id(ci) {
                assert_eq!(keys.by_id(key_id), [None, None], "{id}: no fallback to the default key");
            }
            for old in defaults.slots[ci].iter().flatten() {
                assert!(!super::super::menu::command_key(&saved, id, *old), "{id}");
            }
            let mut restart = Options::new(shared.clone());
            restart.set_host(super::super::support::CLIENT);
            assert_eq!(restart.bindings(), &saved, "{id}: a restart keeps the unbind");
        }
    }

    #[test]
    fn keys_without_a_row_are_known_to_the_controls_page() {
        /// The key file is one for the process. A failure must not leave this test's.
        struct Restore(Option<GameKeys>);
        impl Drop for Restore {
            fn drop(&mut self) {
                *KEY_FILE.write().unwrap_or_else(|e| e.into_inner()) = self.0.take();
            }
        }
        let _restore = Restore(KEY_FILE.write().unwrap().take());
        let name = |vk| hidden_inputs(&client_defaults()).into_iter().find(|h| h.0 == Input::Key(vk)).map(|h| h.1);
        assert_eq!(name(0x70).as_deref(), Some("CfgSkill1"), "F1 is the second key of Skill 1");
        assert_eq!(name(0x0D).as_deref(), Some("CfgChat"));
        assert_eq!(name(0x52).as_deref(), Some("CfgRunLock"));
        assert_eq!(name(0x12).as_deref(), Some("CfgShowItems"));
        // A measured key file has a spoken message on F10 and the message log on M.
        let mut file = GameKeys::default();
        file.set_by_id(9, [Some(Input::Key(0x79)), None]);
        file.set_by_id(3, [Some(Input::Key(0x4D)), None]);
        keep_key_file(&file);
        assert_eq!(name(0x4D).as_deref(), Some("CfgMessageLog"));
        assert_eq!(name(0x79), None, "the client does nothing with spoken messages");
    }
}
