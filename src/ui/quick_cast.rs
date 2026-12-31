//! The Gameplay page's "Quick Cast Skills" row (`gameplay.quick_cast`) for the connected client.
//!
//! Sources (PUBLIC DOCUMENTATION / COMMUNITY REPORTS, as in the viewer's `quickcast`; D2R parity of the rule is a
//! HYPOTHESIS until checked in game):
//! - Blizzard patch 2.3 notes, Wowhead "Diablo II: Resurrected Quick Cast and Active Skill Bindings explained": with
//!   Quick Cast on, a skill hotkey casts that skill at once toward the cursor without changing the mouse skills.
//! - Blizzard D2R forum reports (threads 77532, 76867): the client puts the hotkey's skill into the mouse slot of the
//!   key's hand while the key is held and swaps the previous skill back after release.
//!
//! Client rule (the server owns the selection, so every step waits for its confirmation):
//! 1. A Skill n key whose guarded select (`window::skill_key`: an assigned, selectable server slot) is a hand select
//!    records a hold: the key, the slot's hand / skill / owner, and the hand's confirmed skill before it (the
//!    restore). The select goes out unless the hand already holds that skill.
//! 2. Every frame ([`QuickCast::frame`]): once the hand's confirmed skill is the slot's, ONE press of that hand at the
//!    cursor goes into the window's ordinary cast path (`casts::press_cast`: the target, the stand variant and
//!    the busy guard decide). While the key stays down, the press's hand counts as held (the held cast).
//! 3. Key up after the press, or the gate closing (a panel, the picker, the menu or a text box takes the input):
//!    the restore select goes out when the hand's confirmed skill differs from it. A second skill key while one is
//!    held keeps the first restore (viewer rule).
//! 4. A select the server does not confirm within [`CONFIRM_TIMEOUT`] casts nothing; the restore still follows
//!    (AUTHORED timeout).
//!
//! Quick Cast is off by default. The installed settings file has no entry for it, so the client uses the
//! `false` default in `d2r_options::gameplay`. With the row off or `D2R_CLIENT_QUICK_CAST=0`, a hotkey
//! selects the skill for the hand stored in the server slot. [`on_key`] passes the guarded select (0x3C)
//! through without starting a hold, so [`QuickCast::frame`] adds no press. The corresponding mouse button
//! casts the selected skill.
//!
//! The installed tooltip `OptionsMenuQuickCastTooltip`: "Enable
//! this to make pressing a bound Skill hotkey instantly cast the Skill in the direction or location of your mouse
//! cursor."
//!
//! With Quick Cast on, the hotkey casts as described above. The hand shows the selected skill until the server
//! confirms the restore, since the server can only cast the hand's selected skill. Display Active Skill Bindings
//! independently controls the skill bar ([`super::skill_keys::binds_shown`]).
use std::time::{Duration, Instant};

use crate::presentation::{Action, SkillSide, Snapshot};

/// The off switch (module note).
pub const ENV: &str = "D2R_CLIENT_QUICK_CAST";

/// How long a quick cast waits for the server to confirm its select (AUTHORED).
pub const CONFIRM_TIMEOUT: Duration = Duration::from_millis(1000);

/// A hand's skill as the server confirmed it: (skill, owner item).
pub type HandSkill = (Option<u16>, Option<u32>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hold {
    vk: u16,
    side: SkillSide,
    skill: u16,
    source: Option<u32>,
    /// the hand's confirmed skill before the first quick cast
    restore: HandSkill,
    /// the press went out
    cast: bool,
    /// the key is still down
    down: bool,
    since: Instant,
}

/// The window's quick cast state.
#[derive(Debug, Default)]
pub struct QuickCast {
    hold: Option<Hold>,
    /// Deferred restore for the opposite hand when switching quick-cast hands mid-hold.
    pending_restore: Option<Select>,
}

/// A hand select the window turns into [`Action::SelectSkill`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Select {
    pub side: SkillSide,
    pub skill: u16,
    pub source: Option<u32>,
}

/// What one frame adds to the window's cast path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// one press of this hand at the cursor
    pub press: Option<SkillSide>,
    pub held_left: bool,
    pub held_right: bool,
    /// the select back to the hand's earlier skill
    pub restore: Option<Select>,
}

/// Quick-cast polish — separate fast-tap `press` and `restore` across consecutive frames and
/// include chat/picker/options focus gates so quick-cast never races a same-frame cast+restore or stays held over chat.
/// `D2R_QUICK_CAST_POLISH=0` restores the previous behaviour.
pub fn polish_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_QUICK_CAST_POLISH").map_or(true, |v| v.trim() != "0"))
}

impl QuickCast {
    /// A Skill key's guarded select with Quick Cast on (module rule 1). Returns the select to send, None when the hand
    /// already holds the skill. Ignores OS `WM_KEYDOWN` auto-repeat while the same key is already held so holding a
    /// Quick Cast skill (e.g. Ice Blast 45) never floods `Action::PointerCast` or cast sounds.
    pub fn press(&mut self, vk: u16, want: Select, hand_now: HandSkill, now: Instant) -> Option<Select> {
        if self.hold.is_some_and(|h| {
            h.down && h.vk == vk && h.side == want.side && h.skill == want.skill && h.source == want.source
        }) {
            return None;
        }
        let restore = match self.hold {
            Some(h) if h.side == want.side => h.restore,
            Some(h) => {
                let prev_pending = self.pending_restore.take();
                if let Some(skill) = h.restore.0 {
                    self.pending_restore = Some(Select { side: h.side, skill, source: h.restore.1 });
                }
                match prev_pending {
                    Some(p) if p.side == want.side => (Some(p.skill), p.source),
                    _ => hand_now,
                }
            }
            None => match self.pending_restore.take() {
                Some(p) if p.side == want.side => (Some(p.skill), p.source),
                other => {
                    self.pending_restore = other;
                    hand_now
                }
            },
        };
        self.hold = Some(Hold { vk, side: want.side, skill: want.skill, source: want.source, restore, cast: false, down: true, since: now });
        (hand_now != (Some(want.skill), want.source)).then_some(want)
    }

    /// Every key event (press and release).
    pub fn key(&mut self, vk: u16, pressed: bool) {
        if let Some(h) = self.hold.as_mut().filter(|h| h.vk == vk && !pressed) {
            h.down = false;
        }
    }

    /// Force-release any active Quick-Cast hold (focus loss, occlusion, or modal open)
    /// so continuous casting stops immediately on the next frame and restores the previous bound skill.
    pub fn release_all(&mut self) {
        if let Some(h) = self.hold.as_mut() {
            h.down = false;
        }
    }

    /// True when an interactive panel or modal blocks starting or continuing Quick-Cast.
    #[allow(clippy::too_many_arguments)]
    pub fn modal_blocked(
        vendor: bool,
        stash: bool,
        cube: bool,
        trade: bool,
        waypoint: bool,
        npc_menu: bool,
        gold: bool,
        hire: bool,
        chat_open: bool,
        chat_keys: bool,
        overlay_open: bool,
        picker_open: bool,
    ) -> bool {
        if !polish_on() {
            return false;
        }
        vendor
            || stash
            || cube
            || trade
            || waypoint
            || npc_menu
            || gold
            || hire
            || chat_open
            || chat_keys
            || overlay_open
            || picker_open
    }

    /// The window uses the held key to stop casting if it loses focus or misses a key release.
    pub fn held_key(&self) -> Option<u16> {
        self.hold.filter(|h| h.down).map(|h| h.vk)
    }

    /// Whether a quick cast is under way (tests, trace).
    pub fn active(&self) -> bool {
        self.hold.is_some() || self.pending_restore.is_some()
    }

    /// This frame's part (module rules 2-4). `hand` = the confirmed skill of a hand; `gate` = the cast path may take
    /// input now.
    pub fn frame(&mut self, hand: impl Fn(SkillSide) -> HandSkill, gate: bool, now: Instant) -> Frame {
        let mut out = Frame::default();
        let Some(h) = self.hold.as_mut() else {
            if let Some(p) = self.pending_restore.take()
                && hand(p.side) != (Some(p.skill), p.source)
            {
                out.restore = Some(p);
            }
            return out;
        };
        let confirmed = hand(h.side) == (Some(h.skill), h.source);
        let just_cast = gate && !h.cast && confirmed;
        if just_cast {
            h.cast = true;
            out.press = Some(h.side);
        }
        let timed_out = !h.cast && now.duration_since(h.since) >= CONFIRM_TIMEOUT;
        let done = !gate || timed_out || (h.cast && !h.down && (!polish_on() || !just_cast));
        if !done {
            if h.cast && h.down {
                match h.side {
                    SkillSide::Left => out.held_left = true,
                    SkillSide::Right => out.held_right = true,
                }
            }
            if let Some(p) = self.pending_restore.take()
                && hand(p.side) != (Some(p.skill), p.source)
            {
                out.restore = Some(p);
            }
            return out;
        }
        let h = self.hold.take().expect("hold");
        if let (Some(skill), true) = (h.restore.0, hand(h.side) != h.restore) {
            out.restore = Some(Select { side: h.side, skill, source: h.restore.1 });
        } else if let Some(p) = self.pending_restore.take()
            && hand(p.side) != (Some(p.skill), p.source)
        {
            out.restore = Some(p);
        }
        out
    }
}

/// Whether the row is on (the store) and the switch allows it.
pub fn enabled(store: &d2r_ui::options::store::Shared) -> bool {
    super::switch_on(ENV)
        && store.read().is_ok_and(|s| s.get_bool(d2r_ui::options::store::gameplay::ids::QUICK_CAST))
}

/// The confirmed skill of a hand in `snapshot`.
pub fn hand_of(snapshot: &Snapshot, side: SkillSide) -> HandSkill {
    let hud = &snapshot.hud;
    match side {
        SkillSide::Left => (hud.left_skill, hud.left_skill_source),
        SkillSide::Right => (hud.right_skill, hud.right_skill_source),
    }
}

/// The window's skill key HOOK (`G::Skill`): with the row on, a guarded hand select becomes a quick cast (module
/// rule 1); anything else (the picker's hotkey bind, the row off) passes unchanged.
pub fn on_key(q: &mut QuickCast, enabled: bool, vk: u16, action: Option<Action>, snapshot: &Snapshot) -> Option<Action> {
    let Some(Action::SelectSkill { side, skill, source, weapon_set, owner }) = action else { return action };
    if !enabled {
        return action;
    }
    q.press(vk, Select { side, skill, source }, hand_of(snapshot, side), Instant::now())
        .map(|s| Action::SelectSkill { side: s.side, skill: s.skill, source: s.source, weapon_set, owner })
}

/// [`on_key`] behind the modal gate: a blocked quick cast sends nothing, but the open picker's hotkey bind still goes out.
pub fn on_key_gated(q: &mut QuickCast, enabled: bool, blocked: bool, vk: u16, action: Option<Action>, snapshot: &Snapshot) -> Option<Action> {
    if enabled && blocked && !matches!(action, Some(Action::BindHotkey { .. })) {
        return None;
    }
    on_key(q, enabled, vk, action, snapshot)
}

/// The restore select as the window's action (needs the snapshot's weapon set).
pub fn restore_action(s: Select, snapshot: &Snapshot) -> Option<Action> {
    Some(Action::SelectSkill { side: s.side, skill: s.skill, source: s.source, weapon_set: snapshot.weapon_set?, owner: snapshot.hud.skill_owner })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_open_pickers_hotkey_bind_passes_the_quick_cast_gate() {
        use crate::presentation::WeaponSet;
        let snapshot = Snapshot::default();
        let bind = Action::BindHotkey { slot: 2, side: SkillSide::Right, skill: 48, source: None };
        let select = Action::SelectSkill { side: SkillSide::Right, skill: 48, source: None, weapon_set: WeaponSet::One, owner: None };
        let mut q = QuickCast::default();
        // The open picker is itself one of the reasons the gate reports blocked.
        for enabled in [false, true] {
            assert_eq!(on_key_gated(&mut q, enabled, true, 0x44, Some(bind), &snapshot), Some(bind));
        }
        assert_eq!(on_key_gated(&mut q, true, true, 0x44, Some(select), &snapshot), None, "a blocked quick cast sends nothing");
        assert!(!q.active());
        assert_eq!(on_key_gated(&mut q, false, true, 0x44, Some(select), &snapshot), Some(select), "with Quick Cast off the key selects as before");
    }

    #[test]
    fn quick_cast_ignores_os_key_repeat_while_held() {
        let mut q = QuickCast::default();
        let t0 = Instant::now();
        let ice_blast = Select { side: SkillSide::Right, skill: 45, source: None };
        let prev: HandSkill = (Some(54), None); // Teleport previously on RMB
        // Initial keydown selects Ice Blast (45) and starts hold.
        assert_eq!(q.press(0x46, ice_blast, prev, t0), Some(ice_blast));
        // Server confirms Ice Blast on RMB -> frame emits ONE initial press and marks held_right.
        let confirmed = |_s: SkillSide| (Some(45), None);
        let f1 = q.frame(confirmed, true, t0 + Duration::from_millis(20));
        assert_eq!(f1, Frame { press: Some(SkillSide::Right), held_left: false, held_right: true, restore: None });
        // Windows WM_KEYDOWN auto-repeat fires ~30 times while key is held: must NOT re-arm press!
        for k in 1..=10 {
            let t = t0 + Duration::from_millis(50 + k * 33);
            assert_eq!(q.press(0x46, ice_blast, (Some(45), None), t), None);
            let f = q.frame(confirmed, true, t);
            assert_eq!(f, Frame { press: None, held_left: false, held_right: true, restore: None });
        }
        // Releasing the key restores previous RMB skill cleanly.
        q.key(0x46, false);
        let end = q.frame(confirmed, true, t0 + Duration::from_millis(500));
        assert_eq!(end.restore, Some(Select { side: SkillSide::Right, skill: 54, source: None }));
        assert!(!q.active());
    }

    #[test]
    fn quick_cast_cross_hand_switch_restores_both_hands() {
        let mut q = QuickCast::default();
        let t0 = Instant::now();
        let right_nova = Select { side: SkillSide::Right, skill: 48, source: None };
        let left_blast = Select { side: SkillSide::Left, skill: 45, source: None };
        // Start Right quick-cast over Teleport (54).
        assert_eq!(q.press(0x46, right_nova, (Some(54), None), t0), Some(right_nova));
        let f1 = q.frame(|s| match s { SkillSide::Right => (Some(48), None), SkillSide::Left => (Some(0), None) }, true, t0);
        assert_eq!(f1, Frame { press: Some(SkillSide::Right), held_left: false, held_right: true, restore: None });
        // Switch mid-hold to Left quick-cast over Attack (0): Right's Teleport restore must NOT be dropped.
        assert_eq!(q.press(0x47, left_blast, (Some(0), None), t0 + Duration::from_millis(20)), Some(left_blast));
        let f2 = q.frame(
            |s| match s { SkillSide::Right => (Some(48), None), SkillSide::Left => (Some(45), None) },
            true,
            t0 + Duration::from_millis(30),
        );
        assert_eq!(f2.press, Some(SkillSide::Left));
        assert!(f2.held_left);
        assert_eq!(f2.restore, Some(Select { side: SkillSide::Right, skill: 54, source: None }));
        // Releasing Left restores Attack (0) cleanly.
        q.key(0x47, false);
        let f3 = q.frame(
            |s| match s { SkillSide::Right => (Some(54), None), SkillSide::Left => (Some(45), None) },
            true,
            t0 + Duration::from_millis(50),
        );
        assert_eq!(f3.restore, Some(Select { side: SkillSide::Left, skill: 0, source: None }));
        assert!(!q.active());
    }
}

#[cfg(test)]
mod quick_cast_guard_tests {
    use super::*;

    #[test]
    fn quick_cast_release_stops_hold_and_modal_gate_blocks_all_interactive_panels() {
        let mut q = QuickCast::default();
        let t0 = Instant::now();
        let want = Select { side: SkillSide::Right, skill: 54, source: None };
        let prev = (Some(36), None);
        assert_eq!(q.press(0x51, want, prev, t0), Some(want));
        // Frame 1: server confirmed skill 54 -> casts and holds right while key is down.
        let f1 = q.frame(|_| (Some(54), None), true, t0);
        assert_eq!(f1.press, Some(SkillSide::Right));
        assert!(f1.held_right);
        assert_eq!(f1.restore, None);
        // Release key -> next frame stops continuous casting cleanly and restores skill 36.
        q.key(0x51, false);
        let f2 = q.frame(|_| (Some(54), None), true, t0);
        assert!(!f2.held_right);
        assert_eq!(f2.press, None);
        assert_eq!(f2.restore, Some(Select { side: SkillSide::Right, skill: 36, source: None }));
        assert!(!q.active());

        // Focus loss / occlusion release_all stops an active hold cleanly too.
        assert_eq!(q.press(0x57, want, prev, t0), Some(want));
        let _ = q.frame(|_| (Some(54), None), true, t0);
        q.release_all();
        assert_eq!(q.held_key(), None);
        let f3 = q.frame(|_| (Some(54), None), true, t0);
        assert!(!f3.held_right && f3.restore.is_some());

        // Modal gate blocks behind Vendor, Stash, Cube, Trade, Waypoint, NpcMenu, Gold, Hire, Chat, Options/Bestiary, Picker.
        assert!(!QuickCast::modal_blocked(false, false, false, false, false, false, false, false, false, false, false, false));
        assert!(QuickCast::modal_blocked(true, false, false, false, false, false, false, false, false, false, false, false)); // Vendor
        assert!(QuickCast::modal_blocked(false, true, false, false, false, false, false, false, false, false, false, false)); // Stash
        assert!(QuickCast::modal_blocked(false, false, true, false, false, false, false, false, false, false, false, false)); // Cube
        assert!(QuickCast::modal_blocked(false, false, false, false, false, false, false, false, true, false, false, false)); // Chat
        assert!(QuickCast::modal_blocked(false, false, false, false, false, false, false, false, false, false, true, false)); // Options/Bestiary
    }
}
