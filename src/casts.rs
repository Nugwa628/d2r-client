//! casts: the local player's skill casts in the connected client.
//!
//! The server owns mana, hits, states and placement. On 1.14d, 0x4C / 0x4D normally describe another unit's
//! cast unless skill flag 4 is set. D2R parity is unconfirmed. Start the local presentation at the confirmed
//! player position when writing the command.
//!
//! # Flow
//! 1. Window ([`press_cast`]): a right press on the free world casts the right skill. A left press casts the left
//!    skill on a hovered monster, or at the ground with Shift. A left press on bare ground is a walk.
//!    The renderer supplies the eligible body's hit and ground position. The client keeps the ActorKey until play
//!    validates the same spawn and its current mode. Normal held ground input starts with a physical Shift-left
//!    ground press and uses the same guard as the press on every repeat.
//! 2. Play ([`CastGuard::plan`]): the hand's skill is the server's (0x23 `SkillSelected`; the cast packets carry no
//!    skill id: the server uses the selected hand skill). It must be own with a total level above 0 (as the 0x3C
//!    guard), not passive, `leftskill` for the left hand, and within [`MAX_POINT_RANGE`] subtiles for a point (a
//!    farther point is ignored for 0x0C and related commands). The mana check refuses only when the
//!    published mana is surely below the skills.txt cost ([`SkillCosts::cost256`]). The 0x95 mana is an integer and
//!    truncates the 1/256 fraction, so the borderline goes to the server.
//! 3. Play writes the [`CastCommand`] (0x05..=0x11) and pushes one [`PresentedCast`] into the [`CastFeed`]. The window
//!    hands it to the world host (d2r-render `WorldFrameHost::player_cast`).
//! 4. Log a 0x5A `CANTDOTHAT` soon after a send ([`CastGuard::on_game_message`]) as a refusal, for example
//!    when the exact mana balance is too low. The presentation continues. Retail behaviour is unresolved.
//!
//! 5. The normal window and the explicit play test driver can ask for held commands. The 1.14d held opcode comes from the click flag
//!    word. The send layer drops a packet identical to the last one sent within 50 ms for the skill ids 05..0a, 0c..11
//!    ([`IDENTICAL_DROP_MS`]). Treat 0x0F as a repeat of 0x0C. D2R parity is unconfirmed. The client limits
//!    held sends to one per 25 Hz game frame ([`HELD_FRAME_MS`]).
//!    - A repeat skill (skills.txt `repeat` = 1, Inferno 41) is one channel: the server refreshes its state and
//!      rewinds its sequence on each held command. Held commands go out while
//!      the press's cast still plays; no new cast is presented, the feed's held state ([`CastFeed::set_held`]) keeps
//!      the world host's channel going and aims it at the last sent point.
//!    - For any other skill, a held command is a new cast. The server's mode check rejects casts mid-swing.
//!      The client waits for the presented cast to end (`busy` false) and presents the next cast like a press.
//!      HYPOTHESIS: the client's swing ends with the server's.
//!
//! Not here: item-owned skill casts (`LocalSkills` keeps no owner GUIDs).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use d2_gs::d2gs::Position;
use d2_gs::skill_casts::{CastCommand, CastHand, CastRepeat, CastTarget, MAX_POINT_RANGE};
use d2_gs::skill_packets::{Bonus, HardRank, LocalSkills};

use crate::monster_view::GameplayView;

/// Ally aim (Enchant / Holy Bolt on a rendered party member or owned pet).
mod friendly_aim;
#[cfg(feature = "world")]
mod druid;
#[cfg(feature = "world")]
mod item_effect;
pub use friendly_aim::{FriendlyAim, FriendlyPointerCast, FriendlyTargets};

pub const SKILLS: &str = "data/global/excel/skills.txt";
pub const FIRE_BOLT: u16 = 36;
pub const TELEKINESIS: u16 = 43;
pub const FIRE_BALL: u16 = 47;
pub const TELEPORT: u16 = 54;
/// Object unit type on the wire for Telekinesis.
pub const UNIT_OBJECT: u8 = 2;

/// Pace non-Teleport caster skills by the FCR-adjusted `AnimData` `SC` frame count (12 frames or 480 ms for
/// a Sorceress at 10% FCR). Omit Teleport's extra server tick. `D2R_ALL_CASTER_FCR_CADENCE=0` disables this.
pub fn all_caster_fcr_cadence_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_ALL_CASTER_FCR_CADENCE").map_or(true, |v| v.trim() != "0"))
}

/// Continuous held RMB for ALL non-passive/non-aura/non-repeat right-hand skills
/// plus generic cast/attack animation cycle lock on rapid presses. `D2R_ALL_SKILLS_HOLD=0`: off.
pub fn all_skills_hold_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_ALL_SKILLS_HOLD").map_or(true, |v| v.trim() != "0"))
}

/// Evaluate `CastFacts::position` from the live drawn hero focus instead of the
/// stale last `0x96` server position so casting right after walking out of town never fails with false `OutOfRange`.
/// `D2R_CAST_LIVE_POS=0`: off.
pub fn cast_live_pos_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CAST_LIVE_POS").map_or(true, |v| v.trim() != "0"))
}

/// Allow casting any equipped item's charged hand skill (bypassing
/// `NotKnown` and mana checks; server consumes charges). `D2R_CHARGED_CAST=0`: off.
pub fn charged_cast_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CHARGED_CAST").map_or(true, |v| v.trim() != "0"))
}

/// Allow Telekinesis (43) right-click to target live
/// selectable world objects (`C2S 0x0D`, `unit_type = 2`). `D2R_TELEKINESIS_OBJECT=0`: off.
pub fn telekinesis_object_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TELEKINESIS_OBJECT").map_or(true, |v| v.trim() != "0"))
}

/// Continuous Teleport (54) on held RMB at the classic FCR breakpoint,
/// FCR cast-cycle lock on rapid presses, and FCR-scaled cast animation. `D2R_TELEPORT_HOLD=0`: off.
pub fn teleport_hold_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TELEPORT_HOLD").map_or(true, |v| v.trim() != "0"))
}

/// Wait for the 1.14d cast animation to finish before repeating Teleport. Its duration is
/// `(frames * 256).div_ceil(step) = cycle_ticks + 1`. A repeat one tick early can be dropped silently.
/// `D2R_TELEPORT_FCR_EXACT=0` disables this adjustment.
pub fn teleport_fcr_exact_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TELEPORT_FCR_EXACT").map_or(true, |v| v.trim() != "0"))
}

/// Evaluate `hero_in_town` at the live drawn hero position
/// instead of the stale `0x96` server position so skills turn white immediately on stepping out of town.
/// `D2R_TOWN_LIVE_POS=0` restores `world.position`-only checks.
pub fn town_live_pos_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TOWN_LIVE_POS").map_or(true, |v| v.trim() != "0"))
}

/// D2 states.txt `skilldelay` (row 121): server sets this state on the player after casting a delayed skill
/// (Valkyrie, Blizzard, Frozen Orb, Meteor, etc.) and refuses delayed casts until it clears.
pub const STATE_SKILLDELAY: u16 = 121;

/// Refuse delayed skills locally while the server holds the skill delay state
/// (121) on the player so cast sounds and animations do not play for casts the server drops. `D2R_SKILL_DELAY=0`: off.
pub fn skill_delay_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SKILL_DELAY").map_or(true, |v| v.trim() != "0"))
}
pub const CHARGE: u16 = 107;
pub const BASH: u16 = 126;
pub const WHIRLWIND: u16 = 151;
pub const DRAGON_FLIGHT: u16 = 275;
/// classic monster unit type
pub const UNIT_MONSTER: u8 = 1;
/// classic item unit type (Iron Golem 90 `TargetItem = 1`, wire 0x0D with unit_type 4)
pub const UNIT_ITEM: u8 = 4;
/// A 0x5A `CANTDOTHAT` within this time after a cast send is taken as its refusal (AUTHORED attribution window).
pub const REFUSAL_WINDOW_MS: u64 = 1000;
/// The send layer drops a cast command identical to the last one sent within this time (1.14d client, module note).
pub const IDENTICAL_DROP_MS: u64 = 50;
/// AUTHORED: at most one held command per classic client game frame (25 Hz).
pub const HELD_FRAME_MS: u64 = 40;
/// While attacking, the server drops walk and run commands. After a non-repeat cast, wait for the host to
/// show and finish the cast before repeating. If no presentation starts, use the installed Sorceress attack
/// duration as a fallback (AnimData `SOA1HTH`, 16 frames at speed 256 and rate 100).
pub const HELD_FALLBACK_MS: u64 = 640;
pub const HELD_GATE_ENV: &str = "D2R_CLIENT_HELD_GATE";

/// The held-command mode gate on (default) unless `D2R_CLIENT_HELD_GATE=0` (the old 40 ms pace only).
pub fn held_gate_on() -> bool {
    std::env::var(HELD_GATE_ENV).map_or(true, |v| v.trim() != "0")
}

/// The mode gate after a non-repeat command ([`HELD_FALLBACK_MS`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ModeWait {
    sent_ms: u64,
    /// The host reported the player busy since the send (its cast is shown; its end opens the gate).
    seen_busy: bool,
}

// ---------------------------------------------------------------------------------------------------------------
// Window side
// ---------------------------------------------------------------------------------------------------------------

/// What a cast press aims at (window -> play).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CastAim {
    /// A drawn server unit under the cursor.
    Unit { unit_type: u8, unit_id: u32 },
    /// A rendered player or owned pet with its confirmed identity fence (town_b, [`FriendlyAim`]).
    Friendly(FriendlyAim),
    /// A ground subtile.
    Point { x: u16, y: u16 },
}

/// One frame's world press as the cast path sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CastPress {
    /// right button press edge
    pub right: bool,
    /// left button press edge
    pub left: bool,
    pub shift: bool,
    /// A Quick Cast key explicitly asks to use the left skill on terrain.
    pub left_point: bool,
    /// Over the free world: no widget took the press, not over a panel or the HUD art, no modal, nothing carried and
    /// no server cursor item.
    pub free: bool,
    /// The left press already went to the world (NPC menu, stash, ground item pick-up or a drop).
    pub left_taken: bool,
    /// The Force Move key (key file command 59, installed `asd.key`: E) is held ([`force_move_on`]).
    pub force_move: bool,
}

/// Force Move (D2R key file command 59; the installed `asd.key` binds E in slot 0). While it is held the hero walks to
/// the cursor and a left press never attacks: a press on a monster or a Shift press is a move (`move_input` walks to
/// the cursor), and a held left cast ends. The right skill still casts. The 1.14d client has no such command (its
/// command 0x24 is Stand Still); the rule follows the D2R key's name and player descriptions (community, HYPOTHESIS
/// until checked against the retail client). With Stand Still held as well the hero neither attacks nor moves (HOST
/// POLICY). `D2R_CLIENT_FORCE_MOVE=0` turns it off.
pub fn force_move_on() -> bool {
    std::env::var("D2R_CLIENT_FORCE_MOVE").map_or(true, |v| v.trim() != "0")
}

/// The cast a press asks for: (hand, aim, stand). `hovered_monster`: the drawn monster under the cursor (unit id);
/// `ground`: the ground subtile under the cursor.
pub fn press_cast(p: CastPress, hovered_monster: Option<u32>, ground: Option<[u16; 2]>) -> Option<(CastHand, CastAim, bool)> {
    if !p.free {
        return None;
    }
    let unit = hovered_monster.map(|unit_id| CastAim::Unit { unit_type: UNIT_MONSTER, unit_id });
    let point = ground.map(|[x, y]| CastAim::Point { x, y });
    if p.right {
        return Some((CastHand::Right, unit.or(point)?, p.shift));
    }
    if p.left && !p.left_taken && !p.force_move {
        if let Some(u) = unit {
            return Some((CastHand::Left, u, p.shift));
        }
        if p.shift || p.left_point {
            return Some((CastHand::Left, point?, p.shift));
        }
    }
    None
}

/// Recover lost release events by comparing held buttons with the OS state each frame. Release buttons the
/// OS reports up so movement cannot continue after a missed release. `D2R_CLIENT_BUTTON_RESYNC=0` disables this.
pub fn button_resync_on() -> bool {
    std::env::var("D2R_CLIENT_BUTTON_RESYNC").map_or(true, |v| v.trim() != "0")
}

/// The OS state of the logical left (`right` false) or right mouse button: `GetAsyncKeyState` reads the physical
/// buttons, so swapped buttons (`SM_SWAPBUTTON`) swap the query. None off Windows.
pub fn os_button_down(right: bool) -> Option<bool> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
        // SAFETY: plain Win32 queries without pointers.
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let vk = if right != swapped { VK_RBUTTON } else { VK_LBUTTON };
        // SAFETY: as above; the high bit is the current state.
        Some(unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
    }
    #[cfg(not(windows))]
    {
        let _ = right;
        None
    }
}

/// The OS state of a virtual key (`GetAsyncKeyState`, the current layout's key of that code). None off Windows.
/// Also accepts the key file's Mouse 3/4/5 codes (`0x100..=0x102`) mapped to `VK_MBUTTON`/`VK_XBUTTON1`/`VK_XBUTTON2`.
pub fn os_key_down(vk: u16) -> Option<bool> {
    if (0x100..=0x102).contains(&vk) {
        return os_mouse_button_down((vk - 0x100 + 3) as u8);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        // SAFETY: a plain Win32 query without pointers; the high bit is the current state.
        Some(unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
    }
    #[cfg(not(windows))]
    {
        let _ = vk;
        None
    }
}

/// The OS state of mouse button 3 (middle), 4 (back / X1) or 5 (forward / X2). None off Windows or out of range.
pub fn os_mouse_button_down(button: u8) -> Option<bool> {
    let vk: i32 = match button {
        3 => 0x04, // VK_MBUTTON
        4 => 0x05, // VK_XBUTTON1
        5 => 0x06, // VK_XBUTTON2
        _ => return None,
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        // SAFETY: a plain Win32 query without pointers; the high bit is the current state.
        Some(unsafe { GetAsyncKeyState(vk) } < 0)
    }
    #[cfg(not(windows))]
    {
        let _ = vk;
        None
    }
}

/// One frame of a held cast button (window -> play).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldStep {
    /// The press's button is still down: the held command of `hand` at `aim` (None: the cursor is on no ground point
    /// this frame, nothing is sent); `busy`: the presented cast still plays.
    Hold { hand: CastHand, aim: Option<CastAim>, stand: bool, busy: bool },
    /// The button went up: the held cast ends.
    Release { hand: CastHand },
}

/// Window state of the cast path (one field in the window's UI state).
#[derive(Clone, Copy, Debug, Default)]
pub struct Window {
    /// The right button is down (winit press / release, cleared on focus loss).
    pub right_down: bool,
    pub right_edge: u64,
    pub fire_bolt_hold: Option<PointerHoldGesture>,
    pub left_edge: u64,
    pub left_ground_hold: Option<LeftGroundGesture>,
    /// The tile the open hand picker hovered in the last drawn frame: (picker side, skill, owner item).
    pub picker_hover: Option<(crate::presentation::SkillSide, u16, Option<u32>)>,
}

/// The ground subtile under `cursor` (output pixels): the inverse of `GameplayView::project` at height 0.
pub fn ground_subtile(view: &GameplayView, cursor: [f32; 2]) -> Option<[f32; 2]> {
    view.unproject_ground(cursor)
}

/// [`ground_subtile`] rounded to the wire's u16 subtiles (`None` outside the u16 range).
pub fn ground_point(view: &GameplayView, cursor: [f32; 2]) -> Option<[u16; 2]> {
    let [x, y] = ground_subtile(view, cursor)?;
    let r = |v: f32| (v.is_finite() && (0. ..=f32::from(u16::MAX)).contains(&v.round())).then(|| v.round() as u16);
    Some([r(x)?, r(y)?])
}

// ---------------------------------------------------------------------------------------------------------------
// skills.txt costs
// ---------------------------------------------------------------------------------------------------------------

/// The skills.txt columns of one row the cast guard reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CostRow {
    pub mana: i64,
    pub lvlmana: i64,
    pub manashift: u8,
    pub minmana: i64,
    /// installed `skills.txt` `startmana` (minimum mana required to initiate a
    /// skill such as Inferno / Arctic Blast / Charge; 0 when blank or column missing).
    pub startmana: i64,
    pub leftskill: bool,
    pub passive: bool,
    /// skills.txt `repeat` = 1: a held skill whose held commands refresh one channel (Inferno 41).
    pub repeat: bool,
    /// skills.txt `InTown` = 1: usable in a town level ([`town_level`]). A missing column reads 0.
    pub intown: bool,
    /// Installed TargetCorpse flag. The game server applies the skill-specific SelectProc check.
    pub target_corpse: bool,
    /// Installed TargetItem flag (Iron Golem 90). The game server checks item material/metal type.
    pub target_item: bool,
    /// Installed TargetableOnly flag. Treat a table without the column as unknown for ground holds.
    pub targetable_only: bool,
    /// Skills.txt `Param1` / `Param2` (Leap: range min / max; 0 when the column is missing or empty).
    pub param1: i64,
    pub param2: i64,
    /// Skills.txt `range` = `h2h` (a melee skill: the classic client walks into melee range first).
    pub melee: bool,
    pub range_both: bool,
    pub srvdofunc: u16,
    /// Skills.txt function ids that identify movement skills on any row (0 when the column is missing or empty).
    pub srvstopfunc: u16,
    pub cltdofunc: u16,
    pub cltstfunc: u16,
    pub cltstopfunc: u16,
    pub target_friendly: bool,
    /// skills.txt `scroll` = 1 (Scroll / Book of Identify and Town Portal, 217-220): the skill spends a book or
    /// scroll use. A missing column reads 0.
    pub scroll: bool,
    /// skills.txt `aura` = 1 (auras are passive toggles, never continuously cast).
    pub aura: bool,
    /// skills.txt `charclass` is present and blank (any class may hold the skill).
    pub classless: bool,
    /// skills.txt `delay`, `localdelay` or `globaldelay` is present and non-zero. cast-guard 1212:
    /// the 1.14d `delay` once [`SkillCosts::with_server_delays`] ran (the server's refusal rule).
    pub has_delay: bool,
    /// Longest numeric `delay` / `localdelay` / `globaldelay` in 25 Hz game ticks (0 when none or a formula).
    /// cast-guard 1212: the 1.14d `delay` frames after [`SkillCosts::with_server_delays`].
    pub delay_ticks: u32,
    /// Skills.txt weapon-class & ammo requirements (`weapsel`, `itypea1..3`, `etypea1..2`, `itypeb1..3`,
    /// `etypeb1..2`, `noammo`).
    pub weapon: WeaponReq,
}

impl CostRow {
    pub fn is_whirlwind(&self) -> bool {
        self.srvdofunc == 76 || self.srvstopfunc == 1 || self.cltdofunc == 45 || self.cltstfunc == 31 || self.cltstopfunc == 1
    }

    pub fn is_charge(&self) -> bool {
        self.srvdofunc == 67 || self.cltdofunc == 37 || self.cltstfunc == 25
    }
    pub fn is_melee_attack(&self, skill: u16, ranged_weapon: bool) -> bool {
        self.is_melee_attack_with(skill, ranged_weapon, d2r_assets::skill_identity::retail(u32::from(skill)))
    }

    fn is_melee_attack_with(&self, skill: u16, ranged_weapon: bool, is_retail: bool) -> bool {
        if (is_retail && matches!(skill, TELEPORT | LEAP | LEAP_ATTACK | DRAGON_FLIGHT))
            || self.is_whirlwind()
            || self.is_charge()
            || warlock_unit_skill_with(skill, is_retail)
            || matches!(self.srvdofunc, 19 | 27 | 52 | 67 | 76 | 77 | 78)
            || self.passive
            || self.aura
            || self.repeat
            || self.intown
            || self.target_corpse
            || self.target_item
            || self.scroll
            || self.target_friendly
            || self.weapon.requires_only_missile()
        {
            return false;
        }
        self.melee || (self.range_both && !ranged_weapon)
    }
}
/// 4-byte ASCII item type code (lowercase, space/NUL padded) so [`WeaponReq`] and [`CostRow`] stay `Copy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypeCode {
    bytes: [u8; 4],
    len: u8,
}

impl TypeCode {
    fn from_cell(cell: &str) -> Option<Self> {
        let s = cell.trim();
        if s.is_empty() || s.len() > 4 {
            return None;
        }
        let mut bytes = [0u8; 4];
        for (dst, src) in bytes.iter_mut().zip(s.bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        Some(Self { bytes, len: s.len() as u8 })
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }
}

/// Installed `skills.txt` weapon-class & ammo requirement of one skill row (`weapsel`, `itypea1..3`,
/// `etypea1..2`, `itypeb1..3`, `etypeb1..2`, `noammo`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WeaponReq {
    pub weapsel: Option<u8>,
    pub itypea: [Option<TypeCode>; 3],
    pub etypea: [Option<TypeCode>; 2],
    pub itypeb: [Option<TypeCode>; 3],
    pub etypeb: [Option<TypeCode>; 2],
    pub noammo: bool,
}

impl WeaponReq {
    pub fn has_requirement(&self) -> bool {
        self.itypea.iter().any(Option::is_some) || self.itypeb.iter().any(Option::is_some)
    }

    fn requires_throw_qty(&self) -> bool {
        self.itypea.iter().chain(&self.itypeb).flatten().any(|t| {
            matches!(t.as_str(), "thro" | "jave" | "ajav" | "tkni" | "taxe" | "tpot")
        })
    }

    fn requires_only_missile(&self) -> bool {
        let mut any = false;
        for t in self.itypea.iter().flatten() {
            any = true;
            if !matches!(t.as_str(), "bow" | "xbow" | "miss") {
                return false;
            }
        }
        any
    }
}

/// The installed levels.txt has no town column. Use the five town levels in act order.
pub const TOWN_LEVELS: [u16; 5] = [1, 40, 75, 103, 109];

pub fn town_level(level: u16) -> bool {
    TOWN_LEVELS.contains(&level)
}

/// The cast guard and the skill bar use the level of the room under the hero. The nearby rooms reported by
/// 0x07 / 0x08 can span the camp and Blood Moor, leaving `ClientWorld::current_level` unknown. Fall back to
/// the single level of the room set when the hero's room cannot be located.
pub fn hero_level_of(rooms: &[(u8, u16, u16)], position: Option<(u16, u16)>, single: Option<u16>) -> Option<u16> {
    position.and_then(|p| crate::portal_pick::level_at(rooms, p)).or(single)
}

/// The local hero's level by [`hero_level_of`].
pub fn hero_level(world: &crate::world::ClientWorld) -> Option<u16> {
    hero_level_of(&world.room_set(), world.position.map(|p| (p.x, p.y)), world.current_level())
}

/// The level the waypoint menu marks Current (gray name, blue icon:
/// `CurrentButton`, `currentFontColor`). It was `ClientWorld::current_level`, None whenever the near-room set spans
/// two levels (a camp edge, a waypoint beside a level border), so no row was ever Current there. Now the hero's own
/// room level ([`hero_level`]). `D2R_WAYPOINT_CURRENT=0`: the single-level rule.
pub fn waypoint_level(world: &crate::world::ClientWorld) -> Option<u16> {
    if std::env::var("D2R_WAYPOINT_CURRENT").is_ok_and(|v| v.trim() == "0") { world.current_level() } else { hero_level(world) }
}

/// Confirm waypoint travel and `AwaitLevel` using [`hero_level`], then the single level of the room set.
/// The Frigid Highlands waypoint (111) borders levels 110 and 112, where a single level may be unavailable.
/// `D2R_ARRIVAL_HERO_ROOM=0` selects the single-level rule.
pub fn arrival_level(world: &crate::world::ClientWorld) -> Option<u16> {
    arrival_level_of(&world.room_set(), world.position.map(|p| (p.x, p.y)), world.current_level(), arrival_hero_room())
}

fn arrival_hero_room() -> bool {
    !std::env::var("D2R_ARRIVAL_HERO_ROOM").is_ok_and(|v| v.trim() == "0")
}

fn arrival_level_of(rooms: &[(u8, u16, u16)], position: Option<(u16, u16)>, single: Option<u16>, hero_room: bool) -> Option<u16> {
    if hero_room { hero_level_of(rooms, position, single) } else { single }
}

/// The local hero's level evaluated at the live drawn sub-tile `drawn` when available
/// (so crossing a town boundary flips out of town immediately instead of waiting for the next `0x96`).
pub fn hero_level_at(world: &crate::world::ClientWorld, drawn: Option<[f32; 2]>) -> Option<u16> {
    let pos = drawn
        .filter(|_| town_live_pos_on())
        .filter(|p| p[0].is_finite() && p[1].is_finite() && p[0] >= 0.0 && p[1] >= 0.0)
        .map(|p| (p[0].round().clamp(0.0, f32::from(u16::MAX)) as u16, p[1].round().clamp(0.0, f32::from(u16::MAX)) as u16))
        .or_else(|| world.position.map(|p| (p.x, p.y)));
    hero_level_of(&world.room_set(), pos, world.current_level())
}

/// Whether the local hero stands in a town level ([`hero_level`], [`TOWN_LEVELS`]).
pub fn hero_in_town(world: &crate::world::ClientWorld) -> bool {
    hero_level(world).is_some_and(town_level)
}

/// Whether the local hero stands in a town level at `drawn` ([`hero_level_at`], [`TOWN_LEVELS`]).
pub fn hero_in_town_at(world: &crate::world::ClientWorld, drawn: Option<[f32; 2]>) -> bool {
    hero_level_at(world, drawn).is_some_and(town_level)
}

/// The town gate (default on); `D2R_CLIENT_TOWN_GATE=0` sends town casts again.
fn town_gate_on() -> bool {
    std::env::var("D2R_CLIENT_TOWN_GATE").map_or(true, |v| v.trim() != "0")
}

const ATTACK_SKILL: u16 = 0;

/// Connected equipment & ammo eligibility for ALL installed `skills.txt` rows.
/// Shared single source of truth for HUD / skill bar / skill picker red tinting (`ui::skill_use`) and cast refusal
/// (`CastGuard` / `play::check_cast_equipment`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WeaponSkillAvailability {
    blocked: Vec<u64>,
}

impl WeaponSkillAvailability {
    pub fn blocks(&self, skill: u16) -> bool {
        let idx = usize::from(skill) / 64;
        let bit = usize::from(skill) % 64;
        self.blocked.get(idx).is_some_and(|word| (word & (1u64 << bit)) != 0)
    }

    fn set_blocked(&mut self, skill: u16) {
        let idx = usize::from(skill) / 64;
        let bit = usize::from(skill) % 64;
        if idx >= self.blocked.len() {
            self.blocked.resize(idx + 1, 0);
        }
        self.blocked[idx] |= 1u64 << bit;
    }
}

/// The local hero's current hand weapons (item codes), [right arm, left arm]: the confirmed equipment the
/// Double Throw presentation reads (`d2r_render::classfx::double_throw::set_arms`).
pub fn hand_weapon_codes(items: &crate::live_items::LiveItems) -> [Option<String>; 2] {
    use crate::live_items::Place;
    use d2r_assets::item_catalog::ItemTable;
    use d2_items::items::{BodyLoc, ItemAction, ItemFlags};

    let mut arms = [None, None];
    for item in items.items().filter(|item| items.is_local(item)) {
        let Place::Equipped(body) = item.place else { continue };
        let arm = if body == BodyLoc::RightArm.raw() {
            0
        } else if body == BodyLoc::LeftArm.raw() {
            1
        } else {
            continue;
        };
        if matches!(item.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)
            || item.flags.is_some_and(|flags| flags.has(ItemFlags::DELETED))
            || (crate::live_items::broken_equip_on() && items.is_item_broken(item))
        {
            continue;
        }
        if let Some(entry) = items.entry(item).filter(|entry| entry.table == ItemTable::Weapons) {
            arms[arm] = Some(entry.code.as_str().trim().to_string());
        }
    }
    arms
}

pub fn ranged_weapon_equipped(items: &crate::live_items::LiveItems) -> Option<bool> {
    use crate::live_items::Place;
    use d2_items::items::{BodyLoc, ItemAction, ItemFlags};

    if !items.inventory_loaded() {
        return None;
    }
    let mut unknown = false;
    for item in items.items().filter(|item| items.is_local(item)) {
        let Place::Equipped(body) = item.place else { continue };
        if body != BodyLoc::RightArm.raw() && body != BodyLoc::LeftArm.raw() {
            continue;
        }
        if matches!(item.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)
            || item.flags.is_some_and(|f| f.has(ItemFlags::DELETED) || (f.0 & (ItemFlags::BROKEN | ItemFlags::NO_EQUIP) != 0))
            || (crate::live_items::broken_equip_on() && items.is_item_broken(item))
        {
            continue;
        }
        let Some(e) = items.entry(item) else {
            unknown = true;
            continue;
        };
        if e.is_type("bow") || e.is_type("xbow") || e.is_type("miss") || e.is_type("tpot") {
            return Some(true);
        }
    }
    if unknown { None } else { Some(false) }
}

fn weapon_skills(costs: Option<&SkillCosts>, items: &crate::live_items::LiveItems, switching: bool) -> WeaponSkillAvailability {
    weapon_skills_for_rules(costs, items, switching, crate::ruleset::d2r())
}

fn weapon_skills_for_rules(
    costs: Option<&SkillCosts>,
    items: &crate::live_items::LiveItems,
    switching: bool,
    d2r: bool,
) -> WeaponSkillAvailability {
    use crate::live_items::{InstanceTail, Place};
    use d2_items::items::{BodyLoc, ItemAction, ItemFlags};

    let Some(costs) = costs else {
        return WeaponSkillAvailability::default();
    };
    let mut out = WeaponSkillAvailability::default();
    if switching || !items.inventory_loaded() {
        for (&skill, row) in &costs.rows {
            if !row.passive && skill != ATTACK_SKILL && row.weapon.has_requirement() {
                out.set_blocked(skill);
            }
        }
        return out;
    }
    let mut arms = [None, None];
    // What each hand holds, usable or not: a broken weapon meets no requirement but is no bare fist either.
    let mut held = [false; 2];
    let mut holds_weapon = [false; 2];
    for item in items.items().filter(|item| items.is_local(item)) {
        let Place::Equipped(body) = item.place else { continue };
        let arm = if body == BodyLoc::RightArm.raw() {
            0
        } else if body == BodyLoc::LeftArm.raw() {
            1
        } else {
            continue;
        };
        if matches!(item.last_action, ItemAction::Unequip | ItemAction::AutoUnequip) {
            continue;
        }
        held[arm] = true;
        holds_weapon[arm] |= items.entry(item).is_none_or(|entry| entry.is_type("weap"));
        if item.flags.is_some_and(|flags| flags.has(ItemFlags::DELETED))
            || (crate::live_items::broken_equip_on() && items.is_item_broken(item))
        {
            continue;
        }
        if arms[arm].replace(item).is_some() {
            // Two current items in one wire slot cannot establish the active arm pair.
            for (&skill, row) in &costs.rows {
                if !row.passive && skill != ATTACK_SKILL && row.weapon.has_requirement() {
                    out.set_blocked(skill);
                }
            }
            return out;
        }
    }
    // Keep any valid equipped arm item (weapons, shields, or bow/crossbow quivers).
    let active: [Option<(&d2r_assets::item_catalog::ItemEntry, Option<u16>)>; 2] = arms.map(|item| {
        let item = item?;
        let flags = item.flags?;
        if flags.0 & (ItemFlags::BROKEN | ItemFlags::NO_EQUIP) != 0 {
            return None;
        }
        let tail = match &item.tail {
            InstanceTail::Decoded { tail, .. } => Some(tail),
            _ => None,
        };
        if tail.and_then(|tail| tail.durability.value()).is_some_and(|d| d.current == Some(0)) {
            return None;
        }
        let entry = items.entry(item)?;
        Some((entry, tail.and_then(|tail| tail.quantity.value())))
    });

    // Ammo check: bow requires equipped arrows (`bowq`) with quantity != 0; crossbow requires bolts (`xboq`)
    // with quantity != 0; thrown skills require thrown weapon quantity != 0; `noammo` skills (Magic Arrow 6) skip ammo.
    let ammo_ok = |arm_idx: usize, entry: &d2r_assets::item_catalog::ItemEntry, qty: Option<u16>, req: &WeaponReq| -> bool {
        if req.noammo {
            return true;
        }
        let other = active[1 - arm_idx];
        if entry.is_type("bow") {
            return other.is_some_and(|(o, oq)| o.is_type("bowq") && oq != Some(0));
        }
        if entry.is_type("xbow") {
            return other.is_some_and(|(o, oq)| o.is_type("xboq") && oq != Some(0));
        }
        if req.requires_throw_qty() && entry.is_type("thro") {
            return qty.is_some_and(|q| q > 0);
        }
        true
    };

    let matches_group = |arm_idx: usize, itypes: &[Option<TypeCode>], etypes: &[Option<TypeCode>], req: &WeaponReq| -> bool {
        let Some((entry, qty)) = active[arm_idx] else { return false };
        if !itypes.iter().flatten().any(|t| entry.is_type(t.as_str())) {
            return false;
        }
        if etypes.iter().flatten().any(|e| entry.is_type(e.as_str())) {
            return false;
        }
        ammo_ok(arm_idx, entry, qty, req)
    };

    // 1.14d's weapon check lets an empty hand meet a first type of `weap`, `mele` or `h2h` while the other hand
    // holds no weapon (Whirlwind, Leap Attack, Bash). Not confirmed for 3.4.
    let bare_fist = |arm_idx: usize, req: &WeaponReq| -> bool {
        !d2r
            && !held[arm_idx]
            && !holds_weapon[1 - arm_idx]
            && req.itypea[0].is_some_and(|t| matches!(t.as_str(), "weap" | "mele" | "h2h"))
    };

    for (&skill, row) in &costs.rows {
        if row.passive {
            continue;
        }
        let req = &row.weapon;
        if skill == ATTACK_SKILL {
            // Regular Attack (skill 0): unarmed is allowed; a bow or crossbow requires matching ammo.
            let missile_arm = (0..2).find(|&i| {
                active[i].is_some_and(|(e, _)| e.is_type("bow") || e.is_type("xbow"))
            });
            if let Some(i) = missile_arm {
                let (e, q) = active[i].expect("found above");
                if !ammo_ok(i, e, q, req) {
                    out.set_blocked(skill);
                }
            }
            continue;
        }
        if !req.has_requirement() {
            continue;
        }
        let allowed = if req.weapsel == Some(1) {
            // Left Hand Throw (4) / Left Hand Swing (5): left arm must match group A.
            matches_group(1, &req.itypea, &req.etypea, req)
        } else if req.itypeb.iter().any(Option::is_some) {
            // Dual-item requirement (e.g. Double Swing, Double Throw, Frenzy, Dragon Claw): one hand A and other B.
            (matches_group(0, &req.itypea, &req.etypea, req) && matches_group(1, &req.itypeb, &req.etypeb, req))
                || (matches_group(1, &req.itypea, &req.etypea, req) && matches_group(0, &req.itypeb, &req.etypeb, req))
        } else {
            // Single-item requirement (any class: bow/xbow/miss, jave, spea, mele, shld, h2h, knif, thro, weap).
            (0..2).any(|arm| matches_group(arm, &req.itypea, &req.etypea, req) || bare_fist(arm, req))
        };
        if !allowed {
            out.set_blocked(skill);
        }
    }
    out
}

/// The warcry circle sound of a local release whose world frame was drawn under the loading cover.
/// The classic client has no loading cover: the ring missile starts its travel sound when it is created
/// (`cltdofunc` 25), so the sound follows the release, not the cover. Before, the window dropped the cue of a covered
/// frame and the first ring after a world change was silent (move r25: Shout cast under the cover). The ring
/// itself is not redrawn when the cover lifts. Off switch: `D2R_WARCRY_COVERED_SOUND=0` (the cue of a covered
/// frame is dropped, as before).
pub fn covered_travel_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_WARCRY_COVERED_SOUND").map_or(true, |v| v.trim() != "0"))
}

/// The TravelSound cues of the local hero's Double Throw missiles that are due now (sounds.txt names).
/// The engine queues one cue per thrown missile it draws (`double_throw::take_travel`, missiles.txt
/// `TravelSound`, `weapon_throw_1` for `throwaxe`) with the missile's start after the attach; the cue waits for that
/// start. HOST POLICY: it is placed at the hero (the missile's creation point), it does not follow the flight.
#[cfg(feature = "world")]
pub fn due_throw_travel(now: std::time::Instant) -> Vec<String> {
    static PENDING: std::sync::Mutex<Vec<(std::time::Instant, String)>> = std::sync::Mutex::new(Vec::new());
    let Ok(mut pending) = PENDING.lock() else { return Vec::new() };
    for (after_s, sound) in d2r_render::classfx::double_throw::take_travel() {
        eprintln!("double throw: took travel cue {sound} in {after_s:.3} s");
        pending.push((now + std::time::Duration::from_secs_f32(after_s.clamp(0., 10.)), sound));
    }
    let mut due = Vec::new();
    pending.retain(|(at, sound)| {
        if *at <= now {
            due.push(sound.clone());
            false
        } else {
            true
        }
    });
    due
}

/// skills.txt rows by skill id (record index = row; `*Id` checked).
#[derive(Clone, Debug, Default)]
pub struct SkillCosts {
    rows: HashMap<u16, CostRow>,
    /// `TargetAlly` / `TargetPet` ([`SkillCosts::with_friendly_targets`]).
    friendly: FriendlyTargets,
}

impl SkillCosts {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().ok_or("skills.txt: empty")?.split('\t').map(str::trim).collect();
        let col = |name: &str| header.iter().position(|h| *h == name).ok_or_else(|| format!("skills.txt: no column {name}"));
        let (id, mana, lvlmana, shift, minmana, left, passive) =
            (col("*Id")?, col("mana")?, col("lvlmana")?, col("manashift")?, col("minmana")?, col("leftskill")?, col("passive")?);
        let repeat = col("repeat")?;
        let startmana_col = col("startmana").ok();
        let intown = col("InTown").ok();
        let target_corpse = col("TargetCorpse").ok();
        let target_item = col("TargetItem").ok();
        let targetable_only = col("TargetableOnly").ok();
        let (param1, param2) = (col("Param1").ok(), col("Param2").ok());
        let range = col("range").ok();
        let srvdofunc = col("srvdofunc").ok();
        let target_ally = col("TargetAlly").ok();
        let target_pet = col("TargetPet").ok();
        let scroll = col("scroll").ok();
        let aura = col("aura").ok();
        let charclass = col("charclass").ok();
        let delay_cols = ["delay", "localdelay", "globaldelay"].map(|n| col(n).ok());
        let func_cols = ["srvstopfunc", "cltdofunc", "cltstfunc", "cltstopfunc"].map(|n| col(n).ok());
        let weapsel_col = col("weapsel").ok();
        let noammo_col = col("noammo").ok();
        let itypea_cols = ["itypea1", "itypea2", "itypea3"].map(|n| col(n).ok());
        let etypea_cols = ["etypea1", "etypea2"].map(|n| col(n).ok());
        let itypeb_cols = ["itypeb1", "itypeb2", "itypeb3"].map(|n| col(n).ok());
        let etypeb_cols = ["etypeb1", "etypeb2"].map(|n| col(n).ok());
        let mut table = Self::default();
        for (index, line) in lines.filter(|l| !l.trim().is_empty()).enumerate() {
            let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
            let cell = |c: usize| cells.get(c).copied().unwrap_or("");
            let num = |c: usize| -> Result<i64, String> {
                let v = cell(c);
                if v.is_empty() { Ok(0) } else { v.parse().map_err(|_| format!("skills.txt row {index}: {} = {v:?}", header[c])) }
            };
            let skill = u16::try_from(index).map_err(|_| "skills.txt: too many rows")?;
            if num(id)? != i64::from(skill) {
                return Err(format!("skills.txt row {index}: *Id {} is not the row index", cell(id)));
            }
            let manashift = u8::try_from(num(shift)?).ok().filter(|s| *s <= 8).ok_or_else(|| format!("skills.txt row {index}: manashift {}", cell(shift)))?;
            let type_at = |c: Option<usize>| c.and_then(|i| TypeCode::from_cell(cell(i)));
            let weapon = WeaponReq {
                weapsel: weapsel_col.and_then(|c| cell(c).parse::<u8>().ok()),
                itypea: itypea_cols.map(type_at),
                etypea: etypea_cols.map(type_at),
                itypeb: itypeb_cols.map(type_at),
                etypeb: etypeb_cols.map(type_at),
                noammo: noammo_col.and_then(|c| num(c).ok()) == Some(1),
            };
            let non_zero_delay = |c: Option<usize>| {
                c.is_some_and(|i| {
                    let v = cell(i);
                    !v.is_empty() && v != "0"
                })
            };
            let parse_delay_ticks = |c: Option<usize>| -> u32 {
                c.and_then(|i| cell(i).parse::<u32>().ok()).unwrap_or(0)
            };
            let delay_ticks = delay_cols.into_iter().map(parse_delay_ticks).max().unwrap_or(0);
            let [srvstopfunc, cltdofunc, cltstfunc, cltstopfunc] = func_cols.map(|c| c.and_then(|i| cell(i).parse::<u16>().ok()).unwrap_or(0));
            let range_cell = range.map(|c| cell(c)).unwrap_or("");
            let srvdofunc_val = srvdofunc.and_then(|c| cell(c).parse::<u16>().ok()).unwrap_or(0);
            let target_friendly = target_ally.and_then(|c| num(c).ok()) == Some(1)
                || target_pet.and_then(|c| num(c).ok()) == Some(1);
            table.rows.insert(skill, CostRow { mana: num(mana)?, lvlmana: num(lvlmana)?, manashift, minmana: num(minmana)?, startmana: startmana_col.and_then(|c| num(c).ok()).unwrap_or(0), leftskill: num(left)? == 1, passive: num(passive)? == 1, repeat: num(repeat)? == 1, intown: intown.map(num).transpose()?.is_some_and(|v| v == 1), target_corpse: target_corpse.map(num).transpose()?.is_some_and(|v| v == 1), target_item: target_item.map(num).transpose()?.is_some_and(|v| v == 1), targetable_only: targetable_only.and_then(|column| num(column).ok()) != Some(0), param1: param1.and_then(|c| num(c).ok()).unwrap_or(0), param2: param2.and_then(|c| num(c).ok()).unwrap_or(0), melee: range_cell == "h2h", range_both: range_cell == "both", srvdofunc: srvdofunc_val, srvstopfunc, cltdofunc, cltstfunc, cltstopfunc, target_friendly, scroll: scroll.and_then(|c| num(c).ok()) == Some(1), aura: aura.map(num).transpose()?.is_some_and(|v| v == 1), classless: charclass.is_some_and(|c| cell(c).is_empty()), has_delay: delay_cols.into_iter().any(non_zero_delay), delay_ticks, weapon });
        }
        Ok(table)
    }

    pub fn load(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<Self, String> {
        Self::parse(&String::from_utf8_lossy(&read(SKILLS)?))
    }

    pub fn row(&self, skill: u16) -> Option<&CostRow> {
        self.rows.get(&skill)
    }

    /// cast-guard 1212: `has_delay` / `delay_ticks` from the 1.14d `delay` ([`crate::server_delay`]) for every row
    /// the 1.14d table names; other rows keep the installed columns.
    pub fn with_server_delays(mut self, delays: &crate::server_delay::ServerDelays) -> Self {
        for (skill, row) in &mut self.rows {
            if let Some(d) = delays.get(*skill) {
                row.has_delay = d.delayed();
                row.delay_ticks = d.frames();
            }
        }
        self
    }

    pub fn is_whirlwind(&self, skill: u16) -> bool {
        self.row(skill).is_some_and(CostRow::is_whirlwind)
    }

    pub fn allows_left_ground_hold(&self, skill: u16) -> bool {
        self.allows_left_ground_hold_with(skill, d2r_assets::skill_identity::retail(u32::from(skill)))
    }

    fn allows_left_ground_hold_with(&self, skill: u16, is_retail: bool) -> bool {
        !warlock_unit_skill_with(skill, is_retail) && self.row(skill).is_some_and(|row| row.leftskill && !row.passive && !row.targetable_only && !row.target_corpse)
    }

    /// The mana cost in 1/256 at skill `level` (>= 1): `(mana + lvlmana * (level - 1)) << manashift`, at least
    /// `minmana << 8`.
    pub fn cost256(&self, skill: u16, level: u8) -> Option<i64> {
        let r = self.row(skill)?;
        let base = (r.mana + r.lvlmana * (i64::from(level.max(1)) - 1)) << r.manashift;
        Some(base.max(r.minmana << 8))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Play side
// ---------------------------------------------------------------------------------------------------------------

/// The installed skill targeting policy is shared by the frame and by dispatch.
pub fn active_skill_costs() -> Option<&'static SkillCosts> {
    use d2r_assets::item_catalog::CatalogFiles;
    static COSTS: std::sync::OnceLock<Option<SkillCosts>> = std::sync::OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    COSTS.get_or_init(|| {
        let read = |rel: &str| CatalogFiles::read(files, rel);
        SkillCosts::load(read)
            .map(|costs| match read(SKILLS) {
                Ok(text) => costs.with_friendly_targets(&String::from_utf8_lossy(&text)),
                Err(_) => costs,
            })
            // cast-guard 1212: the 1.14d `delay` the server refuses by (state 121), not the D2R columns.
            .map(|costs| match crate::server_delay::installed(read).filter(|_| crate::server_delay::server_delay_on()) {
                Some(delays) => costs.with_server_delays(delays),
                None => costs,
            })
            .inspect_err(|e| eprintln!("casts: could not read installed skill costs and targeting flags: {e}"))
            .ok()
    }).as_ref()
}

/// Whether a corpse skill press needs a valid corpse (no ground fallback). Default ON.
pub fn corpse_needs_target() -> bool {
    std::env::var("D2R_CORPSE_NEEDS_TARGET").map_or(true, |v| v.trim() != "0")
}

/// A melee (`range` h2h) corpse skill: Find Potion 131, Find Item 142, Grim Ward 150.
pub fn melee_corpse_skill(costs: Option<&SkillCosts>, skill: Option<u16>) -> bool {
    costs.zip(skill).and_then(|(costs, skill)| costs.row(skill)).is_some_and(|row| row.target_corpse && row.melee)
}

/// Without loaded skill costs, only the retail Whirlwind id is known.
pub fn is_whirlwind_skill(skill: u16) -> bool {
    active_skill_costs().map_or(skill == WHIRLWIND, |c| c.is_whirlwind(skill))
}

/// Without loaded skill costs, only the retail Charge id is known.
pub fn is_charge_skill(skill: u16) -> bool {
    active_skill_costs().map_or(skill == CHARGE, |c| c.row(skill).is_some_and(CostRow::is_charge))
}

/// These native presses need a particular recipient, even when the row allows ground aim.
pub fn warlock_unit_skill(skill: u16) -> bool {
    warlock_unit_skill_with(skill, d2r_assets::skill_identity::retail(u32::from(skill)))
}

pub fn warlock_unit_skill_with(skill: u16, is_retail: bool) -> bool {
    is_retail && matches!(skill, 375 | 379 | 381 | 382)
}

/// Whether `skill` is the id-keyed skill `vanilla` and the active tables still give that id to it.
pub fn is_vanilla(skill: Option<u16>, vanilla: u16) -> bool {
    is_vanilla_with(skill, vanilla, d2r_assets::skill_identity::retail)
}

fn is_vanilla_with(skill: Option<u16>, vanilla: u16, retail: impl Fn(u32) -> bool) -> bool {
    skill == Some(vanilla) && retail(u32::from(vanilla))
}

fn telekinesis_skill(skill: Option<u16>, is_retail: bool) -> bool {
    is_retail && skill == Some(TELEKINESIS)
}

pub fn targets_corpse(costs: Option<&SkillCosts>, skill: Option<u16>) -> bool {
    costs.zip(skill).and_then(|(costs, skill)| costs.row(skill)).is_some_and(|row| row.target_corpse)
}

/// Installed `skills.txt` `TargetItem = 1` (Iron Golem 90).
pub fn targets_item(costs: Option<&SkillCosts>, skill: Option<u16>) -> bool {
    costs.zip(skill).and_then(|(costs, skill)| costs.row(skill)).is_some_and(|row| row.target_item)
}

/// Supported cadence-scheduled pointer gestures and the target captured by a left press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerHoldKind {
    RightFireBolt,
    RightFireBallGround,
    LeftFireBall { target: crate::monster_view::ActorKey, stand: bool },
    /// A right-button Fire Ball press on a unit. The press is 0x0D
    /// (0x0E with Shift), each due repeat 0x10 (0x11) on the same spawn; Shift change and RMB-up end it.
    RightFireBall { target: crate::monster_view::ActorKey, stand: bool },
    /// Right-button Teleport (54) continuous hold at the classic FCR breakpoint.
    RightTeleport,
    /// Continuous Charge (107) while RMB or LMB is held down.
    RightCharge,
    LeftCharge,
    /// Continuous right-button hold for ANY non-passive, non-aura, non-repeat skill.
    RightGeneric { skill: u16 },
    /// Continuous left-button hold for ANY non-passive, non-aura, non-repeat skill
    /// or regular attack (holding LMB on a monster tracks that monster; holding Shift+LMB aims continuously at cursor).
    LeftGeneric { skill: u16, target: Option<crate::monster_view::ActorKey>, stand: bool },
}

/// Whether the held right button goes on with the skill of `row`: a built-in repeat skill keeps its single press.
fn right_hold(row: &CostRow, retail: bool) -> bool {
    !row.passive && !row.aura && !(row.repeat && retail)
}

impl PointerHoldKind {
    pub fn from_press(cast: &PointerCast) -> Option<Self> {
        Self::from_press_with(cast, all_skills_hold_on())
    }

    /// `all_skills_hold`: [`all_skills_hold_on`]. Off, a Shift-left Fire Ball press on a unit keeps that unit
    /// for the whole hold (`0x0A`), as without the generic hold.
    pub fn from_press_with(cast: &PointerCast, all_skills_hold: bool) -> Option<Self> {
        let is_retail = cast.skill.is_none_or(|skill| d2r_assets::skill_identity::retail(u32::from(skill)));
        Self::from_press_identity(cast, all_skills_hold, is_retail)
    }

    /// `is_retail`: the pressed id still names the installed game's skill, so its id-keyed hold applies.
    fn from_press_identity(cast: &PointerCast, all_skills_hold: bool, is_retail: bool) -> Option<Self> {
        if cast.skill.is_some_and(|skill| warlock_unit_skill_with(skill, is_retail)) {
            return None;
        }
        match (cast.hand, cast.skill) {
            (CastHand::Right, Some(FIRE_BOLT)) if is_retail => Some(Self::RightFireBolt),
            (CastHand::Right, Some(FIRE_BALL)) if is_retail && !all_skills_hold && cast.target.is_none() && cast.ground.is_some() => {
                Some(Self::RightFireBallGround)
            }
            (CastHand::Left, Some(FIRE_BALL)) if is_retail && !(cast.stand && all_skills_hold) => {
                Some(Self::LeftFireBall { target: cast.target?, stand: cast.stand })
            }
            (CastHand::Right, Some(FIRE_BALL)) if is_retail && !all_skills_hold => {
                Some(Self::RightFireBall { target: cast.target?, stand: cast.stand })
            }
            (CastHand::Right, Some(TELEPORT)) if is_retail && teleport_hold_on() && cast.ground.is_some() => {
                Some(Self::RightTeleport)
            }
            (CastHand::Right, Some(CHARGE)) if is_retail => Some(Self::RightCharge),
            (CastHand::Left, Some(CHARGE)) if is_retail => Some(Self::LeftCharge),
            (CastHand::Right, Some(skill)) if all_skills_hold => {
                let row = active_skill_costs().and_then(|c| c.row(skill));
                let holds = row.is_none_or(|row| right_hold(row, is_retail));
                holds.then_some(Self::RightGeneric { skill })
            }
            (CastHand::Left, Some(skill)) if all_skills_hold && (cast.stand || cast.target.is_some()) => {
                if let Some(row) = active_skill_costs().and_then(|c| c.row(skill)) {
                    if row.passive || row.aura || row.repeat {
                        return None;
                    }
                }
                Some(Self::LeftGeneric {
                    skill,
                    target: if cast.stand { None } else { cast.target },
                    stand: cast.stand,
                })
            }
            _ => None,
        }
    }

    pub fn hand(self) -> CastHand {
        match self {
            Self::RightFireBolt | Self::RightFireBallGround | Self::RightFireBall { .. } | Self::RightTeleport | Self::RightCharge | Self::RightGeneric { .. } => CastHand::Right,
            Self::LeftFireBall { .. } | Self::LeftCharge | Self::LeftGeneric { .. } => CastHand::Left,
        }
    }

    pub fn skill(self) -> u16 {
        match self {
            Self::RightFireBolt => FIRE_BOLT,
            Self::RightFireBallGround | Self::LeftFireBall { .. } | Self::RightFireBall { .. } => FIRE_BALL,
            Self::RightTeleport => TELEPORT,
            Self::RightCharge | Self::LeftCharge => CHARGE,
            Self::RightGeneric { skill } | Self::LeftGeneric { skill, .. } => skill,
        }
    }

    pub fn matches_shift(self, shift: bool) -> bool {
        match self {
            Self::RightFireBolt | Self::RightFireBallGround | Self::RightTeleport | Self::RightCharge | Self::LeftCharge | Self::RightGeneric { .. } => true,
            Self::LeftFireBall { stand, .. } | Self::RightFireBall { stand, .. } => stand == shift,
            Self::LeftGeneric { stand, .. } => if stand { shift } else { true },
        }
    }

    pub fn matches_repeat(self, repeat_cast: &PointerCast) -> bool {
        let Some(repeat_kind) = Self::from_press(repeat_cast) else {
            return false;
        };
        if repeat_kind == self {
            return true;
        }
        matches!(
            (self, repeat_kind),
            (
                Self::LeftGeneric { skill, target: Some(_), stand: false },
                Self::LeftGeneric { skill: s2, target: None, stand: true },
            ) if repeat_cast.stand && s2 == skill
        )
    }

    /// Whether this hold gesture is restricted to Sorceress (class 1). Teleport (54), Charge (107), and generic holds work for any class/o-skill.
    pub fn sorceress_only(self) -> bool {
        self.sorceress_only_with(active_skill_costs())
    }

    fn sorceress_only_with(self, costs: Option<&SkillCosts>) -> bool {
        !matches!(self, Self::RightTeleport | Self::RightCharge | Self::LeftCharge | Self::RightGeneric { .. } | Self::LeftGeneric { .. })
            && !costs.and_then(|c| c.row(self.skill())).is_some_and(|row| row.classless)
    }

    /// The unit-bound Fire Ball / left-click-on-monster holds: the spawn is the target, the stance is fixed at the edge.
    pub fn unit_bound(self) -> Option<crate::monster_view::ActorKey> {
        match self {
            Self::RightFireBolt | Self::RightFireBallGround | Self::RightTeleport | Self::RightCharge | Self::LeftCharge | Self::RightGeneric { .. } => None,
            Self::LeftFireBall { target, .. } | Self::RightFireBall { target, .. } => Some(target),
            Self::LeftGeneric { target, stand, .. } => (!stand).then_some(target).flatten(),
        }
    }
}

/// The physical edge and its confirmed hero, hand selection and world context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerHoldGesture {
    pub kind: PointerHoldKind,
    pub edge: u64,
    pub weapon_set: crate::presentation::WeaponSet,
    pub owner: crate::world::SkillOwner,
    pub world: crate::world_feed::WorldIdentity,
    pub level: Option<u16>,
    /// When started by a Quick-Cast hotkey rather than a mouse button, the OS VK to verify.
    pub quick_vk: Option<u16>,
}

/// The latest valid button state and retarget, shared without queuing redraws.
#[derive(Clone, Copy, Debug)]
pub struct FireBoltHoldInput {
    pub gesture: PointerHoldGesture,
    pub aim: Option<PointerCast>,
}

pub struct ActiveFireBoltHold {
    pub gesture: PointerHoldGesture,
    pub weapons: [Option<(u32, u32)>; 4],
    pub cadence: FireBoltCadence,
    /// Keep a newly admitted itemless Telekinesis press from acquiring a menu on a later sample.
    pub chest_only_objects: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct FireBoltCadence {
    next_ms: u64,
}

impl FireBoltCadence {
    pub fn after_send(now_ms: u64, cycle_ms: u64) -> Self {
        Self { next_ms: now_ms.saturating_add(cycle_ms) }
    }

    /// Schedule the next due repeat at an explicit wall time (e.g. end of an active Teleport FCR lock).
    pub fn at(next_ms: u64) -> Self {
        Self { next_ms }
    }

    pub fn due(self, now_ms: u64) -> bool {
        now_ms >= self.next_ms
    }

    pub fn poll_ms(self, now_ms: u64, regular_ms: u64) -> u64 {
        if self.due(now_ms) { regular_ms } else { (self.next_ms - now_ms).min(regular_ms) }
    }
}

/// The physical edge and confirmed context that started a left ground cast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeftGroundGesture {
    pub edge: u64,
    pub skill: u16,
    pub weapon_set: crate::presentation::WeaponSet,
    pub owner: crate::world::SkillOwner,
    pub world: crate::world_feed::WorldIdentity,
    pub level: Option<u16>,
    pub placement_epoch: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct LeftGroundHoldInput {
    pub gesture: LeftGroundGesture,
    pub sample: Option<LeftGroundSample>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeftGroundSample {
    pub ground: Option<Position>,
    pub busy: bool,
}

/// One deliberate normal-play press. The full spawn identity survives the UI queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerCast {
    pub hand: CastHand,
    pub skill: Option<u16>,
    pub world: Option<crate::world_feed::WorldIdentity>,
    pub target: Option<crate::monster_view::ActorKey>,
    /// Ground item hovered at press time for `TargetItem = 1` skills (Iron Golem 90).
    pub ground_item: Option<crate::ground_pick::GroundKey>,
    /// Registry revision of the picked body's current death, read from the press frame.
    death_revision: Option<u64>,
    pub ground: Option<Position>,
    pub walk: Option<(Position, bool)>,
    pub stand: bool,
    pub cast_on_ground: bool,
    pub fire_bolt_gesture: Option<PointerHoldGesture>,
    /// Gait requested by a physical, non-Shift Bash press. Synthetic cast paths leave this empty.
    pub bash_run: Option<bool>,
    /// Gait of a physical, non-Shift press on a unit (`play::melee_approach`).
    pub run: Option<bool>,
    /// Live world object targeted by Telekinesis (`C2S 0x0D`, `unit_type = 2`).
    pub object_target: Option<crate::stash_pick::ObjectKey>,
    pub left_ground_gesture: Option<LeftGroundGesture>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerDispatch {
    Cast(CastAim),
    Move(Position, bool),
    Ignore,
}

impl PointerCast {
    pub fn press(
        press: CastPress,
        target: Option<crate::monster_view::ActorKey>,
        ground: Option<Position>,
        skill: Option<u16>,
        world: Option<crate::world_feed::WorldIdentity>,
        walk: Option<(Position, bool)>,
    ) -> Option<Self> {
        let point = ground.map(|p| [p.x, p.y]);
        let (hand, aim, stand) = press_cast(press, target.map(|k| k.id.0), point)?;
        let target = target.filter(|_| matches!(aim, CastAim::Unit { .. }));
        Some(Self { hand, skill, world, target, ground_item: None, death_revision: None, ground, walk, stand,
            cast_on_ground: hand == CastHand::Right || press.shift || press.left_point,
            fire_bolt_gesture: None, left_ground_gesture: None, bash_run: None, run: None, object_target: None })
    }

    pub fn capture_corpse_revision(&mut self, snapshot: Option<&crate::world_pointer::PointerSnapshot>) {
        self.death_revision = self.target.and_then(|key| snapshot?.corpse_revisions.get(&key).copied());
    }

    pub fn route_pointer(
        self,
        current_skill: Option<u16>,
        pointer: &crate::world_pointer::PointerProducer,
        world: &crate::world::ClientWorld,
        corpse: bool,
    ) -> PointerDispatch {
        self.route_pointer_with_item(current_skill, pointer, world, corpse, false)
    }

    pub fn itemless_telekinesis(self, item: bool) -> bool {
        item && is_vanilla(self.skill, TELEKINESIS) && self.ground_item.is_none()
    }

    pub fn route_pointer_with_item(
        self,
        current_skill: Option<u16>,
        pointer: &crate::world_pointer::PointerProducer,
        world: &crate::world::ClientWorld,
        corpse: bool,
        item: bool,
    ) -> PointerDispatch {
        if is_vanilla(current_skill, TELEKINESIS)
            && (self.world.is_none() || self.hand != CastHand::Right || (!item && self.ground_item.is_some()))
        {
            return PointerDispatch::Ignore;
        }
        if item && !self.itemless_telekinesis(item) {
            if self.skill != current_skill || self.world != pointer.identity() {
                return PointerDispatch::Ignore;
            }
            if let Some(key) = self.ground_item {
                let on_ground = world.items.get(key.id).is_some_and(|it| {
                    it.spawn == key.spawn
                        && it.holder == crate::live_items::Holder::World
                        && matches!(it.place, crate::live_items::Place::Ground { .. })
                });
                if on_ground {
                    return PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_ITEM, unit_id: key.id });
                }
            }
            return PointerDispatch::Ignore;
        }
        if self.skill == current_skill
            && self.world == pointer.identity()
            && telekinesis_skill(current_skill, d2r_assets::skill_identity::retail(u32::from(TELEKINESIS)))
            && telekinesis_object_on()
            && let Some(object) = self.object_target
            && (if item { pointer.telekinesis_chest(object) } else { pointer.object_telekinesis_live(object, world) })
        {
            return PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_OBJECT, unit_id: object.guid });
        }
        let dispatch = self.route(current_skill, pointer.identity(), |key| {
            if corpse && (self.world.is_none() || self.death_revision.is_none()
                || world.monsters.get(key.id).and_then(|unit| unit.death_revision()) != self.death_revision)
            {
                return false;
            }
            pointer.cast_position(world, key, corpse).is_some()
        });
        // Require a valid corpse before starting the cast and its sound. `D2R_CORPSE_NEEDS_TARGET=0`
        // restores the ground fallback.
        if corpse && corpse_needs_target() && matches!(dispatch, PointerDispatch::Cast(CastAim::Point { .. })) {
            return PointerDispatch::Ignore;
        }
        dispatch
    }

    /// move test driver (`cast_script` `c` entries): the death revision a window press would capture.
    pub fn with_death_revision(mut self, revision: Option<u64>) -> Self {
        self.death_revision = self.target.and(revision);
        self
    }

    /// The corpse a press is aimed at and the death revision captured with it (move approach).
    pub fn corpse_target(&self) -> Option<(crate::monster_view::ActorKey, Option<u64>)> {
        self.target.map(|key| (key, self.death_revision))
    }

    pub fn route_hold_repeat(
        self,
        gesture: PointerHoldGesture,
        eligible: impl Fn(crate::monster_view::ActorKey) -> bool,
    ) -> PointerDispatch {
        // A unit from a stale frame cannot fall through to its old ground position.
        if !gesture.kind.matches_repeat(&self) || !self.target.is_none_or(&eligible) {
            return PointerDispatch::Ignore;
        }
        self.route(Some(gesture.kind.skill()), Some(gesture.world), eligible)
    }

    pub fn route_active_repeat(
        self,
        hold: &ActiveFireBoltHold,
        pointer: &crate::world_pointer::PointerProducer,
        world: &crate::world::ClientWorld,
        corpse: bool,
    ) -> PointerDispatch {
        let gesture = hold.gesture;
        if is_vanilla(Some(gesture.kind.skill()), TELEKINESIS) {
            if self.hand != CastHand::Right || self.world != Some(gesture.world) || self.world != pointer.identity()
                || PointerHoldKind::from_press(&self) != Some(gesture.kind) || self.ground_item.is_some()
            {
                return PointerDispatch::Ignore;
            }
            if let Some(key) = self.object_target {
                let allowed = telekinesis_object_on() && if hold.chest_only_objects {
                    pointer.telekinesis_chest(key)
                } else {
                    pointer.object_telekinesis_live(key, world)
                };
                return if allowed {
                    PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_OBJECT, unit_id: key.guid })
                } else {
                    PointerDispatch::Ignore
                };
            }
        }
        self.route_hold_repeat_for_world(gesture, pointer, world, corpse)
    }

    pub fn route_hold_repeat_for_world(
        self,
        gesture: PointerHoldGesture,
        pointer: &crate::world_pointer::PointerProducer,
        world: &crate::world::ClientWorld,
        corpse: bool,
    ) -> PointerDispatch {
        if corpse && self.world.is_none() {
            return PointerDispatch::Ignore;
        }
        let eligible = |key: crate::monster_view::ActorKey| {
            if corpse
                && (self.death_revision.is_none()
                    || world.monsters.get(key.id).and_then(|unit| unit.death_revision()) != self.death_revision)
            {
                return false;
            }
            pointer.cast_position(world, key, corpse).is_some()
        };
        let dispatch = self.route_hold_repeat(gesture, eligible);
        if corpse && corpse_needs_target() && matches!(dispatch, PointerDispatch::Cast(CastAim::Point { .. })) {
            return PointerDispatch::Ignore;
        }
        dispatch
    }

    pub fn route(
        self,
        current_skill: Option<u16>,
        current_world: Option<crate::world_feed::WorldIdentity>,
        eligible: impl FnOnce(crate::monster_view::ActorKey) -> bool,
    ) -> PointerDispatch {
        self.route_with(current_skill, current_world, eligible, warlock_unit_skill)
    }

    fn route_with(
        self,
        current_skill: Option<u16>,
        current_world: Option<crate::world_feed::WorldIdentity>,
        eligible: impl FnOnce(crate::monster_view::ActorKey) -> bool,
        unit_only: impl Fn(u16) -> bool,
    ) -> PointerDispatch {
        if self.skill != current_skill || self.world != current_world {
            return PointerDispatch::Ignore;
        }
        if let Some(key) = self.target.filter(|key| eligible(*key)) {
            return PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: key.id.0 });
        }
        if is_vanilla(current_skill, TELEKINESIS) || (self.cast_on_ground && current_skill.is_some_and(unit_only)) {
            return PointerDispatch::Ignore;
        }
        if self.cast_on_ground {
            return self.ground.map_or(PointerDispatch::Ignore, |p| PointerDispatch::Cast(CastAim::Point { x: p.x, y: p.y }));
        }
        self.walk.map_or(PointerDispatch::Ignore, |(target, run)| PointerDispatch::Move(target, run))
    }
}

/// Why a cast is not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CastRefusal {
    /// No local player, position or skill list yet.
    NotInWorld,
    /// The server has not confirmed a skill for this hand.
    NoHandSkill,
    /// Not an own skill with a total level known above 0.
    NotKnown(u16),
    Passive(u16),
    /// A friendly aim with a skill or hand the installed `TargetAlly` / `TargetPet` rows do not allow, or a
    /// repeat (friendly presses are single).
    FriendlyTarget(u16),
    /// skills.txt `leftskill` is 0: the skill cannot be on the left hand.
    NotLeftSkill(u16),
    /// The point is farther than [`MAX_POINT_RANGE`] subtiles: the server would not use it.
    OutOfRange { distance: u32 },
    /// The published mana is below the cost (1/256 units).
    NoMana { mana: u32, cost256: i64 },
    /// The aimed unit is not in the client's registry (presentation target unknown).
    UnknownUnit(u32),
    /// In town, a skill with skills.txt `InTown` set to 0 plays the class refusal (0x18) without sending a cast.
    InTown(u16),
    WeaponEquipment(u16),
    /// A `scroll` skill (Town Portal or Identify, `srvdofunc` 113) needs a scroll or a book with remaining uses.
    /// Treat a missing quantity as zero because a character that never held one receives no 0x22.
    NoQuantity(u16),
    /// Skill delay (state 121) is active on the player for a delayed skill.
    SkillDelay(u16),
}

impl CastRefusal {
    /// Refusal sounds for town restrictions (0x18), insufficient mana (0x15) and empty books (0x13).
    pub fn voice(&self) -> Option<u16> {
        match self {
            Self::InTown(_) => Some(0x18),
            Self::NoMana { .. } => Some(0x15),
            Self::NoQuantity(_) => Some(0x13),
            _ => None,
        }
    }
}

/// The inputs the guard reads, from `ClientWorld`.
pub struct CastFacts<'a> {
    pub player: Option<u32>,
    pub position: Option<Position>,
    pub left_skill: Option<u16>,
    pub right_skill: Option<u16>,
    pub mana: Option<u32>,
    pub skills: &'a LocalSkills,
    /// Server position of a unit by (type, id); the registry's monsters.
    pub unit_at: &'a dyn Fn(u8, u32) -> Option<Position>,
    /// The confirmed level is a town level ([`town_level`]).
    pub in_town: bool,
    /// Hand skills a held item grants now (hard rank 0 entries of oskills, `Play::item_granted`): usable
    /// although the server sent no current bonus.
    pub granted: &'a [u16],
    /// The server confirmed skill delay (state 121) on the local player.
    pub skill_delay: bool,
    /// `[left, right]` hand currently holds an active equipped item
    /// charged skill with remaining charges > 0 (bypasses `NotKnown` and mana check).
    pub charged_hand: [bool; 2],
}

/// A checked cast: the command to write and its presentation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlannedCast {
    pub command: CastCommand,
    pub skill: u16,
    pub target_subtile: [f32; 2],
}

/// One sent cast, kept for the refusal attribution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SentCast {
    pub skill: u16,
    pub at_ms: u64,
}

#[derive(Debug, Default)]
pub struct CastGuard {
    costs: Option<SkillCosts>,
    last: Option<SentCast>,
    /// The last command written and when (the send layer's identical-packet drop).
    last_command: Option<(CastCommand, u64)>,
    /// The last held command written (one per [`HELD_FRAME_MS`]).
    last_held_ms: Option<u64>,
    /// The held cast's last refusal (logged once per change).
    held_refusal: Option<CastRefusal>,
    /// Held commands written since the held cast began (logged at its end).
    held_sent: u32,
    /// The mode gate of the last non-repeat command.
    mode_wait: Option<ModeWait>,
    /// Latest computed effective skill levels (from `skill_ui_bonus::levels`)
    /// so the current-mana guard enforces mana costs even when 0x21 bonus is stale or for item-granted o-skills.
    effective_levels: std::collections::BTreeMap<u16, u16>,
}

/// What one held frame does ([`CastGuard::plan_held`]).
#[derive(Clone, Debug, PartialEq)]
pub enum HeldPlan {
    /// Write this held command. `present`: a new cast to present (a non-repeat skill); else the repeat channel goes on.
    Send { planned: PlannedCast, present: bool },
    /// Nothing this frame (frame pacing, identical drop, busy, no aim).
    Wait,
    /// The guard refuses (first frame of this refusal only; later frames of the same refusal are `Wait`).
    Refused(CastRefusal),
}

/// The exact total level when the client knows it: hard rank plus a current bonus (no 0x21 = no bonus, HYPOTHESIS);
/// `None` when the bonus may be stale or the rank is not published.
/// Leap (132) and Leap Attack (143).
pub const LEAP: u16 = 132;
pub const LEAP_ATTACK: u16 = 143;
/// The take-off (the installed `*_leap_windup` clips: 8 samples at 30 Hz, 0.267 s) before the drawn flight.
pub const LEAP_LIFT_MS: u64 = 267;

/// Leap take-off defaults to frame 5 at 25 Hz (200 ms after the press). Landing timing is unconfirmed.
/// `D2R_LEAP_TAKEOFF_MS=0` or `off` uses the installed windup duration ([`LEAP_LIFT_MS`]). Other values
/// from 1 to 2000 specify milliseconds. The viewer reads the same setting.
pub const LEAP_TAKEOFF_MS: u64 = 200;
pub fn leap_lift_ms() -> u64 {
    match std::env::var("D2R_LEAP_TAKEOFF_MS").map(|v| v.trim().to_ascii_lowercase()) {
        Ok(v) if v == "0" || v == "off" => LEAP_LIFT_MS,
        Ok(v) => v.parse().ok().filter(|ms| (1..=2000).contains(ms)).unwrap_or(LEAP_TAKEOFF_MS),
        Err(_) => LEAP_TAKEOFF_MS,
    }
}

/// Predict the landing for presentation only. The server decides the final position. Leap clamps the aim
/// to the diminishing `dm12` range (Param1 to Param2, 8..30 subtiles in the installed row) using level 1
/// when unknown. Its free-cell adjustment is unresolved. Leap Attack uses [`leap_attack_landing`].
pub fn leap_landing(costs: Option<&SkillCosts>, skill: u16, origin: Position, aim: [f32; 2], level: Option<u8>) -> Position {
    let aim = Position { x: aim[0].round().clamp(0., 65535.) as u16, y: aim[1].round().clamp(0., 65535.) as u16 };
    if skill == LEAP_ATTACK && leap_attack_landing_on() {
        return leap_attack_landing(origin, aim);
    }
    if skill != LEAP {
        return aim;
    }
    let Some(row) = costs.and_then(|c| c.row(skill)).filter(|r| r.param2 > 0) else { return aim };
    let l = i64::from(level.unwrap_or(1).max(1));
    let range = (row.param1 + (row.param2 - row.param1) * (110 * l / (l + 6)) / 100).min(row.param2).max(1);
    leap_clamp(origin, aim, range)
}

/// Predict a Leap Attack landing beyond the target unit or cursor point. Add `(target - origin) * 2 / distance`
/// on each axis, truncating toward zero. Distance is half the shorter axis plus the longer axis. The single-step
/// path (type 9) uses charstats `RunVelocity << 8`. [`leap_attack_server_check`] checks reach and collision.
pub fn leap_attack_landing(origin: Position, target: Position) -> Position {
    let (tx, ty) = (i64::from(target.x), i64::from(target.y));
    let (dx, dy) = (tx - i64::from(origin.x), ty - i64::from(origin.y));
    let (ax, ay) = (dx.abs(), dy.abs());
    let distance = (ax.min(ay) + 2 * ax.max(ay)) / 2;
    if distance == 0 {
        return target;
    }
    // Divide before adding the target so negative offsets truncate toward zero.
    let axis = |t: i64, d: i64| (t + d * 2 / distance).clamp(0, 65535) as u16;
    Position { x: axis(tx, dx), y: axis(ty, dy) }
}

/// `D2R_LEAP_ATTACK_LANDING=0` draws the landing at the target.
pub fn leap_attack_landing_on() -> bool {
    std::env::var("D2R_LEAP_ATTACK_LANDING").map_or(true, |v| v.trim() != "0")
}

/// Reasons to suppress the predicted Leap Attack flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeapRefusal {
    /// The landing is at least 100 subtiles away on either axis.
    TooFar,
    /// The hero is in town. Landing in an adjacent town level remains unresolved.
    Town,
    /// No free player cell within the plan grid search limit.
    NoFreeCell,
    /// The plan grid blocks line of sight to the landing (mask 0x804).
    NoLineOfSight,
}

/// Check the predicted landing in plan grid cells (subtiles relative to the plan origin). Reject town starts
/// and deltas of 100 or more on either axis. Search from a blocked landing (player mask 0x1c09) for a free
/// cell and check its reach and line of sight (mask 0x804). Mark other known units with 0x1000. Omitting
/// the hero's own occupancy may affect nearby landings.
pub fn leap_attack_server_check(
    grid: &d2r_game::walkability::CollisionGrid,
    hero: [i64; 2],
    landing: [i64; 2],
    occupied: &std::collections::HashSet<(i64, i64)>,
    in_town: bool,
) -> Result<[i64; 2], LeapRefusal> {
    use d2r_game::teleport_rules::{free_cell, line_hit, FLYING_MASK};
    if in_town {
        return Err(LeapRefusal::Town);
    }
    let reach = |c: [i64; 2]| (c[0] - hero[0]).abs() < 100 && (c[1] - hero[1]).abs() < 100;
    if !reach(landing) {
        return Err(LeapRefusal::TooFar);
    }
    let mut g = grid.clone();
    for &(x, y) in occupied {
        g.or_bits(x, y, 0x1000);
    }
    let cell = free_cell(&g, landing).map_err(|_| LeapRefusal::NoFreeCell)?.0;
    if !reach(cell) {
        return Err(LeapRefusal::TooFar);
    }
    if line_hit(&g, hero, cell, FLYING_MASK).is_some() {
        return Err(LeapRefusal::NoLineOfSight);
    }
    Ok(cell)
}

/// `D2R_LEAP_ATTACK_CHECK=0` draws every flight at its computed landing.
pub fn leap_attack_check_on() -> bool {
    std::env::var("D2R_LEAP_ATTACK_CHECK").map_or(true, |v| v.trim() != "0")
}

/// Clamp the leap toward `aim` to `range` without searching for a free cell.
pub fn leap_clamp(origin: Position, aim: Position, range: i64) -> Position {
    let (ux, uy) = (i64::from(origin.x), i64::from(origin.y));
    let (dx, dy) = (i64::from(aim.x) - ux, i64::from(aim.y) - uy);
    // Use the longer axis plus half the shorter one, at least 1. Euclidean distance can overshoot off-axis.
    let (ax, ay) = (dx.abs(), dy.abs());
    let distance = ((ax.min(ay) + 2 * ax.max(ay)) / 2).max(1);
    if distance <= range {
        return aim;
    }
    let axis = |u: i64, d: i64| (u + range * d / distance).clamp(0, 65535) as u16;
    Position { x: axis(ux, dx), y: axis(uy, dy) }
}

pub fn exact_level(skills: &LocalSkills, skill: u16) -> Option<u8> {
    let s = skills.skill(skill)?;
    let HardRank::Known(hard) = s.hard else { return None };
    match s.bonus {
        Bonus::Unreported => Some(hard),
        Bonus::Reported { value, may_be_stale: false } => Some(hard.saturating_add(value)),
        Bonus::Reported { may_be_stale: true, .. } => None,
    }
}

/// Total level known above 0 (the 0x3C guard's `selectable_now`).
fn usable(skills: &LocalSkills, skill: u16) -> bool {
    skills.skill(skill).is_some_and(|s| matches!(s.hard, HardRank::Known(r) if r > 0) || matches!(s.bonus, Bonus::Reported { value, may_be_stale: false } if value > 0))
}

impl CastGuard {
    pub fn new(costs: Option<SkillCosts>) -> Self {
        Self { costs, ..Self::default() }
    }

    /// The same rank snapshot used for this cast's cost calculation.
    pub fn planned_level(&self, skill: u16) -> Option<u8> {
        self.effective_levels.get(&skill).and_then(|&v| u8::try_from(v).ok())
    }

    /// Update computed effective levels before planning a cast.
    pub fn set_effective_levels(&mut self, levels: std::collections::BTreeMap<u16, u16>) {
        self.effective_levels = levels;
    }

    pub fn is_whirlwind(&self, skill: u16) -> bool {
        self.costs.as_ref().map_or(skill == WHIRLWIND, |c| c.is_whirlwind(skill))
    }

    pub fn is_charge(&self, skill: u16) -> bool {
        self.costs.as_ref().map_or(skill == CHARGE, |c| c.row(skill).is_some_and(CostRow::is_charge))
    }

    pub fn weapon_skills(&self, items: &crate::live_items::LiveItems, switching: bool) -> WeaponSkillAvailability {
        weapon_skills(self.costs.as_ref(), items, switching)
    }

    /// skills.txt `repeat` of `skill` (false without the table).
    pub fn repeat(&self, skill: u16) -> bool {
        self.costs.as_ref().and_then(|c| c.row(skill)).is_some_and(|r| r.repeat)
    }

    pub fn row(&self, skill: u16) -> Option<&CostRow> {
        self.costs.as_ref().and_then(|c| c.row(skill))
    }

    pub fn delay_ticks(&self, skill: u16) -> u32 {
        self.row(skill).map_or(0, |r| r.delay_ticks)
    }

    pub fn has_delay(&self, skill: u16) -> bool {
        self.row(skill).is_some_and(|r| r.has_delay)
    }

    pub fn is_passive(&self, skill: u16) -> bool {
        self.row(skill).is_some_and(|r| r.passive)
    }

    pub fn allows_left_ground_hold(&self, skill: u16) -> bool {
        self.costs.as_ref().is_some_and(|costs| costs.allows_left_ground_hold(skill))
    }

    pub fn plan(&self, f: &CastFacts<'_>, hand: CastHand, aim: CastAim, stand: bool) -> Result<PlannedCast, CastRefusal> {
        self.plan_with(f, hand, aim, stand, CastRepeat::Press, false)
    }

    pub fn left_fire_ball_hold_available(&self) -> bool {
        self.fire_ball_hold_available(CastHand::Left)
    }

    /// The installed Fire Ball row allows a held cast on `hand` (the left hand also needs `leftskill`).
    pub fn fire_ball_hold_available(&self, hand: CastHand) -> bool {
        self.costs.as_ref().and_then(|costs| costs.row(FIRE_BALL))
            .is_some_and(|row| (hand == CastHand::Right || row.leftskill) && !row.passive && !row.repeat)
    }

    pub fn plan_pointer_hold(
        &self, f: &CastFacts<'_>, kind: PointerHoldKind, aim: CastAim, stand: bool, repeat: CastRepeat,
    ) -> Result<PlannedCast, CastRefusal> {
        self.plan_with(f, kind.hand(), aim, stand, repeat, kind.unit_bound().is_some())
    }

    /// The send layer: false when `command` is identical to the last command written less than
    /// [`IDENTICAL_DROP_MS`] ago (the original drops it).
    pub fn passes(&self, command: &CastCommand, now_ms: u64) -> bool {
        !self.last_command.is_some_and(|(c, at)| c == *command && now_ms.saturating_sub(at) < IDENTICAL_DROP_MS)
    }

    /// One held frame ([`HeldStep::Hold`]): the held command to write, if any (module note, step 5).
    pub fn plan_held(&mut self, f: &CastFacts<'_>, hand: CastHand, aim: Option<CastAim>, stand: bool, busy: bool, now_ms: u64) -> HeldPlan {
        // Mark a displayed cast every frame, even without an aim or after a refusal.
        let mode_wait = self.mode_waits(busy, now_ms);
        let Some(aim) = aim else { return HeldPlan::Wait };
        let skill = match hand { CastHand::Left => f.left_skill, CastHand::Right => f.right_skill };
        if skill.is_some_and(warlock_unit_skill) {
            return HeldPlan::Wait;
        }
        let planned = match self.plan_with(f, hand, aim, stand, CastRepeat::Held, false) {
            Ok(p) => p,
            Err(why) => {
                if self.held_refusal.as_ref() == Some(&why) {
                    return HeldPlan::Wait;
                }
                self.held_refusal = Some(why.clone());
                return HeldPlan::Refused(why);
            }
        };
        self.held_refusal = None;
        let repeat = self.repeat(planned.skill);
        let paced = self.last_held_ms.is_some_and(|at| now_ms.saturating_sub(at) < HELD_FRAME_MS);
        if (!repeat && busy) || paced || !self.passes(&planned.command, now_ms) || (!repeat && mode_wait) {
            return HeldPlan::Wait;
        }
        HeldPlan::Send { planned, present: !repeat }
    }

    /// Wait while the last non-repeat cast is busy. Until the host shows it, use [`HELD_FALLBACK_MS`] from send.
    fn mode_waits(&mut self, busy: bool, now_ms: u64) -> bool {
        let Some(w) = self.mode_wait.as_mut() else { return false };
        if busy {
            w.seen_busy = true;
        }
        busy || (!w.seen_busy && now_ms.saturating_sub(w.sent_ms) < HELD_FALLBACK_MS)
    }

    /// The held button went up: the number of held commands it wrote.
    pub fn held_end(&mut self) -> u32 {
        self.last_held_ms = None;
        self.held_refusal = None;
        std::mem::take(&mut self.held_sent)
    }

    fn plan_with(&self, f: &CastFacts<'_>, hand: CastHand, aim: CastAim, stand: bool, repeat: CastRepeat, bound_unit: bool) -> Result<PlannedCast, CastRefusal> {
        let (Some(_), Some(at)) = (f.player, f.position) else { return Err(CastRefusal::NotInWorld) };
        if !f.skills.list_received() {
            return Err(CastRefusal::NotInWorld);
        }
        let skill = match hand {
            CastHand::Left => f.left_skill,
            CastHand::Right => f.right_skill,
        }
        .ok_or(CastRefusal::NoHandSkill)?;
        // Attack (0) and the other generic rows are every unit's; class skills need a known level.
        let row = self.costs.as_ref().and_then(|c| c.row(skill));
        let charged = f.charged_hand[usize::from(hand == CastHand::Right)] && charged_cast_on();
        if skill != 0 && !charged && !usable(f.skills, skill) && !f.granted.contains(&skill) {
            return Err(CastRefusal::NotKnown(skill));
        }
        if row.is_some_and(|r| r.passive) {
            return Err(CastRefusal::Passive(skill));
        }
        if hand == CastHand::Left && skill != 0 && row.is_some_and(|r| !r.leftskill) {
            return Err(CastRefusal::NotLeftSkill(skill));
        }
        // No table: the server decides, as before.
        if f.in_town && row.is_some_and(|r| !r.intown) && town_gate_on() {
            return Err(CastRefusal::InTown(skill));
        }
        if row.is_some_and(|r| r.scroll)
            && f.skills.skill(skill).and_then(|s| s.quantity).unwrap_or(0) == 0
            && crate::ui::skill_use::no_quantity_is_zero()
        {
            return Err(CastRefusal::NoQuantity(skill));
        }
        if f.skill_delay && row.is_some_and(|r| r.has_delay) && skill_delay_on() {
            return Err(CastRefusal::SkillDelay(skill));
        }
        let (target, subtile) = match aim {
            CastAim::Friendly(friendly) => {
                if repeat != CastRepeat::Press || !friendly.allowed(self.costs.as_ref(), skill, hand) {
                    return Err(CastRefusal::FriendlyTarget(skill));
                }
                let (unit_type, unit_id) = friendly.unit();
                let p = (f.unit_at)(unit_type, unit_id).ok_or(CastRefusal::UnknownUnit(unit_id))?;
                (CastTarget::Unit { unit_type: u32::from(unit_type), unit_id }, p)
            }
            CastAim::Unit { unit_type, unit_id } => {
                let p = (f.unit_at)(unit_type, unit_id).ok_or(CastRefusal::UnknownUnit(unit_id))?;
                (CastTarget::Unit { unit_type: u32::from(unit_type), unit_id }, p)
            }
            CastAim::Point { x, y } => {
                let p = Position { x, y };
                (CastTarget::Point { x, y }, p)
            }
        };
        // The Classic left-unit press and hold handlers also bound the current target on each axis.
        if bound_unit || matches!(target, CastTarget::Point { .. }) {
            let distance = u32::from(at.x.abs_diff(subtile.x)).max(u32::from(at.y.abs_diff(subtile.y)));
            if distance > u32::from(MAX_POINT_RANGE) {
                return Err(CastRefusal::OutOfRange { distance });
            }
        }
        if !charged
            && let (Some(mana), Some(costs)) = (f.mana, self.costs.as_ref())
        {
            // enforce mana across ALL skills using the computed effective
            // level (hard rank + +all/+class/+tab/+single/+oskill/shrine bonuses) first, since 1.14d 0x94 only
            // carries hard ranks and does not send 0x21 for gear +skills (e.g. Fire Golem scales +10 mana/lvl).
            let level = self
                .effective_levels
                .get(&skill)
                .and_then(|&v| (v > 0).then(|| u8::try_from(v).unwrap_or(u8::MAX)))
                .or_else(|| exact_level(f.skills, skill))
                .or_else(|| {
                    f.skills.skill(skill).and_then(|s| match s.hard {
                        HardRank::Known(h) if h > 0 => Some(h),
                        _ => None,
                    })
                })
                .or_else(|| f.granted.contains(&skill).then_some(1));
            if let Some(level) = level {
                if let Some(cost256) = costs.cost256(skill, level) {
                    if (i64::from(mana) + 1) * 256 <= cost256 {
                        return Err(CastRefusal::NoMana { mana, cost256 });
                    }
                }
            }
            if let Some(row) = row.filter(|r| r.startmana > 0) {
                let start256 = row.startmana * 256;
                if (i64::from(mana) + 1) * 256 <= start256 {
                    return Err(CastRefusal::NoMana { mana, cost256: start256 });
                }
            }
        }
        let command = CastCommand { hand, repeat, target, stand: stand && matches!(target, CastTarget::Unit { .. }) };
        Ok(PlannedCast { command, skill, target_subtile: [f32::from(subtile.x), f32::from(subtile.y)] })
    }

    pub fn sent(&mut self, planned: &PlannedCast, now_ms: u64) {
        self.last = Some(SentCast { skill: planned.skill, at_ms: now_ms });
        self.last_command = Some((planned.command, now_ms));
        if planned.command.repeat == CastRepeat::Held {
            self.last_held_ms = Some(now_ms);
            self.held_sent += 1;
        }
        if !self.repeat(planned.skill) && held_gate_on() {
            self.mode_wait = Some(ModeWait { sent_ms: now_ms, seen_busy: false });
        }
    }

    /// A 0x5A event (`WorldEvent::GameMessage`): `CANTDOTHAT` soon after a cast send is that cast's refusal.
    pub fn on_game_message(&mut self, event_type: u8, now_ms: u64) -> Option<SentCast> {
        if event_type != d2_gs::item_commands::EVENT_CANT_DO_THAT {
            return None;
        }
        let last = self.last.filter(|s| now_ms.saturating_sub(s.at_ms) <= REFUSAL_WINDOW_MS)?;
        self.last = None;
        Some(last)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Play -> window
// ---------------------------------------------------------------------------------------------------------------

pub(crate) const WAR_CRY: u16 = 154;
/// The Barbarian casts with a local client ring: the warcries (skills.txt cltdofunc 25 + cltmissilea) and
/// the Leap / Leap Attack landing ring.
pub const WARCRY_RINGS: [u16; 8] = [130, 132, 138, 143, 146, 149, WAR_CRY, 155];

/// A sent War Cry's confirmed world and local skill assignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalWarCry {
    pub world: crate::world_feed::WorldIdentity,
    pub owner: crate::world::SkillOwner,
}

/// One presented local travel cue on its way back to the session's mixer.
#[cfg(feature = "world")]
#[derive(Clone, Copy, Debug)]
pub struct WarCryTravel {
    pub world: crate::world_feed::UnitOverlayWorld,
    pub owner: crate::world::SkillOwner,
    pub sound: &'static str,
    pub ground_hd: [f32; 2],
}

/// One presented cast for the world host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentedCast {
    pub skill: u32,
    pub target_subtile: [f32; 2],
    /// FCR derived from confirmed character inputs, when complete.
    pub faster_cast_rate: Option<u32>,
    pub held_fire_bolt: bool,
    pub local_war_cry: Option<LocalWarCry>,
}

type WriteKey = (crate::play::owner_whirlwind::OwnerScope, u64);
#[cfg(feature = "world")]
use d2r_render::world_frame::whirlwind::{Assignment, Edge, PoseReceipt, Resident, Write};

#[cfg(feature = "world")]
fn assignment(s: crate::play::owner_whirlwind::OwnerScope) -> Assignment {
    Assignment { connection: s.connection, world: s.world, player: s.player, assignment: s.assignment, placement: s.placement }
}

/// The local weapon and owner at the successful write, independent of when
/// the window drains the event and samples its next inventory snapshot.
#[cfg(feature = "world")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EchoSource {
    pub hero: crate::connected_movement::ConfirmedHero,
    pub assignment: u64,
    pub placement: u64,
    pub hands: Vec<(String, String)>,
}

#[cfg(feature = "world")]
impl EchoSource {
    pub fn hands(worn: &[(String, String)]) -> Vec<(String, String)> {
        let mut hands: Vec<_> = worn.iter().filter(|(_, slot)| matches!(slot.as_str(), "rarm" | "larm")).cloned().collect();
        hands.sort();
        hands
    }
}

#[cfg(feature = "world")]
#[derive(Clone, Debug)]
pub struct EchoTicket {
    pub source: EchoSource,
    pub revision: u64,
    pub sent: std::time::Instant,
    pub moving: bool,
}

#[derive(Clone, Debug)]
pub enum CastEvent {
    Cast(PresentedCast, #[cfg(feature = "world")] Option<(Write, Option<Resident>)>,
        #[cfg(feature = "world")] Option<Box<EchoTicket>>),
    #[cfg(feature = "world")]
    Pose(PoseReceipt),
    #[cfg(feature = "world")]
    Scope(Option<Assignment>),
}

#[derive(Debug, Default)]
struct FeedState {
    class: Option<u8>,
    casts: Vec<CastEvent>,
    #[cfg(feature = "world")]
    pose_scope: Option<Assignment>,
    #[cfg(feature = "world")]
    delivered_scope: Option<Assignment>,
    #[cfg(feature = "world")]
    fitted: Option<Resident>,
    #[cfg(feature = "world")]
    war_cry_travel: Vec<WarCryTravel>,
    fire_bolt_hold: Option<FireBoltHoldInput>,
    left_ground_hold: Option<LeftGroundHoldInput>,
    /// Window: the world is resident and the host draws the player avatar (`player_ready`).
    ready: bool,
    /// The level the ready world has taken in (its open or confirmed level).
    ready_level: Option<u16>,
    /// Script (`cast_script`): frame dumps the window writes from its next presented world frame.
    dumps: Vec<std::path::PathBuf>,
    /// `crate::state_fx`: skills whose state the server ended (their state overlays end).
    state_ends: Vec<u32>,
    /// The held repeat cast: its skill and the last sent held target (step 5); None when no button is held.
    held: Option<PresentedCast>,
    /// `crate::hydra`: the server's hydra unit facts since the window's last frame.
    hydra: Vec<crate::hydra::HydraFact>,
    /// `crate::hydra::skill_event`: the local player's server skill events (0xA3) since the last frame.
    skill_events: Vec<crate::hydra::SkillFact>,
    #[cfg(feature = "world")]
    druid: druid::Watch,
    /// Player item-effect casts since the window's last frame.
    #[cfg(feature = "world")]
    item_casts: Vec<d2r_render::world_frame::ItemCast>,
    /// Script (`cast_script` walk-out, test driver): the asked walk route (from, to; act subtiles) the window has
    /// not answered yet.
    route_ask: Option<([u16; 2], [u16; 2])>,
    /// Window: the last answered route, its target and points (empty: the host found none).
    route: Option<([u16; 2], Vec<[u16; 2]>)>,
    /// loadperf dynfix (test driver roof tour): (targetId, act subtile centre) of the loaded roof fade INSIDE boxes.
    roof_boxes: Vec<(String, (u16, u16), bool)>,
}

/// Hand-over from play to the window (as `world_feed::CommandInbox`: the latest-wins snapshot would lose casts).
#[derive(Clone, Debug, Default)]
pub struct CastFeed(Arc<Mutex<FeedState>>);

impl CastFeed {
    fn lock(&self) -> std::sync::MutexGuard<'_, FeedState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn publish_left_ground_hold(&self, input: Option<LeftGroundHoldInput>) {
        self.lock().left_ground_hold = input;
    }

    pub fn clear_left_ground_sample(&self) {
        if let Some(input) = self.lock().left_ground_hold.as_mut() {
            input.sample = None;
        }
    }

    pub fn left_ground_gesture(&self) -> Option<LeftGroundGesture> {
        self.lock().left_ground_hold.map(|input| input.gesture)
    }

    /// Outer None is a retired edge. Inner None is an active edge with no new frame to consume.
    pub fn take_left_ground_sample(&self, gesture: LeftGroundGesture) -> Option<Option<LeftGroundSample>> {
        self.lock().left_ground_hold.as_mut().filter(|input| input.gesture == gesture).map(|input| input.sample.take())
    }
    pub fn publish_fire_bolt_hold(&self, input: Option<FireBoltHoldInput>) {
        self.lock().fire_bolt_hold = input;
    }

    pub fn fire_bolt_gesture(&self) -> Option<PointerHoldGesture> {
        self.lock().fire_bolt_hold.map(|input| input.gesture)
    }

    pub fn clear_fire_bolt_aim(&self) {
        if let Some(input) = &mut self.lock().fire_bolt_hold {
            input.aim = None;
        }
    }

    pub fn has_fire_bolt_aim(&self, gesture: PointerHoldGesture) -> bool {
        self.lock().fire_bolt_hold.is_some_and(|input| input.gesture == gesture && input.aim.is_some())
    }

    pub fn fire_bolt_aim_stand(&self, gesture: PointerHoldGesture) -> bool {
        self.lock().fire_bolt_hold.is_some_and(|input| input.gesture == gesture && input.aim.is_some_and(|c| c.stand))
    }

    pub fn take_fire_bolt_aim(&self, gesture: PointerHoldGesture) -> Option<PointerCast> {
        let mut state = self.lock();
        let input = state.fire_bolt_hold.as_mut().filter(|input| input.gesture == gesture)?;
        input.aim.take()
    }

    /// Play: the confirmed class of the local player (0x59).
    pub fn set_class(&self, class: Option<u8>) {
        self.lock().class = class;
    }
    pub fn push(&self, cast: PresentedCast) {
        self.push_written(cast, None, #[cfg(feature = "world")] None, #[cfg(feature = "world")] None);
    }

    #[cfg(feature = "world")]
    pub fn fitted_at_press(&self) -> Option<Resident> {
        self.lock().fitted
    }

    pub fn push_written(&self, cast: PresentedCast, key: Option<WriteKey>,
        #[cfg(feature = "world")] original: Option<Resident>,
        #[cfg(feature = "world")] echo: Option<EchoTicket>,
    ) {
        let mut s = self.lock();
        #[cfg(feature = "world")]
        let ticket = key.map(|(owner, ordinal)| {
            let write = Write { owner: assignment(owner), ordinal };
            (write, original.filter(|r| r.owner == write.owner))
        });
        #[cfg(not(feature = "world"))]
        let _ = key;
        s.casts.push(CastEvent::Cast(cast, #[cfg(feature = "world")] ticket, #[cfg(feature = "world")] echo.map(Box::new)));
    }

    #[cfg(feature = "world")]
    pub fn pose_edge(&self, (owner, ordinal): WriteKey, at: u64, edge: Edge) {
        let write = Write { owner: assignment(owner), ordinal };
        self.lock().casts.push(CastEvent::Pose(PoseReceipt { write, ordinal: at, edge }));
    }

    #[cfg(feature = "world")]
    pub fn set_pose_scope(&self, owner: Option<crate::play::owner_whirlwind::OwnerScope>) {
        let mut s = self.lock();
        let next = owner.map(assignment);
        if s.pose_scope != next {
            s.fitted = None;
            s.pose_scope = next;
            s.casts.push(CastEvent::Scope(next));
        }
    }

    #[cfg(feature = "world")]
    pub fn publish_fitted(&self, local: Option<Resident>) {
        let mut s = self.lock();
        s.fitted = local.filter(|r| Some(r.owner) == s.pose_scope);
    }

    #[cfg(feature = "world")]
    pub fn take_ordered(&self) -> (Option<u8>, Option<Assignment>, Vec<CastEvent>) {
        let mut s = self.lock();
        let previous = s.delivered_scope;
        s.delivered_scope = s.pose_scope;
        (s.class, previous, std::mem::take(&mut s.casts))
    }

    /// Take ordinary casts from the feed when no renderer consumes owner events.
    pub fn take(&self) -> (Option<u8>, Vec<PresentedCast>) {
        let mut s = self.lock();
        #[cfg(feature = "world")]
        { s.delivered_scope = s.pose_scope; }
        let casts = s.casts.drain(..).filter_map(|event| match event {
            CastEvent::Cast(cast, ..) => Some(cast),
            #[cfg(feature = "world")]
            CastEvent::Pose(_) | CastEvent::Scope(_) => None,
        }).collect();
        (s.class, casts)
    }
    /// Window: a world frame presented an admitted local travel release (also under the loading cover, see
    /// [`covered_travel_on`]).
    #[cfg(feature = "world")]
    pub fn push_war_cry_travel(&self, cue: WarCryTravel) {
        let mut state = self.lock();
        let queue = &mut state.war_cry_travel;
        if queue.len() == 4096 {
            queue.remove(0);
        }
        queue.push(cue);
    }

    /// Play: take each cue once and discard entries belonging to an earlier world or assignment.
    #[cfg(feature = "world")]
    pub fn take_war_cry_travel(
        &self,
        world: Option<crate::world_feed::UnitOverlayWorld>,
        owner: Option<crate::world::SkillOwner>,
    ) -> Vec<WarCryTravel> {
        let mut queue = std::mem::take(&mut self.lock().war_cry_travel);
        queue.retain(|cue| Some(cue.world) == world && Some(cue.owner) == owner);
        queue
    }

    /// Window: whether the world is resident and the avatar drawn.
    pub fn set_ready(&self, ready: bool) {
        self.lock().ready = ready;
    }
    pub fn ready(&self) -> bool {
        self.lock().ready
    }
    /// Window, the level the ready world has taken in (None: not ready).
    pub fn set_ready_level(&self, level: Option<u16>) {
        self.lock().ready_level = level;
    }
    pub fn ready_level(&self) -> Option<u16> {
        self.lock().ready_level
    }
    /// Script: dump the next presented world frame to `path` (PNG).
    pub fn dump(&self, path: std::path::PathBuf) {
        self.lock().dumps.push(path);
    }
    /// Play (`crate::state_fx`): the server ended the state of `skill`.
    pub fn push_state_end(&self, skill: u32) {
        self.lock().state_ends.push(skill);
    }
    /// Play: the held repeat cast (step 5), None when it ended.
    pub fn set_held(&self, held: Option<PresentedCast>) {
        self.lock().held = held;
    }
    /// Window: the held repeat cast, every frame.
    pub fn held(&self) -> Option<PresentedCast> {
        self.lock().held
    }
    /// Play (`crate::hydra`): a server hydra unit fact.
    pub fn push_hydra(&self, fact: crate::hydra::HydraFact) {
        self.lock().hydra.push(fact);
    }
    /// Play: a server skill event of the local player (0xA3).
    pub fn push_skill_event(&self, fact: crate::hydra::SkillFact) {
        self.lock().skill_events.push(fact);
    }
    /// Window: the skill events since the last call, oldest first.
    pub fn take_skill_events(&self) -> Vec<crate::hydra::SkillFact> {
        std::mem::take(&mut self.lock().skill_events)
    }
    /// Window: the hydra unit facts since the last call, oldest first.
    pub fn take_hydra(&self) -> Vec<crate::hydra::HydraFact> {
        std::mem::take(&mut self.lock().hydra)
    }
    /// Window: the state ends since the last call, oldest first.
    pub fn take_state_ends(&self) -> Vec<u32> {
        std::mem::take(&mut self.lock().state_ends)
    }
    /// Window: the dumps asked since the last call.
    pub fn take_dumps(&self) -> Vec<std::path::PathBuf> {
        std::mem::take(&mut self.lock().dumps)
    }
    /// Script: ask the window for a walk route (the latest ask wins).
    pub fn ask_route(&self, from: [u16; 2], to: [u16; 2]) {
        self.lock().route_ask = Some((from, to));
    }
    /// Window: the pending route ask.
    pub fn take_route_ask(&self) -> Option<([u16; 2], [u16; 2])> {
        self.lock().route_ask.take()
    }
    /// Window: the answer to a route ask toward `to`.
    pub fn set_route(&self, to: [u16; 2], points: Vec<[u16; 2]>) {
        self.lock().route = Some((to, points));
    }
    /// Window (test driver roof tour): the loaded roof fade INSIDE boxes (targetId, act subtile centre, INSIDE now).
    pub fn set_roof_boxes(&self, boxes: Vec<(String, (u16, u16), bool)>) {
        self.lock().roof_boxes = boxes;
    }
    /// Script (test driver roof tour): the last published roof fade INSIDE boxes.
    pub fn roof_boxes(&self) -> Vec<(String, (u16, u16), bool)> {
        self.lock().roof_boxes.clone()
    }
    /// Script: the last answered route and whether an ask is still pending.
    pub fn route(&self) -> (Option<([u16; 2], Vec<[u16; 2]>)>, bool) {
        let s = self.lock();
        (s.route.clone(), s.route_ask.is_some())
    }
}

#[cfg(test)]
mod tests {
    //! Authored skills.txt rows: the installed Sorceress values of Fire Bolt 36, Warmth 37, Inferno 41, Teleport 54 and
    //! Frozen Orb 64 (host 3.3.93847, read 2026-11-28), at their row index; other rows blank.
    use super::*;
    use crate::monster_view::ViewPan;

    #[test]
    fn leap_attack_lands_past_the_target_like_the_server() {
        let at = |x, y| Position { x, y };
        // Axis-aligned: distance = longer axis; 2 subtiles past the target.
        assert_eq!(leap_attack_landing(at(100, 100), at(110, 100)), at(112, 100));
        assert_eq!(leap_attack_landing(at(100, 100), at(100, 90)), at(100, 88));
        // Diagonal: distance (a + 2a) / 2; (10 * 2) / 15 = 1 per axis.
        assert_eq!(leap_attack_landing(at(100, 100), at(110, 110)), at(111, 111));
        // Toward smaller coordinates the division truncates toward zero, as in C.
        assert_eq!(leap_attack_landing(at(100, 100), at(90, 95)), at(89, 95));
        // No range cap for this aim. The distance is (48 + 110) / 2 = 79.
        assert_eq!(leap_attack_landing(at(4734, 5270), at(4686, 5215)), at(4685, 5214));
        // Same cell: the target.
        assert_eq!(leap_attack_landing(at(100, 100), at(100, 100)), at(100, 100));
        // leap_landing routes Leap Attack through it; Leap keeps its range clamp.
        assert_eq!(leap_landing(None, LEAP_ATTACK, at(100, 100), [110., 100.], Some(20)), at(112, 100));
        assert_eq!(leap_landing(None, LEAP, at(100, 100), [110., 100.], Some(20)), at(110, 100));
    }

    #[test]
    fn leap_attack_checks_like_the_server() {
        use std::collections::HashSet;
        // A 200 x 200 known open grid; a wall column at x = 50 (rows 0..=120, 0x0001 | 0x0004) and a door-bit
        // pillar (0x0800) at (20, 60).
        let (w, h) = (200u32, 200u32);
        let mut flags = vec![0u16; (w * h) as usize];
        for y in 0..=120 {
            flags[(y * w + 50) as usize] = 0x0001 | 0x0004;
        }
        flags[(60 * w + 20) as usize] = 0x0800;
        let grid = d2r_game::walkability::CollisionGrid { width: w, height: h, flags, known: vec![1; (w * h) as usize], sha256: String::new() };
        let none = HashSet::new();
        // An open landing in reach and in sight stays.
        assert_eq!(leap_attack_server_check(&grid, [10, 10], [30, 10], &none, false), Ok([30, 10]));
        // Town starts are refused.
        assert_eq!(leap_attack_server_check(&grid, [10, 10], [30, 10], &none, true), Err(LeapRefusal::Town));
        // A delta of 100 or more on either axis fails. A delta of 99 passes.
        assert_eq!(leap_attack_server_check(&grid, [10, 150], [110, 150], &none, false), Err(LeapRefusal::TooFar));
        assert_eq!(leap_attack_server_check(&grid, [10, 150], [109, 150], &none, false), Ok([109, 150]));
        // Behind the wall (0x0004 is in the 0x0804 sight mask): refused.
        assert_eq!(leap_attack_server_check(&grid, [40, 100], [60, 100], &none, false), Err(LeapRefusal::NoLineOfSight));
        // A landing whose cross touches the pillar moves to the nearest free cell of the first ring, searched from
        // the landing, here away from the pillar.
        let moved = leap_attack_server_check(&grid, [30, 60], [21, 60], &none, false).unwrap();
        assert_eq!((moved[0] - 21).abs().max((moved[1] - 60).abs()), 1, "ring 1: {moved:?}");
        assert!(grid.player_walkable_cell(moved[0], moved[1]), "{moved:?}");
        // The pillar between the hero and the landing: no line of sight (0x0800).
        assert_eq!(leap_attack_server_check(&grid, [10, 60], [30, 60], &none, false), Err(LeapRefusal::NoLineOfSight));
        // A monster's presence (0x1000) on the landing moves it; on the path it does not block sight.
        let on_landing: HashSet<(i64, i64)> = [(30, 30)].into();
        let moved = leap_attack_server_check(&grid, [10, 30], [30, 30], &on_landing, false).unwrap();
        assert_ne!(moved, [30, 30]);
        let on_path: HashSet<(i64, i64)> = [(20, 30)].into();
        assert_eq!(leap_attack_server_check(&grid, [10, 30], [30, 30], &on_path, false), Ok([30, 30]));
        // Unknown cells (outside the prepared levels) count as blocking sight (HYPOTHESIS of line_hit).
        let mut dark = grid.clone();
        dark.known[(90 * w + 20) as usize] = 0;
        assert_eq!(leap_attack_server_check(&dark, [10, 90], [30, 90], &none, false), Err(LeapRefusal::NoLineOfSight));
    }

    fn costs() -> SkillCosts {
        let mut t = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\tTargetableOnly\n");
        let rows: HashMap<u16, &str> = [
            (0, "1\t\t\t\t\t\t\t\t1"),
            (36, "1\t1\t7\t5\t0\t\t\t"),
            (37, "0\t0\t8\t0\t0\t1\t\t1"),
            (40, "0\t1\t8\t7\t1\t\t\t1"),
            (41, "1\t0\t2\t24\t1\t\t1\t"),
            (54, "0\t1\t8\t24\t-1\t\t\t"),
            (64, "1\t1\t7\t50\t1\t\t\t"),
        ]
        .into_iter()
        .collect();
        for i in 0..=64u16 {
            t.push_str(&format!("s{i}\t{i}\t{}\n", rows.get(&i).copied().unwrap_or("\t\t\t\t\t\t\t")));
        }
        SkillCosts::parse(&t).unwrap()
    }

    /// The room under the hero determines town status even when nearby rooms include the Blood Moor
    /// north of the stash.
    #[test]
    fn the_room_under_the_hero_decides_town_north_and_south_of_the_stash() {
        // 8-tile rooms: town (level 1) at x 856..880 / y 896..928, Blood Moor (level 2) north of it at y 888.
        let mut rooms = Vec::new();
        for x in (856u16..=880).step_by(8) {
            rooms.push((2u8, x, 888u16));
            for y in (896u16..=928).step_by(8) {
                rooms.push((1u8, x, y));
            }
        }
        let sub = |tx: u16, ty: u16| Some((tx * 5 + 2, ty * 5 + 2));
        // The near set: the rooms within one room of the hero's room row.
        let near = |ty: u16| -> Vec<(u8, u16, u16)> {
            let row = ty - ty % 8;
            rooms.iter().copied().filter(|r| r.2 + 8 >= row && r.2 <= row + 8).collect()
        };
        let single = |set: &[(u8, u16, u16)]| {
            let l = set[0].0;
            set.iter().all(|r| r.0 == l).then_some(u16::from(l))
        };
        // The stash at tile (868, 904): north of it (y 897) the near set is mixed, south (y 920) town only.
        let (north, south) = (near(897), near(920));
        assert_eq!((single(&north), single(&south)), (None, Some(1)), "the old rule: north unknown (usable), south town");
        assert_eq!(hero_level_of(&north, sub(868, 897), single(&north)), Some(1), "north of the stash: town");
        assert_eq!(hero_level_of(&south, sub(868, 920), single(&south)), Some(1), "south of the stash: town");
        assert_eq!(hero_level_of(&north, sub(868, 890), single(&north)), Some(2), "in the Blood Moor row: not town");
        assert_eq!(hero_level_of(&south, None, single(&south)), Some(1), "no position: the single level");
        assert_eq!(hero_level_of(&north, None, single(&north)), None);
        // The cast gate refuses a town skill north of the stash too.
        let g = CastGuard::new(Some(costs()));
        let skills = skills_with(&[(64, 20)]);
        let monster_at = |_: u8, _: u32| None;
        let in_town = hero_level_of(&north, sub(868, 897), single(&north)).is_some_and(town_level);
        let facts = CastFacts { player: Some(2), position: Some(Position { x: 868 * 5, y: 897 * 5 }), left_skill: None, right_skill: Some(64), mana: Some(500), skills: &skills, unit_at: &monster_at, in_town, granted: &[], skill_delay: false, charged_hand: [false; 2] };
        assert_eq!(g.plan(&facts, CastHand::Right, CastAim::Point { x: 868 * 5 + 10, y: 897 * 5 }, false), Err(CastRefusal::InTown(64)));
    }

    /// Model arrival at the Frigid Highlands waypoint (111) with nearby rooms in levels 110 and 112.
    /// The hero's room gives 111 even when the set has no single level. Staying in town (109) must leave
    /// the travel pending. The off switch keeps the single-level rule.
    #[test]
    fn arrival_level_is_the_heros_room_at_the_frigid_waypoint_regress() {
        let rooms = [(110u8, 744u16, 1016u16), (111, 752, 1016), (112, 752, 1008), (111, 760, 1016)];
        let single = None;
        let at = Some((3778u16, 5108u16));
        assert_eq!(arrival_level_of(&rooms, at, single, true), Some(111), "hero room: arrived at 111");
        assert_eq!(arrival_level_of(&rooms, at, single, false), None, "former single-level rule: unknown");
        let town = [(109u8, 1016u16, 1008u16), (109, 1024, 1008)];
        assert_eq!(arrival_level_of(&town, Some((5114, 5069)), Some(109), true), Some(109), "still in Harrogath");
        assert_eq!(arrival_level_of(&rooms, None, single, true), None, "no position yet: unknown");
    }

    /// Town restrictions refuse a skill without skills.txt `InTown` with the
    /// "not in town" line in the five town levels; Frozen Armor 40 (`InTown` 1) is sent. The refusal plays the classic
    /// voice event; a mana refusal plays "need mana".
    #[test]
    fn town_levels_refuse_skills_without_intown() {
        let c = costs();
        assert!(c.row(40).unwrap().intown && !c.row(64).unwrap().intown);
        assert!(TOWN_LEVELS.iter().all(|&l| town_level(l)) && !town_level(2) && !town_level(39));
        let g = CastGuard::new(Some(c));
        let skills = skills_with(&[(40, 10), (64, 20)]);
        let monster_at = |_: u8, _: u32| None;
        let facts = |right, in_town| CastFacts { player: Some(2), position: Some(Position { x: 5000, y: 5100 }), left_skill: None, right_skill: right, mana: Some(500), skills: &skills, unit_at: &monster_at, in_town, granted: &[], skill_delay: false, charged_hand: [false; 2] };
        let at = CastAim::Point { x: 5010, y: 5100 };
        assert_eq!(g.plan(&facts(Some(64), true), CastHand::Right, at, false), Err(CastRefusal::InTown(64)));
        assert_eq!(CastRefusal::InTown(64).voice(), Some(0x18));
        assert!(g.plan(&facts(Some(40), true), CastHand::Right, at, false).is_ok(), "Frozen Armor is usable in town");
        assert!(g.plan(&facts(Some(64), false), CastHand::Right, at, false).is_ok(), "out of town");
        assert_eq!(CastRefusal::NoMana { mana: 1, cost256: 6400 }.voice(), Some(0x15));
    }

    /// Town Portal requires a tome or scroll. No 0x22 (never held one) and a 0x22
    /// of 0 refuse; a 0x22 above 0 casts; a row without `scroll` ignores the quantity.
    #[test]
    fn book_skills_without_uses_are_refused() {
        let mut t = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\tscroll\n");
        for i in 0..=220u16 {
            let scroll = if i == 220 { "1" } else { "" };
            t.push_str(&format!("s{i}\t{i}\t\t\t\t\t\t\t\t\t{scroll}\n"));
        }
        let c = SkillCosts::parse(&t).unwrap();
        assert!(c.row(220).unwrap().scroll && !c.row(64).unwrap().scroll);
        let g = CastGuard::new(Some(c));
        let mut skills = skills_with(&[(220, 1), (64, 1)]);
        let monster_at = |_: u8, _: u32| None;
        let at = CastAim::Point { x: 5010, y: 5100 };
        let plan = |skills: &LocalSkills, right| {
            let f = CastFacts { player: Some(2), position: Some(Position { x: 5000, y: 5100 }), left_skill: None, right_skill: Some(right), mana: Some(500), skills, unit_at: &monster_at, in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2] };
            g.plan(&f, CastHand::Right, at, false)
        };
        assert_eq!(plan(&skills, 220), Err(CastRefusal::NoQuantity(220)), "never held a tome");
        assert!(plan(&skills, 64).is_ok(), "not a scroll skill");
        let me = 2;
        skills.on_packet(&d2_gs::skill_packets::SkillPacket::Quantity { unit_type: 0, unit_id: me, skill: 220, quantity: 3, corpse: false });
        assert!(plan(&skills, 220).is_ok(), "3 charges");
        skills.on_packet(&d2_gs::skill_packets::SkillPacket::Quantity { unit_type: 0, unit_id: me, skill: 220, quantity: 0, corpse: false });
        assert_eq!(plan(&skills, 220), Err(CastRefusal::NoQuantity(220)), "empty tome");
        assert_eq!(CastRefusal::NoQuantity(220).voice(), Some(0x13));
    }

    /// Force Move held (E): a left press on a monster or with Shift is no cast (the movement lane walks to the
    /// cursor); the right skill still casts; without the key the same press attacks.
    #[test]
    fn force_move_turns_a_left_press_into_a_move() {
        let ground = Some([5000, 5000]);
        let unit = CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: 9 };
        let left = CastPress { left: true, free: true, ..CastPress::default() };
        assert_eq!(press_cast(left, Some(9), ground), Some((CastHand::Left, unit, false)));
        let forced = CastPress { force_move: true, ..left };
        assert_eq!(press_cast(forced, Some(9), ground), None, "a press on a monster is a move");
        assert_eq!(press_cast(CastPress { shift: true, ..forced }, Some(9), ground), None);
        assert_eq!(press_cast(CastPress { shift: true, ..forced }, None, ground), None, "Shift + Force Move: no attack in place");
        let right = CastPress { right: true, free: true, force_move: true, ..CastPress::default() };
        assert_eq!(press_cast(right, Some(9), ground), Some((CastHand::Right, unit, false)), "the right skill still casts");

    }

    /// OS key resync and focus loss both recover a missed Quick Cast key release through `held_key`.
    #[test]
    fn a_lost_quick_cast_key_release_is_recovered() {
        use crate::presentation::SkillSide;
        use crate::ui::quick_cast::{QuickCast, Select};
        let mut q = QuickCast::default();
        assert_eq!(q.held_key(), None);
        let now = std::time::Instant::now();
        let _ = q.press(0x44, Select { side: SkillSide::Left, skill: 36, source: None }, (Some(36), None), now);
        assert_eq!(q.held_key(), Some(0x44));
        q.key(0x59, false); // a release reported as another key
        assert_eq!(q.held_key(), Some(0x44), "still held");
        q.key(0x44, false); // the resync (OS reports 0x44 up)
        assert_eq!(q.held_key(), None);
    }

    #[test]
    fn mana_costs_follow_the_classic_formula() {
        let c = costs();
        assert_eq!(c.cost256(36, 1), Some(640), "Fire Bolt 2.5 mana");
        assert_eq!(c.cost256(64, 1), Some(50 << 7), "Frozen Orb 25 mana");
        assert_eq!(c.cost256(64, 3), Some(52 << 7));
        assert_eq!(c.cost256(41, 1), Some(96), "Inferno 24 << 2: 0.375 mana per repeat, minmana 0");
        assert_eq!(c.cost256(54, 1), Some(24 << 8), "Teleport 24");
        assert_eq!(c.cost256(54, 20), Some(5 << 8), "Teleport falls by 1 a level");
        assert_eq!(c.cost256(54, 30), Some(256), "never below minmana 1");
        assert!(c.row(36).unwrap().leftskill && !c.row(54).unwrap().leftskill && c.row(37).unwrap().passive);
        assert!(c.row(41).unwrap().repeat && !c.row(36).unwrap().repeat, "Inferno is the repeat skill");
        assert!(SkillCosts::parse("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\na\t3\t\t\t\t\t\t\t\n").is_err(), "*Id must be the row");
    }

    #[test]
    fn presses_choose_the_hand_and_the_aim() {
        let free = CastPress { free: true, ..CastPress::default() };
        let r = CastPress { right: true, ..free };
        let l = CastPress { left: true, ..free };
        let unit = CastAim::Unit { unit_type: 1, unit_id: 9 };
        let point = CastAim::Point { x: 10, y: 20 };
        assert_eq!(press_cast(r, Some(9), Some([10, 20])), Some((CastHand::Right, unit, false)));
        assert_eq!(press_cast(r, None, Some([10, 20])), Some((CastHand::Right, point, false)));
        assert_eq!(press_cast(CastPress { shift: true, ..r }, Some(9), None), Some((CastHand::Right, unit, true)));
        assert_eq!(press_cast(l, Some(9), Some([10, 20])), Some((CastHand::Left, unit, false)));
        assert_eq!(press_cast(l, None, Some([10, 20])), None, "a left press on the ground walks (clientmove)");
        assert_eq!(press_cast(CastPress { shift: true, ..l }, None, Some([10, 20])), Some((CastHand::Left, point, true)));
        assert_eq!(press_cast(CastPress { left_taken: true, ..l }, Some(9), None), None);
        assert_eq!(press_cast(CastPress { free: false, ..r }, Some(9), None), None);
        assert_eq!(press_cast(free, Some(9), Some([1, 1])), None);
    }

    #[test]
    fn the_ground_point_inverts_the_gameplay_projection() {
        let view = GameplayView::new(Some(Position { x: 5000, y: 5100 }), [1920., 1080.], ViewPan::Closed).unwrap();
        for s in [[5000., 5100.], [5007., 5100.], [4990., 5112.], [5031., 5077.]] {
            let p = view.project(s, 0.).unwrap();
            let back = ground_subtile(&view, p).unwrap();
            assert!((back[0] - s[0]).abs() < 1e-3 && (back[1] - s[1]).abs() < 1e-3, "{s:?} -> {p:?} -> {back:?}");
            assert_eq!(ground_point(&view, p), Some([s[0] as u16, s[1] as u16]));
        }
    }

    fn skills_with(entries: &[(u16, u8)]) -> LocalSkills {
        // 0x94 skill list: [0x94, count, player id u32, (skill u16, level u8) * count]
        let mut b = vec![0x94, entries.len() as u8, 2, 0, 0, 0];
        for (s, l) in entries {
            b.extend(s.to_le_bytes());
            b.push(*l);
        }
        let (packet, _) = d2_gs::d2gs::decode_world(&b).unwrap().unwrap();
        let mut skills = LocalSkills::new();
        skills.set_player(2, 1);
        if let d2_gs::d2gs::WorldEvent::Skill(p) = packet {
            skills.on_packet(&p);
        } else {
            panic!("{packet:?}");
        }
        skills
    }

    #[test]
    #[ignore = "reads the installed Fire Ball skill row (D2R_GAME_FILES)"]
    fn fire_ball47_right_unit_guard_checks_each_press_and_repeat() {
        use crate::monster_view::ActorKey;
        use d2_gs::monsters::ServerUnitId;

        d2r_assets::gamefiles::require();
        let installed = active_skill_costs().expect("installed skills.txt");
        assert!(installed.cost256(FIRE_BALL, 1).unwrap() > 256);
        let guard = CastGuard::new(Some(installed.clone()));
        let skills = skills_with(&[(FIRE_BALL, 1)]);
        let key = ActorKey { id: ServerUnitId(17), spawn: 2 };
        let origin = Position { x: 100, y: 200 };
        let pos = std::cell::Cell::new(Some(Position { x: 150, y: 250 }));
        let unit_at = |unit_type, id| if (unit_type, id) == (UNIT_MONSTER, key.id.0) { pos.get() } else { None };
        let aim = CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: key.id.0 };
        for stand in [false, true] {
            let press = PointerCast::press(CastPress { free: true, right: true, shift: stand, ..Default::default() },
                Some(key), Some(origin), Some(FIRE_BALL), None, None).unwrap();
            let kind = PointerHoldKind::from_press_with(&press, false).expect("right Fire Ball unit kind");
            for repeat in [CastRepeat::Press, CastRepeat::Held] {
                let mut facts = CastFacts {
                    player: Some(2), position: Some(origin), left_skill: None, right_skill: Some(FIRE_BALL),
                    mana: Some(90), skills: &skills, unit_at: &unit_at, in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2],
                };
                pos.set(Some(Position { x: 150, y: 250 }));
                let plan = guard.plan_pointer_hold(&facts, kind, aim, stand, repeat).unwrap();
                let opcode = match (stand, repeat) {
                    (false, CastRepeat::Press) => 0x0d,
                    (true, CastRepeat::Press) => 0x0e,
                    (false, CastRepeat::Held) => 0x10,
                    (true, CastRepeat::Held) => 0x11,
                };
                assert_eq!((plan.skill, plan.command.opcode(), facts.mana), (FIRE_BALL, opcode, Some(90)));
                for far in [Position { x: 49, y: 250 }, Position { x: 150, y: 251 }] {
                    pos.set(Some(far));
                    assert_eq!(guard.plan_pointer_hold(&facts, kind, aim, stand, repeat),
                        Err(CastRefusal::OutOfRange { distance: 51 }));
                }
                pos.set(None);
                assert_eq!(guard.plan_pointer_hold(&facts, kind, aim, stand, repeat), Err(CastRefusal::UnknownUnit(17)));
                pos.set(Some(origin));
                facts.mana = Some(0);
                assert!(matches!(guard.plan_pointer_hold(&facts, kind, aim, stand, repeat),
                    Err(CastRefusal::NoMana { mana: 0, .. })));
                facts.mana = Some(90);
                facts.in_town = true;
                assert_eq!(guard.plan_pointer_hold(&facts, kind, aim, stand, repeat), Err(CastRefusal::InTown(47)));
            }
        }
    }

    #[test]
    fn left_fire_ball_shift_hold_keeps_its_unit_without_the_generic_hold() {
        use crate::monster_view::ActorKey;
        use d2_gs::monsters::ServerUnitId;

        let key = ActorKey { id: ServerUnitId(17), spawn: 2 };
        let ground = Some(Position { x: 100, y: 200 });
        let press = |shift, target| PointerCast::press(CastPress { free: true, left: true, shift, ..Default::default() },
            target, ground, Some(FIRE_BALL), None, None).unwrap();
        for all_skills_hold in [false, true] {
            let plain = PointerHoldKind::from_press_with(&press(false, Some(key)), all_skills_hold).unwrap();
            assert_eq!(plain, PointerHoldKind::LeftFireBall { target: key, stand: false });
            assert_eq!(plain.unit_bound(), Some(key));
        }
        let shift = press(true, Some(key));
        assert_eq!((shift.stand, shift.target), (true, Some(key)));
        let off = PointerHoldKind::from_press_with(&shift, false).unwrap();
        assert_eq!(off, PointerHoldKind::LeftFireBall { target: key, stand: true });
        assert_eq!((off.unit_bound(), off.hand(), off.skill()), (Some(key), CastHand::Left, FIRE_BALL));
        assert!(off.matches_shift(true) && !off.matches_shift(false), "Shift up ends the stand-still hold");
        assert_eq!(PointerHoldKind::from_press_with(&shift, true),
            Some(PointerHoldKind::LeftGeneric { skill: FIRE_BALL, target: None, stand: true }));
        // Shift-left on bare ground is the separate left-ground hold when the generic hold is off.
        assert_eq!(PointerHoldKind::from_press_with(&press(true, None), false), None);

        // Each due repeat of the unit hold is the held Shift unit command on the same spawn.
        let mut table = String::from("skill	*Id	leftskill	minmana	manashift	mana	lvlmana	passive	repeat	InTown	TargetableOnly
");
        for i in 0..=FIRE_BALL {
            let row = if i == FIRE_BALL { "1	1	7	20	1			" } else { "							" };
            table.push_str(&format!("s{i}	{i}	{row}
"));
        }
        let guard = CastGuard::new(Some(SkillCosts::parse(&table).unwrap()));
        assert!(guard.fire_ball_hold_available(CastHand::Left));
        let skills = skills_with(&[(FIRE_BALL, 1)]);
        let origin = Position { x: 100, y: 200 };
        let unit_at = |unit_type, id| (unit_type == UNIT_MONSTER && id == key.id.0).then_some(Position { x: 110, y: 205 });
        let facts = CastFacts {
            player: Some(2), position: Some(origin), left_skill: Some(FIRE_BALL), right_skill: None,
            mana: Some(90), skills: &skills, unit_at: &unit_at, in_town: false, granted: &[], skill_delay: false,
            charged_hand: [false; 2],
        };
        let aim = CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: key.id.0 };
        for (repeat, opcode) in [(CastRepeat::Press, 0x07), (CastRepeat::Held, 0x0a)] {
            let plan = guard.plan_pointer_hold(&facts, off, aim, true, repeat).unwrap();
            assert_eq!((plan.skill, plan.command.opcode()), (FIRE_BALL, opcode));
        }
    }

    #[test]
    fn an_item_granted_hand_skill_with_hard_rank_zero_is_usable() {
        // Enigma's Teleport on a Paladin: the list entry has hard rank 0 and no current bonus.
        let skills = skills_with(&[(54, 0)]);
        let none = |_: u8, _: u32| None;
        let facts = |granted: &'static [u16]| CastFacts { player: Some(2), position: Some(Position { x: 5000, y: 5100 }), left_skill: None, right_skill: Some(54), mana: Some(99), skills: &skills, unit_at: &none, in_town: false, granted: granted, skill_delay: false, charged_hand: [false; 2] };
        let g = CastGuard::new(Some(costs()));
        let aim = CastAim::Point { x: 5008, y: 5104 };
        assert_eq!(g.plan(&facts(&[]), CastHand::Right, aim, false), Err(CastRefusal::NotKnown(54)));
        assert_eq!(g.plan(&facts(&[54]), CastHand::Right, aim, false).map(|p| p.skill), Ok(54));
    }

    #[test]
    fn the_guard_sends_only_what_the_server_would_take() {
        let skills = skills_with(&[(36, 1), (54, 1), (64, 1)]);
        let monster_at = |t: u8, id: u32| (t == 1 && id == 77).then_some(Position { x: 5010, y: 5101 });
        let facts = |left, right, mana| CastFacts { player: Some(2), position: Some(Position { x: 5000, y: 5100 }), left_skill: left, right_skill: right, mana, skills: &skills, unit_at: &monster_at, in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2] };
        let g = CastGuard::new(Some(costs()));
        let unit = CastAim::Unit { unit_type: 1, unit_id: 77 };
        let p = g.plan(&facts(Some(36), Some(64), Some(30)), CastHand::Right, unit, false).unwrap();
        assert_eq!(p.command.encode(), [0x0D, 1, 0, 0, 0, 77, 0, 0, 0]);
        assert_eq!((p.skill, p.target_subtile), (64, [5010., 5101.]));
        let p = g.plan(&facts(Some(36), Some(64), Some(30)), CastHand::Left, CastAim::Point { x: 5020, y: 5090 }, true).unwrap();
        assert_eq!(p.command.encode(), [0x05, 0x9C, 0x13, 0xE2, 0x13], "a point cast has no Shift variant");
        // Frozen Orb costs 25 (6400/256). The published 24 is at most 24.996, always too little; 25 is sent.
        assert!(g.plan(&facts(None, Some(64), Some(25)), CastHand::Right, unit, false).is_ok());
        assert_eq!(g.plan(&facts(None, Some(64), Some(24)), CastHand::Right, unit, false), Err(CastRefusal::NoMana { mana: 24, cost256: 6400 }));
        assert_eq!(g.plan(&facts(Some(54), None, Some(99)), CastHand::Left, unit, false), Err(CastRefusal::NotLeftSkill(54)));
        assert_eq!(g.plan(&facts(None, Some(41), Some(99)), CastHand::Right, unit, false), Err(CastRefusal::NotKnown(41)));
        assert_eq!(g.plan(&facts(None, None, Some(99)), CastHand::Right, unit, false), Err(CastRefusal::NoHandSkill));
        assert_eq!(g.plan(&facts(None, Some(64), Some(99)), CastHand::Right, CastAim::Unit { unit_type: 1, unit_id: 5 }, false), Err(CastRefusal::UnknownUnit(5)));
        assert_eq!(g.plan(&facts(None, Some(64), Some(99)), CastHand::Right, CastAim::Point { x: 5051, y: 5100 }, false), Err(CastRefusal::OutOfRange { distance: 51 }));
        // Attack (0) needs no rank.
        assert!(g.plan(&facts(Some(0), None, Some(0)), CastHand::Left, unit, false).is_ok());
        // Without the table: no mana or leftskill check; the server decides.
        assert!(CastGuard::new(None).plan(&facts(Some(54), None, Some(0)), CastHand::Left, unit, false).is_ok());
    }

    #[test]
    fn a_cant_do_that_after_a_send_is_its_refusal() {
        let mut g = CastGuard::new(None);
        let p = PlannedCast { command: CastCommand { hand: CastHand::Right, repeat: CastRepeat::Press, target: CastTarget::Point { x: 1, y: 1 }, stand: false }, skill: 64, target_subtile: [1., 1.] };
        assert_eq!(g.on_game_message(d2_gs::item_commands::EVENT_CANT_DO_THAT, 10), None, "nothing sent");
        g.sent(&p, 100);
        assert_eq!(g.on_game_message(0x00, 200), None, "another event");
        assert_eq!(g.on_game_message(d2_gs::item_commands::EVENT_CANT_DO_THAT, 300), Some(SentCast { skill: 64, at_ms: 100 }));
        assert_eq!(g.on_game_message(d2_gs::item_commands::EVENT_CANT_DO_THAT, 301), None, "once");
        g.sent(&p, 1000);
        assert_eq!(g.on_game_message(d2_gs::item_commands::EVENT_CANT_DO_THAT, 2001), None, "too late");
    }

    #[test]
    fn held_frames_follow_the_send_layer_and_the_channel() {
        let skills = skills_with(&[(36, 1), (41, 1)]);
        let monster_at = |t: u8, id: u32| (t == 1 && id == 77).then_some(Position { x: 5010, y: 5101 });
        let facts = |right| CastFacts { player: Some(2), position: Some(Position { x: 5000, y: 5100 }), left_skill: None, right_skill: right, mana: Some(50), skills: &skills, unit_at: &monster_at, in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2] };
        let at = |x| Some(CastAim::Point { x, y: 5100 });
        let mut g = CastGuard::new(Some(costs()));
        let press = g.plan(&facts(Some(41)), CastHand::Right, CastAim::Point { x: 5005, y: 5100 }, false).unwrap();
        assert_eq!(press.command.opcode(), 0x0C);
        g.sent(&press, 1000);
        // Inferno: the held 0x0F goes out while the cast plays (busy); the channel is not presented again.
        let HeldPlan::Send { planned, present } = g.plan_held(&facts(Some(41)), CastHand::Right, at(5005), false, true, 1016) else { panic!() };
        assert_eq!((planned.command.encode()[0], present), (0x0F, false));
        g.sent(&planned, 1016);
        assert_eq!(g.plan_held(&facts(Some(41)), CastHand::Right, at(5006), false, true, 1040), HeldPlan::Wait, "one held command per game frame");
        assert!(matches!(g.plan_held(&facts(Some(41)), CastHand::Right, at(5006), false, true, 1056), HeldPlan::Send { .. }), "a moved aim at the next frame");
        // An identical command within 50 ms is dropped even a game frame later.
        let mut g2 = CastGuard::new(Some(costs()));
        let HeldPlan::Send { planned, .. } = g2.plan_held(&facts(Some(41)), CastHand::Right, at(5005), false, true, 0) else { panic!() };
        g2.sent(&planned, 0);
        assert_eq!(g2.plan_held(&facts(Some(41)), CastHand::Right, at(5005), false, true, 45), HeldPlan::Wait, "identical inside 50 ms");
        assert!(matches!(g2.plan_held(&facts(Some(41)), CastHand::Right, at(5005), false, true, 50), HeldPlan::Send { .. }));
        // Fire Bolt: a held command is a new cast, only once the presented cast ended.
        let mut g3 = CastGuard::new(Some(costs()));
        assert_eq!(g3.plan_held(&facts(Some(36)), CastHand::Right, at(5005), false, true, 0), HeldPlan::Wait, "busy");
        let HeldPlan::Send { planned, present } = g3.plan_held(&facts(Some(36)), CastHand::Right, at(5005), false, false, 10) else { panic!() };
        assert!(present && planned.command.encode()[0] == 0x0F);
        // On a unit: 0x10, with Shift 0x11.
        let unit = Some(CastAim::Unit { unit_type: 1, unit_id: 77 });
        let HeldPlan::Send { planned, .. } = CastGuard::new(Some(costs())).plan_held(&facts(Some(36)), CastHand::Right, unit, false, false, 0) else { panic!() };
        assert_eq!(planned.command.encode()[0], 0x10);
        let HeldPlan::Send { planned, .. } = CastGuard::new(Some(costs())).plan_held(&facts(Some(36)), CastHand::Right, unit, true, false, 0) else { panic!() };
        assert_eq!(planned.command.encode()[0], 0x11);
        // A refusal is reported once, then waits; no aim waits.
        let mut g4 = CastGuard::new(Some(costs()));
        assert_eq!(g4.plan_held(&facts(Some(36)), CastHand::Right, at(5060), false, false, 0), HeldPlan::Refused(CastRefusal::OutOfRange { distance: 60 }));
        assert_eq!(g4.plan_held(&facts(Some(36)), CastHand::Right, at(5060), false, false, 100), HeldPlan::Wait);
        assert_eq!(g4.plan_held(&facts(Some(36)), CastHand::Right, None, false, false, 200), HeldPlan::Wait);
    }

    #[test]
    fn left_ground_hold_uses_confirmed_cast_guards_and_point_opcode() {
        let malformed = "*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tTargetableOnly\n0\t1\t0\t8\t0\t0\t0\t0\tunknown";
        let parsed = SkillCosts::parse(malformed).unwrap();
        assert_eq!(parsed.cost256(0, 1), Some(0));
        assert!(!parsed.allows_left_ground_hold(0));

        let skills = skills_with(&[(36, 1), (41, 1)]);
        let mut guard = CastGuard::new(Some(costs()));
        for skill in [36, 41, 64] {
            assert!(guard.allows_left_ground_hold(skill));
        }
        for skill in [0, 37, 54, u16::MAX] {
            assert!(!guard.allows_left_ground_hold(skill));
        }
        let mut facts = CastFacts {
            player: Some(2), position: Some(Position { x: 5000, y: 5100 }), left_skill: Some(36),
            right_skill: None, mana: Some(50), skills: &skills, unit_at: &|_, _| None, in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2],
        };
        let aim = CastAim::Point { x: 5006, y: 5100 };
        let press = guard.plan(&facts, CastHand::Left, aim, true).unwrap();
        assert_eq!(press.command.opcode(), 0x05);
        guard.sent(&press, 0);
        assert_eq!(guard.plan_held(&facts, CastHand::Left, Some(aim), true, true, 50), HeldPlan::Wait);
        let HeldPlan::Send { planned, present } = guard.plan_held(&facts, CastHand::Left, Some(aim), true, false, 100) else {
            panic!("expected a new cast when the shown cast ends");
        };
        assert!(present);
        assert_eq!(planned.command.encode(), [0x08, 0x8e, 0x13, 0xec, 0x13]);
        guard.sent(&planned, 100);
        assert_eq!(guard.held_end(), 1);
        facts.mana = Some(0);
        assert!(matches!(guard.plan_held(&facts, CastHand::Left, Some(aim), true, false, 150), HeldPlan::Refused(CastRefusal::NoMana { mana: 0, .. })));
        facts.mana = Some(50);
        facts.in_town = true;
        assert_eq!(guard.plan_held(&facts, CastHand::Left, Some(aim), true, false, 200), HeldPlan::Refused(CastRefusal::InTown(36)));
        facts.in_town = false;
        let far = CastAim::Point { x: 5051, y: 5100 };
        assert_eq!(guard.plan_held(&facts, CastHand::Left, Some(far), true, false, 250), HeldPlan::Refused(CastRefusal::OutOfRange { distance: 51 }));
        facts.left_skill = Some(41);
        let HeldPlan::Send { planned, present } = guard.plan_held(&facts, CastHand::Left, Some(aim), true, true, 300) else {
            panic!("expected a channel refresh while the player is busy");
        };
        assert!(!present);
        assert_eq!(planned.command.opcode(), 0x08);
    }

    /// Attack held on a monster for 3 s. The press and every held command start one swing; no command
    /// goes out while a swing plays, and with no swing shown at all the fallback paces them (the old rule: one per
    /// 40 ms frame, about 75 in 3 s).
    #[test]
    fn held_attack_sends_one_command_per_swing() {
        let skills = skills_with(&[(36, 1)]);
        let monster_at = |t: u8, id: u32| (t == 1 && id == 77).then_some(Position { x: 5010, y: 5101 });
        let facts = CastFacts { player: Some(2), position: Some(Position { x: 5000, y: 5100 }), left_skill: Some(0), right_skill: None, mana: Some(50), skills: &skills, unit_at: &monster_at, in_town: false, granted: &[], skill_delay: false, charged_hand: [false; 2] };
        let unit = CastAim::Unit { unit_type: 1, unit_id: 77 };
        const FRAME_MS: u64 = 16;
        // `swing_ms`: the host shows each command one frame later for that long (None: never shown).
        let run = |swing_ms: Option<u64>| -> (Vec<u64>, u32) {
            let mut g = CastGuard::new(Some(costs()));
            let press = g.plan(&facts, CastHand::Left, unit, false).unwrap();
            assert_eq!(press.skill, 0);
            g.sent(&press, 0);
            let mut sends = vec![0u64];
            let (mut swing, mut swings, mut dropped) = (None::<(u64, u64)>, 0u32, 0u32);
            let start = |at: u64, swing: &mut Option<(u64, u64)>, swings: &mut u32, dropped: &mut u32| {
                if let Some(ms) = swing_ms {
                    if swing.is_some_and(|(a, b)| at + FRAME_MS >= a && at + FRAME_MS < b) {
                        *dropped += 1;
                    } else {
                        *swing = Some((at + FRAME_MS, at + FRAME_MS + ms));
                        *swings += 1;
                    }
                }
            };
            start(0, &mut swing, &mut swings, &mut dropped);
            for now in (FRAME_MS..=3000).step_by(FRAME_MS as usize) {
                let busy = swing.is_some_and(|(a, b)| now >= a && now < b);
                if let HeldPlan::Send { planned, present } = g.plan_held(&facts, CastHand::Left, Some(unit), false, busy, now) {
                    assert!(present, "Attack is no repeat skill");
                    g.sent(&planned, now);
                    sends.push(now);
                    start(now, &mut swing, &mut swings, &mut dropped);
                }
            }
            assert_eq!(dropped, 0, "a command while a swing played");
            assert_eq!(g.held_end() as usize, sends.len() - 1);
            (sends, swings)
        };
        // The A1 clip shown (0.64 s, SOA1HTH at rate 100).
        let (sends, swings) = run(Some(640));
        assert_eq!(sends.len() as u32, swings, "{sends:?}");
        assert!((4..=5).contains(&sends.len()), "one command per swing: {sends:?}");
        assert!(sends.windows(2).all(|w| w[1] - w[0] >= 640), "{sends:?}");
        // A shorter swing (fast attack rate): the next command follows its end.
        let (sends, swings) = run(Some(320));
        assert_eq!(sends.len() as u32, swings);
        assert!((8..=9).contains(&sends.len()), "{sends:?}");
        // Nothing shown (no clip, no host clock): the fallback, never the 25 Hz frame pace.
        let (sends, _) = run(None);
        assert!(sends.windows(2).all(|w| w[1] - w[0] >= HELD_FALLBACK_MS), "{sends:?}");
        assert!(sends.len() <= 5, "{sends:?}");
    }

    #[test]
    fn the_feed_keeps_every_cast_until_taken() {
        let f = CastFeed::default();
        let w = f.clone();
        f.set_class(Some(1));
        f.push(PresentedCast { skill: 36, target_subtile: [1., 2.], faster_cast_rate: Some(105), held_fire_bolt: false, local_war_cry: None });
        f.push(PresentedCast { skill: 64, target_subtile: [3., 4.], faster_cast_rate: None, held_fire_bolt: false, local_war_cry: None });
        let (class, casts) = w.take();
        assert_eq!((class, casts.iter().map(|c| c.skill).collect::<Vec<_>>()), (Some(1), vec![36, 64]));
        assert_eq!([casts[0].faster_cast_rate, casts[1].faster_cast_rate], [Some(105), None]);
        assert_eq!(w.take(), (Some(1), vec![]));
    }

    /// Teleport (54) on right press enters `PointerHoldKind::RightTeleport`,
    /// routes ground repeats cleanly to `0x0F`, and `FireBoltCadence::at` holds until the exact FCR lock expires.
    #[test]
    fn teleport_right_hold_and_fcr_lock_cadence() {
        let origin = Position { x: 5000, y: 5000 };
        let aim = Position { x: 5015, y: 5010 };
        let world = crate::world_feed::WorldIdentity { act: 0, area: 2, seed: 42 };
        let mut cw = crate::world::ClientWorld::new("Sorc");
        cw.apply(&d2_gs::d2gs::WorldEvent::PlayerAssigned {
            id: 1,
            class: 1,
            name: b"Sorc".to_vec(),
            position: origin,
        });
        let owner = cw.hud.skill_owner.unwrap();
        let press = CastPress { right: true, free: true, ..CastPress::default() };
        let cast = PointerCast::press(press, None, Some(aim), Some(TELEPORT), Some(world), None).unwrap();
        assert_eq!(PointerHoldKind::from_press(&cast), Some(PointerHoldKind::RightTeleport));
        assert_eq!(PointerHoldKind::RightTeleport.hand(), CastHand::Right);
        assert_eq!(PointerHoldKind::RightTeleport.skill(), TELEPORT);
        assert!(PointerHoldKind::RightTeleport.unit_bound().is_none());

        let gesture = PointerHoldGesture {
            kind: PointerHoldKind::RightTeleport,
            edge: 7,
            weapon_set: crate::presentation::WeaponSet::One,
            owner,
            world,
            level: None,
            quick_vk: None,
        };
        assert_eq!(
            cast.route_hold_repeat(gesture, |_| false),
            PointerDispatch::Cast(CastAim::Point { x: aim.x, y: aim.y }),
        );
        let guard = CastGuard::new(None);
        let skills = skills_with(&[(TELEPORT, 1)]);
        let facts = CastFacts {
            player: Some(1),
            position: Some(origin),
            left_skill: None,
            right_skill: Some(TELEPORT),
            mana: Some(100),
            skills: &skills,
            unit_at: &|_, _| None,
            in_town: false,
            granted: &[],
            skill_delay: false,
            charged_hand: [false; 2],
        };
        let p_press = guard.plan_pointer_hold(&facts, PointerHoldKind::RightTeleport, CastAim::Point { x: aim.x, y: aim.y }, false, CastRepeat::Press).unwrap();
        let p_held = guard.plan_pointer_hold(&facts, PointerHoldKind::RightTeleport, CastAim::Point { x: aim.x, y: aim.y }, false, CastRepeat::Held).unwrap();
        assert_eq!((p_press.command.opcode(), p_held.command.opcode()), (0x0C, 0x0F));

        // 105 FCR Sorceress Teleport = 8 ticks = 320 ms: a press at 1_120 while locked until 1_320 waits until 1_320.
        let c = FireBoltCadence::at(1_320);
        assert!(!c.due(1_120) && !c.due(1_319) && c.due(1_320));
        assert_eq!(c.poll_ms(1_305, 50), 15);
    }

    /// cast-guard 1212: the guard refuses by the 1.14d `delay` (d2-compat rules), not by the D2R columns. A D2R-like
    /// table without a delay on Armageddon 249, Hurricane 250 and Hydra 62 (and Valkyrie 32 at D2R `localdelay` 15)
    /// takes the 1.14d cells: under state 121 those four are withheld, Fire Bolt 36 and Teleport 54 are not, and the
    /// local timer uses 1.14d frames.
    #[test]
    fn server_delay_guard_withholds_every_1_14d_delayed_skill() {
        let mut tsv = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\tlocaldelay\n");
        for id in 0..=250u16 {
            let (name, localdelay) = match id {
                32 => ("Valkyrie", "15"),
                36 => ("Fire Bolt", ""),
                54 => ("Teleport", ""),
                62 => ("Hydra", ""),
                249 => ("Armageddon", ""),
                250 => ("Hurricane", ""),
                _ => ("x", ""),
            };
            tsv.push_str(&format!("{name}\t{id}\t0\t1\t8\t10\t0\t0\t0\t0\t{localdelay}\n"));
        }
        let d2r = SkillCosts::parse(&tsv).unwrap();
        assert!(!d2r.row(249).unwrap().has_delay && !d2r.row(62).unwrap().has_delay && d2r.row(32).unwrap().delay_ticks == 15);
        let rules = [("Armageddon", 1, "150"), ("Hurricane", 1, "150"), ("Hydra", 1, "40"), ("Valkyrie", 1, "150")];
        let delays = crate::server_delay::ServerDelays::parse(&tsv, &rules).unwrap();
        let guard = CastGuard::new(Some(d2r.with_server_delays(&delays)));
        assert_eq!([249, 250, 62, 32, 36].map(|s| guard.delay_ticks(s)), [150, 150, 40, 150, 0]);
        let skills = skills_with(&[(32, 1), (36, 1), (54, 1), (62, 1), (249, 1), (250, 1)]);
        let aim = CastAim::Point { x: 5005, y: 5100 };
        let facts = |skill, skill_delay| CastFacts {
            player: Some(1), position: Some(Position { x: 5000, y: 5100 }), left_skill: None, right_skill: Some(skill),
            mana: Some(100), skills: &skills, unit_at: &|_, _| None, in_town: false, granted: &[], skill_delay, charged_hand: [false; 2],
        };
        for skill in [249, 250, 62, 32] {
            assert_eq!(guard.plan(&facts(skill, true), CastHand::Right, aim, false), Err(CastRefusal::SkillDelay(skill)), "skill {skill}");
            assert!(guard.plan(&facts(skill, false), CastHand::Right, aim, false).is_ok(), "skill {skill}");
        }
        for skill in [36, 54] {
            assert!(guard.plan(&facts(skill, true), CastHand::Right, aim, false).is_ok(), "skill {skill} has no 1.14d delay");
        }
    }

    /// cast-guard 1212 on the installed tables: the guard's and the HUD's delayed skills are exactly the 23 classic
    /// skills of the pinned d2-compat rules (none of the later build's), Armageddon / Hurricane at 150 frames.
    #[test]
    #[ignore = "reads the installed skills.txt (D2R_GAME_FILES)"]
    fn installed_tables_take_the_1_14d_delays() {
        use d2r_assets::item_catalog::CatalogFiles;
        d2r_assets::gamefiles::require();
        let files = d2r_assets::gamefiles::active().expect("game files");
        let read = |rel: &str| CatalogFiles::read(files, rel);
        let delays = crate::server_delay::installed(read).expect("1.14d delays");
        let want: Vec<u16> = vec![15, 25, 27, 32, 51, 56, 59, 62, 64, 121, 223, 225, 228, 229, 234, 244, 249, 250, 256, 257, 268, 275, 279];
        assert_eq!(delays.delayed(), want, "missed rules: {:?}", delays.missed);
        assert!(delays.missed.is_empty(), "{:?}", delays.missed);
        let costs = active_skill_costs().expect("installed costs");
        let guard_delayed: Vec<u16> = (0..=400u16).filter(|s| costs.row(*s).is_some_and(|r| r.has_delay)).collect();
        assert_eq!(guard_delayed, want);
        assert_eq!([249, 250, 62, 32, 64].map(|s| costs.row(s).unwrap().delay_ticks), [150, 150, 40, 150, 25]);
        let hud = crate::ui::skill_use::UseTable::load(read).unwrap().with_server_delays(delays);
        let hud_delayed: Vec<u16> = (0..=400u16).filter(|s| hud.row(*s).is_some_and(|r| r.has_delay)).collect();
        assert_eq!(hud_delayed, want);
    }

    #[test]
    fn skill_delay_state_blocks_delayed_skills_like_valkyrie() {
        let mut tsv = String::from("*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\tlocaldelay\n");
        for id in 0..=32u16 {
            let (intown, localdelay) = match id {
                32 => ("1", "15"), // Valkyrie
                _ => ("0", ""),
            };
            tsv.push_str(&format!("{id}\t0\t1\t8\t10\t0\t0\t0\t{intown}\t{localdelay}\n"));
        }
        let table = SkillCosts::parse(&tsv).unwrap();
        assert!(table.row(32).unwrap().has_delay);
        assert!(!table.row(28).unwrap().has_delay);
        let guard = CastGuard::new(Some(table));
        let skills = skills_with(&[(28, 1), (32, 1)]);
        let origin = Position { x: 5000, y: 5100 };
        let aim = CastAim::Point { x: 5005, y: 5100 };
        let facts = |skill, skill_delay| CastFacts {
            player: Some(1), position: Some(origin), left_skill: None, right_skill: Some(skill),
            mana: Some(100), skills: &skills, unit_at: &|_, _| None, in_town: false, granted: &[], skill_delay, charged_hand: [false; 2],
        };
        assert_eq!(guard.plan(&facts(32, true), CastHand::Right, aim, false), Err(CastRefusal::SkillDelay(32)));
        assert!(guard.plan(&facts(32, false), CastHand::Right, aim, false).is_ok());
        assert!(guard.plan(&facts(28, true), CastHand::Right, aim, false).is_ok(), "Decoy has no cast delay");
    }

    #[test]
    fn weapon_class_and_ammo_restrictions_cover_all_classes() {
        use crate::live_items::{Holder, LiveItems};
        use d2r_assets::item_catalog::{CatalogFiles, ItemCatalog};
        use d2_items::items::{ItemAction, ItemFlags};

        struct MemFiles<'a>(&'a [(&'a str, &'a [u8])]);
        impl CatalogFiles for MemFiles<'_> {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.iter().find(|(p, _)| p.eq_ignore_ascii_case(rel)).map(|(_, b)| b.to_vec()).ok_or_else(|| rel.to_string())
            }
            fn contains(&self, rel: &str) -> bool {
                self.0.iter().any(|(p, _)| p.eq_ignore_ascii_case(rel))
            }
        }
        let weapons = b"name\tcode\ttype\tstackable\nShort Bow\tsbw\tbow\t0\nLight Crossbow\tlxb\txbow\t0\nJavelin\tjav\tjave\t1\nSpear\tspr\tspea\t0\nShort Sword\tssd\tswor\t0\nDagger\tdgr\tknif\t0\nKatar\tktr\th2h\t0\nThrowing Knife\ttkf\ttknf\t1\nThrowing Axe\ttax\ttaxe\t1\nRancid Gas Potion\tgps\ttpot\t1\n";
        let armor = b"name\tcode\ttype\tstackable\nBuckler\tbuc\tshld\t0\n";
        let misc = b"name\tcode\ttype\tstackable\nArrows\taqv\tbowq\t1\nBolts\tcqv\txboq\t1\n";
        let itemtypes = b"ItemType\tCode\tEquiv1\tEquiv2\tThrowable\nWeapon\tweap\t\t\t0\nMelee\tmele\tweap\t\t0\nMissile\tmiss\tweap\t\t0\nCombo\tcomb\tmele\tthro\t1\nThrown\tthro\tweap\t\t1\nBow\tbow\tmiss\t\t0\nCrossbow\txbow\tmiss\t\t0\nJavelin\tjave\tcomb\t\t1\nSpear\tspea\tmele\t\t0\nSword\tswor\tmele\t\t0\nKnife\tknif\tmele\t\t0\nThrowKnife\ttknf\tthro\tknif\t1\nThrowAxe\ttaxe\tcomb\t\t1\nMissilePotion\ttpot\tthro\t\t1\nClaw\th2h\tmele\t\t0\nShield\tshld\tarmo\t\t0\nArrowQuiver\tbowq\t\t\t0\nBoltQuiver\txboq\t\t\t0\n";
        let files = MemFiles(&[
            ("data/global/excel/weapons.txt", weapons),
            ("data/global/excel/armor.txt", armor),
            ("data/global/excel/misc.txt", misc),
            ("data/global/excel/itemtypes.txt", itemtypes),
        ]);
        let catalog = std::sync::Arc::new(ItemCatalog::load(&files, "enUS"));

        let mut rows = vec![String::from("skill\t*Id\tcharclass\tmana\tlvlmana\tmanashift\tminmana\tleftskill\tpassive\trepeat\tInTown\tweapsel\titypea1\titypea2\titypea3\tetypea1\tetypea2\titypeb1\titypeb2\titypeb3\tetypeb1\tetypeb2\tnoammo")];
        for id in 0..=259u16 {
            let line = match id {
                0 => format!("Attack\t0\t\t0\t0\t8\t0\t1\t0\t0\t0\t\t\t\t\t\t\t\t\t\t\t\t0"),
                2 => format!("Throw\t2\t\t0\t0\t8\t0\t1\t0\t0\t0\t\tthro\t\t\t\t\t\t\t\t\t\t0"),
                6 => format!("Magic Arrow\t6\tama\t1\t0\t8\t0\t1\t0\t0\t0\t\tmiss\t\t\t\t\t\t\t\t\t\t1"),
                10 => format!("Jab\t10\tama\t2\t0\t8\t0\t1\t0\t0\t0\t\tjave\tspea\t\t\t\t\t\t\t\t\t0"),
                11 => format!("Cold Arrow\t11\tama\t3\t0\t8\t0\t1\t0\t0\t0\t\tmiss\t\t\t\t\t\t\t\t\t\t0"),
                28 => format!("Decoy\t28\tama\t19\t0\t8\t0\t0\t0\t0\t0\t\t\t\t\t\t\t\t\t\t\t\t0"),
                35 => format!("Lightning Fury\t35\tama\t10\t0\t8\t0\t1\t0\t0\t0\t\tjave\t\t\t\t\t\t\t\t\t\t0"),
                73 => format!("Poison Dagger\t73\tnec\t12\t0\t8\t0\t1\t0\t0\t0\t\tknif\t\t\t\t\t\t\t\t\t\t0"),
                97 => format!("Smite\t97\tpal\t2\t0\t8\t0\t1\t0\t0\t0\t1\tshld\t\t\t\t\t\t\t\t\t\t0"),
                125 => String::from("WeaponTest\t125\tbar\t2\t0\t8\t0\t1\t0\t0\t0\t\tweap\t\t\t\t\t\t\t\t\t\t0"),
                126 => format!("Bash\t126\tbar\t2\t0\t8\t0\t1\t0\t0\t0\t\tmele\t\t\t\t\t\t\t\t\t\t0"),
                133 => format!("Double Swing\t133\tbar\t2\t0\t8\t0\t1\t0\t0\t0\t\tmele\t\t\t\t\tmele\t\t\t\t\t0"),
                140 => format!("Double Throw\t140\tbar\t1\t0\t8\t0\t1\t0\t0\t0\t\tthro\t\t\t\t\tthro\t\t\t\t\t0"),
                147 => String::from("Frenzy\t147\tbar\t3\t0\t8\t0\t1\t0\t0\t0\t\tmele\t\t\t\t\tmele\t\t\t\t\t0"),
                151 => format!("Whirlwind\t151\tbar\t25\t0\t8\t0\t0\t0\t0\t0\t2\tmele\t\t\t\t\t\t\t\t\t\t0"),
                255 => format!("Dragon Claw\t255\tass\t2\t0\t8\t0\t1\t0\t0\t0\t\th2h\t\t\t\t\th2h\t\t\t\t\t0"),
                259 => format!("Fists of Fire\t259\tass\t2\t0\t8\t0\t1\t0\t0\t0\t\th2h\t\t\t\t\t\t\t\t\t\t0"),
                _ => format!("Pad{id}\t{id}\t\t0\t0\t8\t0\t0\t0\t0\t0\t\t\t\t\t\t\t\t\t\t\t\t0"),
            };
            rows.push(line);
        }
        let skills_tsv = rows.join("\n");
        let costs = SkillCosts::parse(&skills_tsv).unwrap();

        let make_items = |equipped: &[(u32, u8, &str, Option<u16>)]| -> LiveItems {
            let mut items = LiveItems::new(Some(catalog.clone()));
            items.set_player(1);
            for &(id, body, code, qty) in equipped {
                items.test_insert_equipped(id, Holder::Unit { unit_type: 0, unit_id: 1 }, body, code, ItemFlags(0), ItemAction::Equip, qty);
            }
            if equipped.is_empty() {
                // Ensure inventory_loaded is true even when unarmed.
                items.test_insert_equipped(99, Holder::Unit { unit_type: 0, unit_id: 1 }, 1, "buc", ItemFlags(ItemFlags::DELETED), ItemAction::Equip, None);
            }
            items
        };

        // 1. Bow + Arrows -> bow skills + Attack + Decoy OK; javelin/spear/smite/claw/dagger blocked.
        let bow_arrows = make_items(&[(1, 4, "sbw", None), (2, 5, "aqv", Some(120))]);
        let avail = weapon_skills(Some(&costs), &bow_arrows, false);
        for ok in [0, 6, 11, 28] {
            assert!(!avail.blocks(ok), "bow+arrows should allow skill {ok}");
        }
        for blocked in [2, 10, 35, 73, 97, 133, 140, 255] {
            assert!(avail.blocks(blocked), "bow+arrows should block skill {blocked}");
        }

        // 2. Bow WITHOUT arrows -> Magic Arrow (noammo=1) & Decoy OK; Cold Arrow & Attack blocked!
        let bow_dry = make_items(&[(1, 4, "sbw", None)]);
        let avail = weapon_skills(Some(&costs), &bow_dry, false);
        assert!(!avail.blocks(6), "Magic Arrow has noammo=1");
        assert!(!avail.blocks(28), "Decoy needs no weapon");
        assert!(avail.blocks(0), "bow Attack without arrows must be blocked");
        assert!(avail.blocks(11), "Cold Arrow without arrows must be blocked");

        // 3. Bow + Bolts (wrong ammo!) -> Cold Arrow & Attack blocked, Magic Arrow OK.
        let bow_bolts = make_items(&[(1, 4, "sbw", None), (2, 5, "cqv", Some(50))]);
        let avail = weapon_skills(Some(&costs), &bow_bolts, false);
        assert!(!avail.blocks(6));
        assert!(avail.blocks(0));
        assert!(avail.blocks(11));

        // 4. Crossbow + Bolts -> Cold Arrow & Attack OK.
        let xbow_bolts = make_items(&[(1, 4, "lxb", None), (2, 5, "cqv", Some(50))]);
        let avail = weapon_skills(Some(&costs), &xbow_bolts, false);
        assert!(!avail.blocks(0));
        assert!(!avail.blocks(11));
        assert!(avail.blocks(35));

        // 5. Javelin (qty 10 vs qty 0) -> qty 10 allows Jab/Throw/LF; qty 0 blocks thrown LF & Throw!
        let jav_full = make_items(&[(1, 4, "jav", Some(10)), (2, 5, "buc", None)]);
        let avail = weapon_skills(Some(&costs), &jav_full, false);
        assert!(!avail.blocks(10));
        assert!(!avail.blocks(35));
        assert!(!avail.blocks(2));
        assert!(!avail.blocks(97), "Buckler in left hand satisfies Smite weapsel=1 shld");
        assert!(avail.blocks(11));
        let jav_empty = make_items(&[(1, 4, "jav", Some(0))]);
        let avail = weapon_skills(Some(&costs), &jav_empty, false);
        assert!(avail.blocks(35), "zero-qty javelin blocks Lightning Fury");
        assert!(avail.blocks(2), "zero-qty javelin blocks Throw");

        // 6. Dual-wield checks: 1 claw blocks Dragon Claw; 2 claws allow Dragon Claw & Double Swing.
        let one_claw = make_items(&[(1, 4, "ktr", None)]);
        assert!(weapon_skills(Some(&costs), &one_claw, false).blocks(255));
        let two_claws = make_items(&[(1, 4, "ktr", None), (2, 5, "ktr", None)]);
        let avail = weapon_skills(Some(&costs), &two_claws, false);
        assert!(!avail.blocks(255));
        assert!(!avail.blocks(133));
        assert!(avail.blocks(140));

        // 7. Two throwing knives allow Double Throw; dagger allows Poison Dagger; unarmed allows Attack.
        let two_tkf = make_items(&[(1, 4, "tkf", Some(5)), (2, 5, "tkf", Some(5))]);
        let avail = weapon_skills(Some(&costs), &two_tkf, false);
        assert!(!avail.blocks(140));
        assert!(!avail.blocks(73), "tknf inherits knif");
        let unarmed = make_items(&[]);
        let avail = weapon_skills(Some(&costs), &unarmed, false);
        assert!(!avail.blocks(0), "unarmed Attack is allowed");
        assert!(avail.blocks(2), "unarmed blocks Throw");
        assert!(avail.blocks(97));

        // 8. Throw (2) & Double Throw (140) across throwing axes, potions, off-hand, empty and unknown quantity.
        for code in ["jav", "tkf", "tax", "gps"] {
            let right_ok = make_items(&[(1, 4, code, Some(3))]);
            assert!(!weapon_skills(Some(&costs), &right_ok, false).blocks(2), "{code} qty 3 right arm allows Throw");
            assert!(weapon_skills(Some(&costs), &right_ok, false).blocks(140), "single {code} blocks Double Throw");
            let left_ok = make_items(&[(1, 5, code, Some(2))]);
            assert!(!weapon_skills(Some(&costs), &left_ok, false).blocks(2), "{code} qty 2 left arm allows Throw");
            let empty = make_items(&[(1, 4, code, Some(0))]);
            assert!(weapon_skills(Some(&costs), &empty, false).blocks(2), "{code} qty 0 blocks Throw");
            let unknown_qty = make_items(&[(1, 4, code, None)]);
            assert!(weapon_skills(Some(&costs), &unknown_qty, false).blocks(2), "{code} missing qty blocks Throw");
        }
        let one_empty_double = make_items(&[(1, 4, "tax", Some(4)), (2, 5, "tax", Some(0))]);
        assert!(!weapon_skills(Some(&costs), &one_empty_double, false).blocks(2), "one positive stack still allows Throw");
        assert!(weapon_skills(Some(&costs), &one_empty_double, false).blocks(140), "empty off-hand blocks Double Throw");
        let sword_only = make_items(&[(1, 4, "ssd", None)]);
        assert!(weapon_skills(Some(&costs), &sword_only, false).blocks(2), "non-throwing melee sword blocks Throw");

        // A missing inventory or a pending set swap cannot establish that the hero is unarmed.
        let empty = LiveItems::new(Some(catalog.clone()));
        for skill in [125, 126, 151, 259] {
            assert!(weapon_skills_for_rules(Some(&costs), &empty, false, false).blocks(skill));
            assert!(weapon_skills_for_rules(Some(&costs), &unarmed, true, false).blocks(skill));
            assert!(!weapon_skills_for_rules(Some(&costs), &unarmed, false, false).blocks(skill));
            assert!(weapon_skills_for_rules(Some(&costs), &unarmed, false, true).blocks(skill));
        }

        // 9. Bare fists (1.14d): an empty hand meets `mele` / `h2h` while the other hand holds no weapon.
        for skill in [126, 151, 259] {
            let blocks = |items: &LiveItems| weapon_skills_for_rules(Some(&costs), items, false, false).blocks(skill);
            assert!(!blocks(&unarmed), "bare hands allow skill {skill}");
            assert!(!blocks(&make_items(&[(1, 5, "buc", None)])), "a shield is no weapon, skill {skill}");
            assert!(blocks(&bow_arrows), "a bow is a weapon, skill {skill}");
            for (arm, flags) in [(4, ItemFlags::BROKEN), (5, ItemFlags::BROKEN), (4, ItemFlags::NO_EQUIP)] {
                let mut unusable = make_items(&[]);
                unusable.test_insert_equipped(1, Holder::Own, arm, "ktr", ItemFlags(flags), ItemAction::Equip, None);
                assert!(blocks(&unusable), "an unusable weapon in arm {arm} still fills the hand, skill {skill}");
            }
            assert!(weapon_skills_for_rules(Some(&costs), &unarmed, false, true).blocks(skill), "3.4 keeps requiring a weapon");
        }
        assert!(weapon_skills(Some(&costs), &one_claw, false).blocks(133), "one claw still blocks Double Swing");
        for skill in [6, 73, 133, 147, 255] {
            assert!(weapon_skills(Some(&costs), &unarmed, false).blocks(skill), "bare hands still block skill {skill}");
        }

        check_frenzy_147_hands(costs, catalog);
    }

    #[test]
    fn frenzy_147_requires_two_active_melee_weapons_from_installed_tables() {
        let files = d2r_assets::gamefiles::require();
        let costs = active_skill_costs().expect("installed skills.txt");
        let catalog = d2r_assets::item_catalog::ItemCatalog::load(files, "enUS");
        check_frenzy_147_hands(costs.clone(), std::sync::Arc::new(catalog));
    }

    fn check_frenzy_147_hands(costs: SkillCosts, catalog: std::sync::Arc<d2r_assets::item_catalog::ItemCatalog>) {
        use crate::live_items::{Holder, LiveItems};
        use d2_items::items::BodyLoc::{LeftArm, RightArm, SwitchLeftArm, SwitchRightArm};
        use d2_items::items::{BodyLoc, ItemAction, ItemFlags};

        const FRENZY: u16 = 147;
        let guard = CastGuard::new(Some(costs));
        let mut items = LiveItems::new(Some(catalog));
        items.set_player(1);
        items.confirm_inventory_loaded();
        let blocked = |items: &LiveItems| guard.weapon_skills(items, false).blocks(FRENZY);
        let equip = |items: &mut LiveItems, id, hand: BodyLoc, code: &str, flags| {
            items.test_insert_equipped(id, Holder::Own, hand.raw(), code, ItemFlags(flags), ItemAction::Equip, None);
        };

        assert!(blocked(&items), "loaded inventory with empty hands");
        equip(&mut items, 1, RightArm, "ssd", 0);
        assert!(blocked(&items), "right hand alone");
        equip(&mut items, 2, LeftArm, "dgr", 0);
        assert!(!blocked(&items), "active sword and dagger");
        assert!(guard.weapon_skills(&items, true).blocks(FRENZY), "weapon swap pending");

        equip(&mut items, 1, SwitchRightArm, "ssd", 0);
        assert!(blocked(&items), "inactive sword cannot complete the active pair");
        equip(&mut items, 2, SwitchLeftArm, "dgr", 0);
        assert!(blocked(&items), "both weapons on the inactive set");
        equip(&mut items, 1, LeftArm, "ssd", 0);
        assert!(blocked(&items), "left hand alone on the active set");
        equip(&mut items, 2, RightArm, "dgr", 0);
        assert!(!blocked(&items), "confirmed pair with hands reversed");

        equip(&mut items, 1, LeftArm, "ssd", ItemFlags::BROKEN);
        assert!(blocked(&items), "broken left weapon");
        equip(&mut items, 1, LeftArm, "ssd", 0);
        equip(&mut items, 2, RightArm, "dgr", ItemFlags::BROKEN);
        assert!(blocked(&items), "broken right weapon");
        equip(&mut items, 2, RightArm, "dgr", 0);
        assert!(!blocked(&items), "both weapons usable again");

        equip(&mut items, 1, SwitchLeftArm, "ssd", 0);
        equip(&mut items, 3, LeftArm, "buc", 0);
        assert!(blocked(&items), "a shield cannot substitute for the second melee weapon");
    }

    #[test]
    fn necro_target_item_and_corpse_flags() {
        d2r_assets::gamefiles::require();
        let costs = active_skill_costs().expect("skill costs from the installed tables");
        assert!(targets_item(Some(costs), Some(90)), "Iron Golem (90) must have TargetItem = 1");
        assert!(!targets_item(Some(costs), Some(75)), "Clay Golem (75) must not have TargetItem");
        assert!(targets_corpse(Some(costs), Some(70)), "Raise Skeleton (70) must have TargetCorpse");
        assert!(targets_corpse(Some(costs), Some(74)), "Corpse Explosion (74) must have TargetCorpse");
        assert!(targets_corpse(Some(costs), Some(80)), "Raise Skeletal Mage (80) must have TargetCorpse");
        assert!(targets_corpse(Some(costs), Some(83)), "Poison Explosion (83) must have TargetCorpse");
        assert!(targets_corpse(Some(costs), Some(95)), "Revive (95) must have TargetCorpse");
    }

    #[test]
    fn town_exit_turns_skills_usable_immediately_on_drawn_crossing() {
        let mut world = crate::world::ClientWorld::new("test");
        // Town room (level 1, tile_x 952..960) adjacent to Blood Moor (level 2, tile_x 960..968).
        world.apply(&d2_gs::d2gs::WorldEvent::Room(
            d2_gs::area_state::RoomMessage { added: true, level: 1, tile_x: 952, tile_y: 912 },
        ));
        world.apply(&d2_gs::d2gs::WorldEvent::Room(
            d2_gs::area_state::RoomMessage { added: true, level: 2, tile_x: 960, tile_y: 912 },
        ));
        // Confirmed server position is still inside Rogue Encampment (x=4789 -> tile_x=957),
        // while the live drawn hero position has already stepped across x=4800 (tile_x=960) into Blood Moor.
        world.position = Some(Position { x: 4789, y: 4564 });
        assert!(hero_in_town(&world), "server position is still inside town");
        assert!(
            hero_in_town_at(&world, Some([4799.0, 4564.0])),
            "drawn hero at x=4799 is still inside Rogue Encampment"
        );
        assert!(
            !hero_in_town_at(&world, Some([4800.0, 4564.0])),
            "drawn hero stepping onto x=4800 (tile_x=960) must exit town immediately"
        );
        assert_eq!(hero_level_at(&world, Some([4800.0, 4564.0])), Some(2));
        // Stepping back into town flips immediately back to town even if server position is outside.
        world.position = Some(Position { x: 4815, y: 4564 });
        assert!(!hero_in_town(&world));
        assert!(
            hero_in_town_at(&world, Some([4798.0, 4564.0])),
            "drawn hero re-entering town must flip back to town immediately"
        );
    }

    #[test]
    fn teleport_fcr_breakpoints_match_server_end_anim_ticks() {
        // Sorceress SOSCHTH cast record: frames = 14, base speed = 256 (1.14d AnimData.d2).
        // `spell_timing` returns one tick less than the server's full animation duration.
        // Allow `cycle_ticks + 1` ticks at 40 ms per tick.
        let frames: u32 = 14;
        let base_speed: u32 = 256;
        let cases = [
            (0u64, 14u64, 560u64),
            (9, 13, 520),
            (20, 12, 480),
            (37, 11, 440),
            (63, 10, 400),
            (105, 9, 360),
            (200, 8, 320),
        ];
        for (fcr, expected_server_ticks, expected_ms) in cases {
            let effective = (120 * fcr) / (120 + fcr);
            let rate = (100 + effective).min(175);
            let step = (u64::from(base_speed) * rate / 100).min(i16::MAX as u64) as u32;
            let cycle_ticks = frames.checked_mul(256).unwrap().div_ceil(step) - 1;
            let server_ticks = u64::from(cycle_ticks) + 1;
            let cycle_ms = server_ticks * HELD_FRAME_MS;
            assert_eq!(
                (server_ticks, cycle_ms),
                (expected_server_ticks, expected_ms),
                "FCR {fcr} must match the server animation end tick"
            );
        }
    }

    #[test]
    fn all_skills_mana_guard_and_oskills_and_charge_hold() {
        d2r_assets::gamefiles::require();
        let costs = active_skill_costs().expect("skill costs from the installed tables");
        let mut guard = CastGuard::new(Some(costs.clone()));

        // 1. Fire Golem (94) at level 1 costs 50 mana: refuse when mana < 50, allow when mana >= 50.
        let skills = skills_with(&[(94, 1), (107, 1)]);
        let no_unit = |_: u8, _: u32| None;
        let low_mana = CastFacts {
            player: Some(1),
            position: Some(Position { x: 100, y: 100 }),
            left_skill: Some(107),
            right_skill: Some(94),
            mana: Some(10),
            skills: &skills,
            unit_at: &no_unit,
            in_town: false,
            granted: &[],
            skill_delay: false,
            charged_hand: [false, false],
        };
        assert!(
            matches!(guard.plan(&low_mana, CastHand::Right, CastAim::Point { x: 105, y: 105 }, false), Err(CastRefusal::NoMana { .. })),
            "Fire Golem (94) must be refused when current mana is below cost"
        );
        // With effective level > base level (e.g. +skills bonus raises Fire Golem cost above 50):
        guard.set_effective_levels(std::iter::once((94u16, 10u16)).collect());
        let mid_mana = CastFacts { mana: Some(60), ..low_mana };
        assert!(
            matches!(guard.plan(&mid_mana, CastHand::Right, CastAim::Point { x: 105, y: 105 }, false), Err(CastRefusal::NoMana { .. })),
            "Fire Golem (94) at effective level 10 must enforce the effective-level mana cost"
        );
        // 2. Enigma Teleport (54) granted as o-skill (absent from 0x94 list!):
        guard.set_effective_levels(std::iter::once((54u16, 3u16)).collect());
        let oskill_low = CastFacts {
            right_skill: Some(54),
            mana: Some(5),
            granted: &[54],
            ..low_mana
        };
        assert!(
            matches!(guard.plan(&oskill_low, CastHand::Right, CastAim::Point { x: 105, y: 105 }, false), Err(CastRefusal::NoMana { .. })),
            "o-skill Teleport (54) must enforce mana check"
        );
        let oskill_ok = CastFacts { mana: Some(100), ..oskill_low };
        assert!(
            guard.plan(&oskill_ok, CastHand::Right, CastAim::Point { x: 105, y: 105 }, false).is_ok(),
            "o-skill Teleport (54) must cast when granted and mana is sufficient"
        );
        // 3. Paladin Charge (107) continuous hold on both LeftCharge and RightCharge:
        guard.set_effective_levels(Default::default());
        let charge_ok = CastFacts { right_skill: Some(107), left_skill: Some(107), mana: Some(100), ..low_mana };
        assert_eq!(
            guard.plan_pointer_hold(&charge_ok, PointerHoldKind::RightCharge, CastAim::Point { x: 110, y: 105 }, false, CastRepeat::Held)
                .map(|p| p.command.opcode()),
            Ok(0x0F)
        );
        assert_eq!(
            guard.plan_pointer_hold(&charge_ok, PointerHoldKind::LeftCharge, CastAim::Point { x: 110, y: 105 }, false, CastRepeat::Held)
                .map(|p| p.command.opcode()),
            Ok(0x08)
        );
    }

    /// Check held skills, charged items and Telekinesis object targeting.
    /// - Any right-hand non-passive skill (e.g. Nova 48, Inner Sight 8, Venom 278) forms `PointerHoldKind::RightGeneric`.
    /// - `delay_ticks` parses numeric `delay`/`localdelay` ticks from `skills.txt`.
    /// - Charged item hand skills (e.g. Arachnid Mesh Venom 278 on Necromancer) bypass `NotKnown` and mana checks.
    /// - Telekinesis (43) targets `UNIT_OBJECT` (2) via `C2S 0x0D`.
    #[test]
    fn generic_right_hold_charged_venom_delay_ticks_and_telekinesis() {
        let mut tsv = String::from("*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\taura\tdelay\tlocaldelay\n");
        for id in 0..=278u16 {
            let (intown, delay, localdelay) = match id {
                32 => ("1", "", "150"), // Valkyrie 6s
                43 => ("1", "", ""),    // Telekinesis
                48 => ("0", "", ""),    // Nova
                59 => ("0", "45", ""),  // Blizzard 1.8s
                278 => ("1", "", ""),   // Venom (Arachnid Mesh charges)
                _ => ("0", "", ""),
            };
            tsv.push_str(&format!("{id}\t0\t1\t8\t15\t0\t0\t0\t{intown}\t0\t{delay}\t{localdelay}\n"));
        }
        let table = SkillCosts::parse(&tsv).unwrap();
        assert_eq!(table.row(32).unwrap().delay_ticks, 150);
        assert_eq!(table.row(59).unwrap().delay_ticks, 45);
        assert_eq!(table.row(48).unwrap().delay_ticks, 0);

        let beam = CostRow { repeat: true, ..*table.row(48).unwrap() };
        assert_eq!([right_hold(&beam, false), right_hold(&beam, true), right_hold(table.row(48).unwrap(), true)], [true, false, true]);

        let origin = Position { x: 5000, y: 5000 };
        let aim_pt = Position { x: 5006, y: 5004 };
        let world = crate::world_feed::WorldIdentity { act: 0, area: 2, seed: 7 };
        let press = CastPress { right: true, free: true, ..CastPress::default() };

        // Generic continuous hold for Nova (48) and Venom (278).
        let nova_cast = PointerCast::press(press, None, Some(aim_pt), Some(48), Some(world), None).unwrap();
        assert_eq!(PointerHoldKind::from_press(&nova_cast), Some(PointerHoldKind::RightGeneric { skill: 48 }));
        let venom_cast = PointerCast::press(press, None, Some(aim_pt), Some(278), Some(world), None).unwrap();
        assert_eq!(PointerHoldKind::from_press(&venom_cast), Some(PointerHoldKind::RightGeneric { skill: 278 }));

        // Charged item skill (Necromancer casting Venom 278 with 0 hard ranks and 0 mana!).
        let guard = CastGuard::new(Some(table));
        let necro_skills = skills_with(&[(67, 1)]); // Teeth only; no Venom rank
        let none_unit = |_: u8, _: u32| None;
        let uncharged = CastFacts {
            player: Some(1), position: Some(origin), left_skill: None, right_skill: Some(278),
            mana: Some(0), skills: &necro_skills, unit_at: &none_unit, in_town: true,
            granted: &[], skill_delay: false, charged_hand: [false, false],
        };
        assert_eq!(guard.plan(&uncharged, CastHand::Right, CastAim::Point { x: 5006, y: 5004 }, false), Err(CastRefusal::NotKnown(278)));
        let charged = CastFacts { charged_hand: [false, true], ..uncharged };
        let planned = guard.plan(&charged, CastHand::Right, CastAim::Point { x: 5006, y: 5004 }, false).unwrap();
        assert_eq!((planned.skill, planned.command.opcode()), (278, 0x0C));

        // Telekinesis (43) targeting a Health Shrine (`unit_type = 2`, `unit_id = 99`).
        let tk_skills = skills_with(&[(TELEKINESIS, 1)]);
        let shrine_pos = Position { x: 5012, y: 5003 };
        let shrine_at = |t: u8, id: u32| (t == UNIT_OBJECT && id == 99).then_some(shrine_pos);
        let tk_facts = CastFacts {
            player: Some(1), position: Some(origin), left_skill: None, right_skill: Some(TELEKINESIS),
            mana: Some(50), skills: &tk_skills, unit_at: &shrine_at, in_town: false,
            granted: &[], skill_delay: false, charged_hand: [false; 2],
        };
        let tk_plan = guard.plan(&tk_facts, CastHand::Right, CastAim::Unit { unit_type: UNIT_OBJECT, unit_id: 99 }, false).unwrap();
        assert_eq!(tk_plan.command.encode(), [0x0D, 2, 0, 0, 0, 99, 0, 0, 0]);
        assert_eq!(tk_plan.target_subtile, [5012.0, 5003.0]);

        // Systemic LMB continuous hold for Attack (0) / bow skills: both LMB-on-monster and Shift+LMB stand.
        let monster = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(77), spawn: 1 };
        let lmb_monster = CastPress { left: true, free: true, ..CastPress::default() };
        let atk_target = PointerCast::press(lmb_monster, Some(monster), Some(aim_pt), Some(0), Some(world), None).unwrap();
        assert_eq!(
            PointerHoldKind::from_press(&atk_target),
            Some(PointerHoldKind::LeftGeneric { skill: 0, target: Some(monster), stand: false })
        );
        assert_eq!(PointerHoldKind::from_press(&atk_target).unwrap().unit_bound(), Some(monster));

        let lmb_shift = CastPress { left: true, shift: true, free: true, ..CastPress::default() };
        let atk_stand = PointerCast::press(lmb_shift, None, Some(aim_pt), Some(0), Some(world), None).unwrap();
        assert_eq!(
            PointerHoldKind::from_press(&atk_stand),
            Some(PointerHoldKind::LeftGeneric { skill: 0, target: None, stand: true })
        );
        assert_eq!(PointerHoldKind::from_press(&atk_stand).unwrap().unit_bound(), None);
    }
    #[test]
    fn fire_ball47_rmb_hold_continues_after_target_death() {
        use crate::monster_view::ActorKey;
        use d2_gs::monsters::ServerUnitId;

        let world = crate::world_feed::WorldIdentity { act: 0, area: 2, seed: 11 };
        let origin = Position { x: 5000, y: 5000 };
        let cursor_ground = Position { x: 5012, y: 5006 };
        let first = ActorKey { id: ServerUnitId(17), spawn: 1 };
        let second = ActorKey { id: ServerUnitId(18), spawn: 1 };

        let rmb = CastPress { right: true, free: true, ..CastPress::default() };
        let initial = PointerCast::press(rmb, Some(first), Some(cursor_ground), Some(FIRE_BALL), Some(world), None).unwrap();
        let kind = PointerHoldKind::from_press_with(&initial, true).expect("generic RMB Fire Ball hold");
        assert_eq!(kind, PointerHoldKind::RightGeneric { skill: FIRE_BALL });
        assert_eq!(kind.unit_bound(), None);
        assert!(kind.matches_shift(false) && kind.matches_shift(true));
        assert!(!kind.sorceress_only());

        let legacy = PointerHoldKind::from_press_with(&initial, false).expect("legacy unit-bound Fire Ball");
        assert_eq!(legacy, PointerHoldKind::RightFireBall { target: first, stand: false });
        assert_eq!(legacy.unit_bound(), Some(first));

        let mut cw = crate::world::ClientWorld::new("Sorc");
        cw.apply(&d2_gs::d2gs::WorldEvent::PlayerAssigned { id: 2, class: 1, name: b"Sorc".to_vec(), position: origin });
        let gesture = PointerHoldGesture {
            kind,
            edge: 5,
            weapon_set: crate::presentation::WeaponSet::One,
            owner: cw.hud.skill_owner.unwrap(),
            world,
            level: None,
            quick_vk: None,
        };

        let after_kill_ground = PointerCast::press(rmb, None, Some(cursor_ground), Some(FIRE_BALL), Some(world), None).unwrap();
        assert_eq!(
            after_kill_ground.route_hold_repeat(gesture, |_| false),
            PointerDispatch::Cast(CastAim::Point { x: cursor_ground.x, y: cursor_ground.y }),
        );

        let next_monster = PointerCast::press(rmb, Some(second), Some(cursor_ground), Some(FIRE_BALL), Some(world), None).unwrap();
        assert_eq!(
            next_monster.route_hold_repeat(gesture, |k| k == second),
            PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: second.id.0 }),
        );

        let guard = CastGuard::new(None);
        let skills = skills_with(&[(FIRE_BALL, 1)]);
        let unit_at = |t, id| (t == UNIT_MONSTER && id == second.id.0).then_some(Position { x: 5010, y: 5005 });
        let facts = CastFacts {
            player: Some(2), position: Some(origin), left_skill: None, right_skill: Some(FIRE_BALL),
            mana: Some(100), skills: &skills, unit_at: &unit_at, in_town: false, granted: &[], skill_delay: false,
            charged_hand: [false; 2],
        };
        let p_ground = guard.plan_pointer_hold(&facts, kind, CastAim::Point { x: cursor_ground.x, y: cursor_ground.y }, false, CastRepeat::Held).unwrap();
        assert_eq!(p_ground.command.opcode(), 0x0F);
        let p_next = guard.plan_pointer_hold(&facts, kind, CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: second.id.0 }, false, CastRepeat::Held).unwrap();
        assert_eq!(p_next.command.opcode(), 0x10);
        let p_next_shift = guard.plan_pointer_hold(&facts, kind, CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: second.id.0 }, true, CastRepeat::Held).unwrap();
        assert_eq!(p_next_shift.command.opcode(), 0x11);
    }

    #[test]
    fn melee_attack_skill_classification_excludes_movement_and_non_melee_skills() {
        let mut tsv = String::from(
            "skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\trange\tsrvdofunc\taura\tTargetCorpse\tTargetItem\tTargetAlly\tTargetPet\tscroll\n"
        );
        let spec: HashMap<u16, (&str, &str, u8, u8, u8, u8, u8, u8, u8, u8, u8)> = [
            (0, ("both", "1", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (1, ("h2h", "2", 0, 0, 1, 0, 0, 0, 0, 0, 0)),
            (2, ("rng", "3", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (6, ("rng", "1", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (10, ("h2h", "7", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (13, ("h2h", "", 1, 0, 0, 0, 0, 0, 0, 0, 0)),
            (24, ("h2h", "11", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (36, ("none", "1", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (41, ("none", "1", 0, 1, 0, 0, 0, 0, 0, 0, 0)),
            (47, ("none", "1", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (52, ("none", "24", 0, 0, 1, 0, 0, 0, 1, 1, 0)),
            (54, ("none", "27", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (73, ("h2h", "32", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (90, ("none", "55", 0, 0, 0, 0, 0, 1, 0, 0, 0)),
            (97, ("h2h", "150", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (98, ("none", "19", 0, 0, 1, 1, 0, 0, 0, 0, 0)),
            (106, ("h2h", "13", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (107, ("none", "67", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (126, ("h2h", "2", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (130, ("none", "68", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (131, ("h2h", "69", 0, 0, 0, 0, 1, 0, 0, 0, 0)),
            (132, ("none", "77", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (140, ("rng", "73", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (142, ("h2h", "72", 0, 0, 0, 0, 1, 0, 0, 0, 0)),
            (143, ("none", "78", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (147, ("h2h", "9", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (150, ("h2h", "75", 0, 0, 0, 0, 1, 0, 0, 0, 0)),
            (151, ("none", "76", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (220, ("none", "113", 0, 0, 1, 0, 0, 0, 0, 0, 1)),
            (248, ("h2h", "13", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (255, ("h2h", "42", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (275, ("rng", "52", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (500, ("h2h", "2", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            (501, ("h2h", "67", 0, 0, 0, 0, 0, 0, 0, 0, 0)),
        ].into_iter().collect();
        for id in 0..=501u16 {
            let (range, df, pas, rep, town, aura, corpse, item, ally, pet, scroll) =
                spec.get(&id).copied().unwrap_or(("none", "", 0, 0, 0, 0, 0, 0, 0, 0, 0));
            tsv.push_str(&format!("s{id}\t{id}\t1\t0\t8\t0\t0\t{pas}\t{rep}\t{town}\t{range}\t{df}\t{aura}\t{corpse}\t{item}\t{ally}\t{pet}\t{scroll}\n"));
        }
        let costs = SkillCosts::parse(&tsv).unwrap();

        for melee in [0, 10, 24, 73, 97, 106, 126, 147, 248, 255, 500] {
            assert!(costs.row(melee).unwrap().is_melee_attack(melee, false), "skill {melee} should be melee");
        }
        assert!(!costs.row(0).unwrap().is_melee_attack(0, true), "Attack with bow/crossbow is ranged");
        for excluded in [1, 2, 6, 13, 36, 41, 47, 52, 54, 90, 98, 107, 130, 131, 132, 140, 142, 143, 150, 151, 220, 275, 501] {
            assert!(!costs.row(excluded).unwrap().is_melee_attack(excluded, false), "skill {excluded} must not be melee ground-walk");
        }
    }

    #[test]
    fn pointer_hold_kind_matches_repeat_accepts_mid_hold_shift_and_rejects_mismatches() {
        use crate::monster_view::ActorKey;
        use d2_gs::monsters::ServerUnitId;

        let world = crate::world_feed::WorldIdentity { act: 0, area: 2, seed: 3 };
        let ground = Position { x: 5008, y: 5004 };
        let m1 = ActorKey { id: ServerUnitId(10), spawn: 1 };
        let m2 = ActorKey { id: ServerUnitId(11), spawn: 1 };

        let lmb = CastPress { left: true, free: true, ..CastPress::default() };
        let lmb_shift = CastPress { left: true, shift: true, free: true, ..CastPress::default() };
        let rmb_shift = CastPress { right: true, shift: true, free: true, ..CastPress::default() };

        let kind = PointerHoldKind::LeftGeneric { skill: 0, target: Some(m1), stand: false };
        let same_unit = PointerCast::press(lmb, Some(m1), Some(ground), Some(0), Some(world), None).unwrap();
        let shift_ground = PointerCast::press(lmb_shift, None, Some(ground), Some(0), Some(world), None).unwrap();
        let shift_unit = PointerCast::press(lmb_shift, Some(m1), Some(ground), Some(0), Some(world), None).unwrap();
        let shift_other_skill = PointerCast::press(lmb_shift, None, Some(ground), Some(106), Some(world), None).unwrap();
        let other_unit = PointerCast::press(lmb, Some(m2), Some(ground), Some(0), Some(world), None).unwrap();
        let rmb_other = PointerCast::press(rmb_shift, None, Some(ground), Some(0), Some(world), None).unwrap();

        assert!(kind.matches_repeat(&same_unit));
        assert!(kind.matches_repeat(&shift_ground));
        assert!(kind.matches_repeat(&shift_unit));
        assert!(!kind.matches_repeat(&shift_other_skill));
        assert!(!kind.matches_repeat(&other_unit));
        assert!(!kind.matches_repeat(&rmb_other));

        let stand_kind = PointerHoldKind::LeftGeneric { skill: 0, target: None, stand: true };
        assert!(stand_kind.matches_repeat(&shift_ground));
        assert!(!stand_kind.matches_repeat(&same_unit));

        let fb_kind = PointerHoldKind::LeftFireBall { target: m1, stand: false };
        let fb_shift = PointerCast::press(lmb_shift, None, Some(ground), Some(FIRE_BALL), Some(world), None).unwrap();
        assert!(!fb_kind.matches_repeat(&fb_shift));

        let mut cw = crate::world::ClientWorld::new("Pal");
        cw.apply(&d2_gs::d2gs::WorldEvent::PlayerAssigned { id: 1, class: 3, name: b"Pal".to_vec(), position: Position { x: 5000, y: 5000 } });
        let gesture = PointerHoldGesture {
            kind,
            edge: 1,
            weapon_set: crate::presentation::WeaponSet::One,
            owner: cw.hud.skill_owner.unwrap(),
            world,
            level: None,
            quick_vk: None,
        };
        assert_eq!(
            shift_ground.route_hold_repeat(gesture, |k| k == m1),
            PointerDispatch::Cast(CastAim::Point { x: ground.x, y: ground.y }),
        );
        assert_eq!(
            shift_unit.route_hold_repeat(gesture, |k| k == m1),
            PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: m1.id.0 }),
        );
        assert_eq!(shift_other_skill.route_hold_repeat(gesture, |k| k == m1), PointerDispatch::Ignore);
    }

    #[test]
    fn ranged_weapon_equipped_and_missile_only_melee_classification() {
        use crate::live_items::{Holder, LiveItems};
        use d2_items::items::{ItemAction, ItemFlags};
        use d2r_assets::item_catalog::{CatalogFiles, ItemCatalog};

        struct MemFiles<'a>(&'a [(&'a str, &'a [u8])]);
        impl CatalogFiles for MemFiles<'_> {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.iter().find(|(p, _)| p.eq_ignore_ascii_case(rel)).map(|(_, b)| b.to_vec()).ok_or_else(|| rel.to_string())
            }
            fn contains(&self, rel: &str) -> bool {
                self.0.iter().any(|(p, _)| p.eq_ignore_ascii_case(rel))
            }
        }
        let weapons = b"name\tcode\ttype\tstackable\nShort Bow\tsbw\tbow\t0\nLight Crossbow\tlxb\txbow\t0\nSling\tslg\tmiss\t0\nShort Sword\tssd\tswor\t0\nGas Potion\tgps\ttpot\t1\n";
        let itemtypes = b"ItemType\tCode\tEquiv1\tEquiv2\tThrowable\nWeapon\tweap\t\t\t0\nMelee\tmele\tweap\t\t0\nMissile\tmiss\tweap\t\t0\nThrown\tthro\tweap\t\t1\nBow\tbow\tmiss\t\t0\nCrossbow\txbow\tmiss\t\t0\nSword\tswor\tmele\t\t0\nMissilePotion\ttpot\tthro\t\t1\n";
        let files = MemFiles(&[
            ("data/global/excel/weapons.txt", weapons),
            ("data/global/excel/itemtypes.txt", itemtypes),
        ]);
        let catalog = std::sync::Arc::new(ItemCatalog::load(&files, "enUS"));

        let make_items = |cat: Option<std::sync::Arc<ItemCatalog>>, equipped: &[(u32, u8, &str)]| -> LiveItems {
            let mut items = LiveItems::new(cat);
            items.set_player(1);
            items.confirm_inventory_loaded();
            for &(id, body, code) in equipped {
                items.test_insert_equipped(id, Holder::Unit { unit_type: 0, unit_id: 1 }, body, code, ItemFlags(0), ItemAction::Equip, None);
            }
            items
        };

        let unloaded = LiveItems::new(Some(catalog.clone()));
        assert_eq!(ranged_weapon_equipped(&unloaded), None);
        assert_eq!(ranged_weapon_equipped(&make_items(Some(catalog.clone()), &[])), Some(false));
        assert_eq!(ranged_weapon_equipped(&make_items(Some(catalog.clone()), &[(1, 4, "ssd")])), Some(false));
        assert_eq!(ranged_weapon_equipped(&make_items(Some(catalog.clone()), &[(1, 4, "sbw")])), Some(true));
        assert_eq!(ranged_weapon_equipped(&make_items(Some(catalog.clone()), &[(1, 4, "lxb")])), Some(true));
        assert_eq!(ranged_weapon_equipped(&make_items(Some(catalog.clone()), &[(1, 4, "slg")])), Some(true));
        assert_eq!(ranged_weapon_equipped(&make_items(Some(catalog.clone()), &[(1, 4, "gps")])), Some(true));
        assert_eq!(ranged_weapon_equipped(&make_items(Some(catalog.clone()), &[(1, 4, "zzz")])), None);
        assert_eq!(ranged_weapon_equipped(&make_items(None, &[(1, 4, "ssd")])), None);
        assert_eq!(ranged_weapon_equipped(&make_items(Some(catalog.clone()), &[(1, 4, "sbw"), (2, 5, "zzz")])), Some(true));

        let mut tsv = String::from(
            "skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\trange\tsrvdofunc\titypea1\titypea2\n"
        );
        let rows: HashMap<u16, (&str, &str, &str)> = [
            (0, ("h2h", "bow", "")),
            (1, ("h2h", "xbow", "")),
            (2, ("h2h", "miss", "")),
            (3, ("h2h", "bow", "xbow")),
            (4, ("h2h", "mele", "bow")),
            (5, ("h2h", "", "")),
        ].into_iter().collect();
        for id in 0..=5u16 {
            let (range, it1, it2) = rows[&id];
            tsv.push_str(&format!("s{id}\t{id}\t1\t0\t8\t0\t0\t0\t0\t0\t{range}\t1\t{it1}\t{it2}\n"));
        }
        let costs = SkillCosts::parse(&tsv).unwrap();
        for missile_only in [0, 1, 2, 3] {
            assert!(!costs.row(missile_only).unwrap().is_melee_attack(missile_only, false));
            assert!(!costs.row(missile_only).unwrap().is_melee_attack(missile_only, true));
        }
        assert!(costs.row(4).unwrap().is_melee_attack(4, false));
        assert!(costs.row(5).unwrap().is_melee_attack(5, true));
    }

    #[test]
    fn weapon_restrictions_cover_skill_ids_above_511() {
        use crate::live_items::{Holder, LiveItems};
        use d2r_assets::item_catalog::{CatalogFiles, ItemCatalog};
        use d2_items::items::{ItemAction, ItemFlags};

        struct MemFiles<'a>(&'a [(&'a str, &'a [u8])]);
        impl CatalogFiles for MemFiles<'_> {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.iter().find(|(p, _)| p.eq_ignore_ascii_case(rel)).map(|(_, b)| b.to_vec()).ok_or_else(|| rel.to_string())
            }
            fn contains(&self, rel: &str) -> bool {
                self.0.iter().any(|(p, _)| p.eq_ignore_ascii_case(rel))
            }
        }
        let weapons = b"name\tcode\ttype\tstackable\nShort Bow\tsbw\tbow\t0\nShort Sword\tssd\tswor\t0\n";
        let armor = b"name\tcode\ttype\tstackable\n";
        let misc = b"name\tcode\ttype\tstackable\nArrows\taqv\tbowq\t1\n";
        let itemtypes = b"ItemType\tCode\tEquiv1\tEquiv2\tThrowable\nWeapon\tweap\t\t\t0\nMelee\tmele\tweap\t\t0\nMissile\tmiss\tweap\t\t0\nBow\tbow\tmiss\t\t0\nSword\tswor\tmele\t\t0\nArrowQuiver\tbowq\t\t\t0\n";
        let files = MemFiles(&[
            ("data/global/excel/weapons.txt", weapons),
            ("data/global/excel/armor.txt", armor),
            ("data/global/excel/misc.txt", misc),
            ("data/global/excel/itemtypes.txt", itemtypes),
        ]);
        let catalog = std::sync::Arc::new(ItemCatalog::load(&files, "enUS"));
        const HIGH: [u16; 5] = [512, 547, 724, 1110, 2048];
        let mut tsv = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\titypea1\n");
        for id in 0..=2048u16 {
            let itype = if HIGH.contains(&id) { "mele" } else { "" };
            tsv.push_str(&format!("s{id}\t{id}\t1\t0\t8\t0\t0\t0\t0\t{itype}\n"));
        }
        let guard = CastGuard::new(Some(SkillCosts::parse(&tsv).unwrap()));
        let with = |equipped: &[(u32, u8, &str)]| {
            let mut items = LiveItems::new(Some(catalog.clone()));
            items.set_player(1);
            for &(id, body, code) in equipped {
                let qty = (code == "aqv").then_some(100);
                items.test_insert_equipped(id, Holder::Unit { unit_type: 0, unit_id: 1 }, body, code, ItemFlags(0), ItemAction::Equip, qty);
            }
            guard.weapon_skills(&items, false)
        };
        let wrong = with(&[(1, 4, "sbw"), (2, 5, "aqv")]);
        let right = with(&[(1, 4, "ssd")]);
        for id in HIGH {
            assert!(wrong.blocks(id), "a bow blocks melee skill {id}");
            assert!(!right.blocks(id), "a sword allows melee skill {id}");
        }
        assert!(!wrong.blocks(511) && !wrong.blocks(513) && !wrong.blocks(u16::MAX));
        assert_eq!(WeaponSkillAvailability::default().blocked.capacity(), 0);
    }

    #[test]
    fn whirlwind_and_charge_follow_the_row_functions_on_any_id() {
        let mut tsv = String::from(
            "skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\trange\tsrvdofunc\tsrvstopfunc\tcltdofunc\tcltstfunc\tcltstopfunc\n",
        );
        for id in 0..=724u16 {
            let funcs = match id {
                27 => "76\t\t\t\t",
                68 => "\t1\t\t\t",
                100 => "\t\t45\t\t",
                101 => "\t\t\t31\t",
                724 => "\t\t\t\t1",
                200 => "67\t\t\t\t",
                201 => "\t\t37\t\t",
                202 => "\t\t\t25\t",
                _ => "\t\t\t\t",
            };
            tsv.push_str(&format!("s{id}\t{id}\t1\t0\t8\t0\t0\t0\t0\th2h\t{funcs}\n"));
        }
        let costs = SkillCosts::parse(&tsv).unwrap();
        let guard = CastGuard::new(Some(costs.clone()));
        for id in [27, 68, 100, 101, 724] {
            assert!(costs.is_whirlwind(id) && guard.is_whirlwind(id), "skill {id}");
            assert!(!guard.is_charge(id) && !costs.row(id).unwrap().is_melee_attack(id, false), "skill {id}");
        }
        for id in [200, 201, 202] {
            assert!(guard.is_charge(id) && !guard.is_whirlwind(id), "skill {id}");
            assert!(!costs.row(id).unwrap().is_melee_attack(id, false), "skill {id}");
        }
        assert!(!guard.is_whirlwind(WHIRLWIND) && !guard.is_charge(CHARGE) && !guard.is_whirlwind(2000));
        assert!(CastGuard::default().is_whirlwind(WHIRLWIND) && CastGuard::default().is_charge(CHARGE));
        for id in [TELEPORT, LEAP, LEAP_ATTACK, DRAGON_FLIGHT, 375, 381] {
            let row = costs.row(id).unwrap();
            assert!(!row.is_melee_attack_with(id, false, true), "retail skill {id}");
            assert!(row.is_melee_attack_with(id, false, false), "repurposed skill {id}");
        }
    }

    #[test]
    fn repurposed_ids_take_no_retail_skill_presentation() {
        for skill in [375, 379, 381, 382] {
            assert!(warlock_unit_skill_with(skill, true));
            assert!(!warlock_unit_skill_with(skill, false));
        }
        let mut tsv = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tTargetableOnly\n");
        for id in 0..=382u16 {
            tsv.push_str(&format!("s{id}\t{id}\t1\t0\t8\t0\t0\t0\t0\t0\n"));
        }
        let costs = SkillCosts::parse(&tsv).unwrap();
        let world = crate::world_feed::WorldIdentity { act: 0, area: 2, seed: 42 };
        let ground = Position { x: 5015, y: 5010 };
        let rmb = CastPress { right: true, free: true, ..CastPress::default() };
        let press = |skill| PointerCast::press(rmb, None, Some(ground), Some(skill), Some(world), None).unwrap();
        for skill in [375, 379, 381, 382] {
            assert!(!costs.allows_left_ground_hold_with(skill, true));
            assert!(costs.allows_left_ground_hold_with(skill, false));
            let cast = press(skill);
            let route = |retail| cast.route_with(Some(skill), Some(world), |_| true, |s| warlock_unit_skill_with(s, retail));
            assert_eq!(route(true), PointerDispatch::Ignore);
            assert_eq!(route(false), PointerDispatch::Cast(CastAim::Point { x: ground.x, y: ground.y }));
            assert_eq!(PointerHoldKind::from_press_identity(&cast, true, true), None);
            assert_eq!(PointerHoldKind::from_press_identity(&cast, true, false), Some(PointerHoldKind::RightGeneric { skill }));
        }
        for skill in [FIRE_BOLT, FIRE_BALL, TELEPORT, CHARGE] {
            let kind = PointerHoldKind::from_press_identity(&press(skill), true, false);
            assert_eq!(kind, Some(PointerHoldKind::RightGeneric { skill }), "skill {skill}");
        }
        assert_eq!(PointerHoldKind::from_press_identity(&press(FIRE_BALL), false, false), None);
        assert!(telekinesis_skill(Some(TELEKINESIS), true));
        assert!(!telekinesis_skill(Some(TELEKINESIS), false));
    }

    #[test]
    fn id_keyed_input_sites_follow_row_identity() {
        for skill in [FIRE_BOLT, TELEKINESIS, FIRE_BALL, TELEPORT, BASH, DRAGON_FLIGHT] {
            assert!(is_vanilla_with(Some(skill), skill, |id| id == u32::from(skill)), "retail {skill}");
            assert!(!is_vanilla_with(Some(skill), skill, |_| false), "repurposed {skill}");
            assert!(!is_vanilla_with(Some(skill + 1), skill, |_| true), "another skill than {skill}");
            assert!(!is_vanilla_with(None, skill, |_| true));
        }
    }

    #[test]
    fn a_classless_fire_row_holds_on_any_class() {
        let costs = |class: &str| {
            let mut tsv = String::from("skill\t*Id\tcharclass\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\n");
            for id in 0..=FIRE_BALL {
                tsv.push_str(&format!("s{id}\t{id}\t{class}\t1\t0\t8\t0\t0\t0\t0\n"));
            }
            SkillCosts::parse(&tsv).unwrap()
        };
        let target = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(7), spawn: 1 };
        for kind in [
            PointerHoldKind::RightFireBolt,
            PointerHoldKind::RightFireBallGround,
            PointerHoldKind::LeftFireBall { target, stand: false },
            PointerHoldKind::RightFireBall { target, stand: false },
        ] {
            assert!(kind.sorceress_only_with(Some(&costs("sor"))), "{kind:?}");
            assert!(!kind.sorceress_only_with(Some(&costs(""))), "{kind:?}");
            assert!(kind.sorceress_only_with(None), "{kind:?}");
        }
        assert!(!PointerHoldKind::RightTeleport.sorceress_only_with(Some(&costs("sor"))));
    }

    #[test]
    fn modded_tables_classify_the_colliding_ids() {
        use d2r_assets::skill_identity::SkillIdentity;
        let excel = |root: &str, name: &str| std::fs::read(format!("{root}/{name}")).ok();
        let (Ok(mod_dir), Ok(base_dir)) = (std::env::var("D2R_TEST_MOD_DIR"), std::env::var("D2R_TEST_BASE_DIR")) else { return };
        let modded = format!("{mod_dir}/data/global/excel");
        let base = format!("{base_dir}/data/global/excel");
        let (Some(skills), Some(states), Some(missiles), Some(base_skills), Some(base_states), Some(base_missiles)) = (
            excel(&modded, "skills.txt"), excel(&modded, "states.txt"), excel(&modded, "missiles.txt"),
            excel(&base, "skills.txt"), excel(&base, "states.txt"), excel(&base, "missiles.txt"),
        ) else {
            eprintln!("skipped: mod or installed tables are absent");
            return;
        };
        let identity = SkillIdentity::from_tables(&skills, &base_skills, &missiles, &base_missiles);
        let retail = |id| identity.is_retail(id);
        for skill in [TELEKINESIS, FIRE_BALL, 254, 259, 265, 269, 274, DRAGON_FLIGHT, 280] {
            assert!(!is_vanilla_with(Some(skill), skill, retail), "repurposed {skill}");
        }
        for skill in [FIRE_BOLT, TELEPORT, BASH] {
            assert!(is_vanilla_with(Some(skill), skill, retail), "unchanged {skill}");
        }
        let costs = SkillCosts::parse(&String::from_utf8_lossy(&skills)).unwrap();
        assert!(!PointerHoldKind::RightFireBolt.sorceress_only_with(Some(&costs)));
        let base_costs = SkillCosts::parse(&String::from_utf8_lossy(&base_skills)).unwrap();
        assert!(PointerHoldKind::RightFireBolt.sorceress_only_with(Some(&base_costs)));
        use crate::play::cast_missile_sounds::druid_states_in;
        assert_eq!(druid_states_in(&states), [false, false]);
        assert_eq!(druid_states_in(&base_states), [true, true]);
    }
}
