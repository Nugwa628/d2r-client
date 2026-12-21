//! The client's skill keys and the Display Active Skill Bindings row.
//!
//! **Keys**. [`client_keys`] applies the client defaults after `window::load_keys` loads the game's bindings.
//! Skills 1–8 default to F1–F8, Belt 1–4 default to 1–4, and Show Belt defaults to `` ` ``.
//! 1. The client's Controls page has its own document `keybindings-client.json` (settings folder, beside the viewer's
//!    `keybindings.json`) with the client's defaults ([`client_defaults`], `options::HostKeys`): the viewer keeps its
//!    digit skill keys, the client uses F1–F8 for skills and 1–4 / `` ` `` for belt; both stay editable on their own Controls page.
//! 2. The client defaults assign F1–F8 ([`SKILL_KEYS`]) to Skills 1–8, 1–4 ([`BELT_KEYS`]) to Belt 1–4, `` ` `` ([`BELT_SHOW_KEY`])
//!    to Show Belt, F ([`ZOOM_KEY`]) to Zoom, W ([`SWAP_KEY`]) to Swap Weapons, and P / O ([`HOST_SCREEN_KEYS`]) to Party / Mercenary,
//!    clearing any colliding viewer-only defaults so no key appears twice.
//! 3. A Controls row the user changed against the client's defaults replaces the game command's keys directly
//!    ([`apply_client_overrides`]), including when rebinding to a key that happened to be the viewer's default.
//! 4. Untouched Skill 1–8 rows use F1–F8 as Key 1 and keep any distinct `.key` file binding as Key 2 unless claimed by an
//!    explicit Controls override. Skill 9–16 keep the key file's keys.
//! 5. Untouched Belt 1–4 rows yield any key claimed by a skill override; explicit Controls belt overrides are never stripped.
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
use d2r_ui::bindings::game_keys::{GameCommand, GameKeys};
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
    } else if input == Input::Key(0xdc) && bindings.unbound(show)
        && !bindings.slots.iter().any(|pair| pair.contains(&Some(input)))
    {
        // Backslash is only a fallback when Show Items (Unfiltered) is unbound.
        LootAction::ShowUnfiltered
    } else {
        return None;
    };
    (!keys.uses_input(input)).then_some(action)
}

/// The client's Controls defaults (module note, step 2).
/// Default screen bindings and key file ids for [`d2r_ui::bindings::HOST_ROWS`].
/// Party uses P (id 2) and Mercenary uses O (id 54).
pub const HOST_SCREEN_KEYS: [(&str, u16); 2] = [("party", 0x50), ("hireling", 0x4F)];
const HOST_SCREEN_IDS: [(&str, u32); 2] = [("party", 2), ("hireling", 54)];

pub fn client_defaults() -> Bindings {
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

struct ClientOverrides {
    skills: Vec<u8>,
    belts: Vec<u8>,
}

fn apply_client_overrides_detailed(keys: &mut GameKeys, bindings: &Bindings) -> ClientOverrides {
    let d = client_defaults();
    let mut out = ClientOverrides {
        skills: Vec::new(),
        belts: Vec::new(),
    };
    for (ci, slots) in bindings.slots.iter().enumerate() {
        if d.slots.get(ci) == Some(slots) {
            continue;
        }
        let id = COMMANDS[ci].id;
        let skill = id.strip_prefix("skill").and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=16).contains(n));
        if let Some(n) = skill {
            keys.set_inputs(GameCommand::Skill(n), *slots);
            keys.notes.push(format!("override: Skill {n} from the client's Controls tab"));
            out.skills.push(n);
        } else if let Some((_, key_id)) = HOST_SCREEN_IDS.iter().find(|(row_id, _)| *row_id == id) {
            keys.set_by_id(*key_id, *slots);
            keys.notes.push(format!("override: {id} from the client's Controls tab"));
        } else if let Some(game_name) = COMMANDS[ci].game_name {
            if let Some(cmd) = GameCommand::all().into_iter().find(|c| c.game_name() == game_name) {
                keys.set_inputs(cmd, *slots);
                keys.notes.push(format!("override: {game_name} from the client's Controls tab"));
                if let GameCommand::Belt(c) = cmd {
                    out.belts.push(c);
                }
            }
        }
    }
    out
}

/// Step 3 (module note): any Controls row that differs from the client's defaults replaces that game command's
/// keys directly — including when a user rebinds a client row to what happened to be the viewer's default (for
/// example Skill 1 on digit `1`, Swap Weapons on `G`, or Zoom on `J`). Returns the changed skill numbers.
pub fn apply_client_overrides(keys: &mut GameKeys, bindings: &Bindings) -> Vec<u8> {
    apply_client_overrides_detailed(keys, bindings).skills
}

/// The game's keys with the client's skill and belt key rules (module note). Notes go to `keys.notes`.
pub fn client_keys(mut keys: GameKeys, bindings: &Bindings) -> GameKeys {
    if !super::switch_on(ENV) {
        keys.notes.push(format!("skill keys: the key file alone ({ENV}=0)"));
        return keys;
    }
    let file: Vec<_> = (1..=8u8).map(|n| keys.inputs(GameCommand::Skill(n))).collect();
    let overrides = apply_client_overrides_detailed(&mut keys, bindings);
    let assigned_inputs: Vec<Input> = bindings.slots.iter().flatten().flatten().copied().collect();
    for n in 1..=8u8 {
        if overrides.skills.contains(&n) {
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
        if overrides.belts.contains(&c) {
            continue;
        }
        let belt = keys.inputs(GameCommand::Belt(c));
        let kept = belt.map(|i| i.filter(|i| !skill.contains(i)));
        if kept != belt {
            keys.set_inputs(GameCommand::Belt(c), kept);
            keys.notes.push(format!("skill keys: Belt {c} gave {:?} to a skill key", belt.iter().flatten().filter(|i| skill.contains(i)).collect::<Vec<_>>()));
        }
    }
    keys.notes.push("skill keys: Skill 1-8 on the client's Controls rows (F1-F8 by default), Belt 1-4 (1-4) and Show Belt (`)".into());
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
        assert_eq!(loot_action(&keys, saved, Input::Key(0xdc)), Some(LootAction::ShowUnfiltered));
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
    fn loot_rows_do_not_claim_older_documents_backslash() {
        let base = client_defaults();
        let b = Bindings::from_text_over(r#"{"bindings":{"record":["key:0xdc",null]}}"#, base);
        assert_eq!(b.get(row("record").unwrap(), 0), Some(Input::Key(0xdc)));
        assert!(b.unbound(row("loot_filter").unwrap()));
        assert!(b.unbound(row("show_items_unfiltered").unwrap()));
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
        from_file.set_inputs(GameCommand::Skill(3), [Some(Input::Key(0x47)), None]); // G (free)
        let keys = client_keys(from_file, &bindings);

        // Skill 1 must not adopt digit 1 (Belt 1 default) or F2 (Skill 2 default) as a hidden alias.
        assert_eq!(keys.inputs(GameCommand::Skill(1)), [Some(Input::Key(0x70)), None]);
        assert_eq!(keys.inputs(GameCommand::Skill(2)), [Some(Input::Key(0x71)), None]);
        assert_eq!(keys.inputs(GameCommand::Belt(1)), [Some(Input::Key(0x31)), None]);
        assert_eq!(keys.command_of(Input::Key(0x31), &[GameCommand::Belt(1), GameCommand::Skill(1)]), Some(GameCommand::Belt(1)));
        assert_eq!(keys.command_of(Input::Key(0x71), &[GameCommand::Skill(1), GameCommand::Skill(2)]), Some(GameCommand::Skill(2)));
        // A genuinely free .key file binding (G) can still serve as Skill 3's hidden alias.
        assert_eq!(keys.inputs(GameCommand::Skill(3)), [Some(Input::Key(0x72)), Some(Input::Key(0x47))]);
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
