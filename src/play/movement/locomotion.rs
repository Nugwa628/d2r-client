//! The player's locomotion mode, ground speed and animation rate (presentation only; the server's
//! positions stay the truth, `super` module note).
//!
//! # Player modes
//!
//! - A run request stays RUN in town and in the field. With zero stamina it
//!   becomes TOWNWALK in town, else WALK. A walk request is TOWNWALK in town, else WALK.
//! - A standing player is TOWNNEUTRAL in town and NEUTRAL elsewhere.
//! - The D2R state machines name these `State_Neutral` (modeId 1), `State_Walk` (2), `State_Run` (3),
//!   `State_TownNeutral` (5) and `State_TownWalk` (6) (installed `sorceress_state_machine.json`).
//! - Other players use 0x01 / 0x17 in 0x0F and 0x00 / 0x18 in 0x10 for walk / run.
//!   Assume a walk in town uses TOWNWALK. A separate town code remains unconfirmed.
//!
//! # Ground speed
//!
//! - velocity percent = FRW' + stat 67 `velocitypercent`, at least 25. FRW' = `frw * 150 / (frw + 150)` of stat 96
//!   `item_fastermovevelocity` from items and skills.
//! - Stat 67 starts at 100 for a player, plus `100 * RunVelocity / WalkVelocity - 100` while running
//!   (the run state's stat list), plus states and items (cold, slow, Burst of Speed ...).
//! - path velocity = velocity percent * (charstats `WalkVelocity` << 8) / 100 (integer). It moves
//!   `path velocity / 4096` subtiles per 25 Hz game frame: walk 6 = 1536 = 9.375 subtiles/s, run = 2304 = 14.0625.
//!
//! # Animation rate (the 3D clip)
//!
//! Scale the clip by path velocity divided by 256 and by the class velocity for the mode
//! (`RunVelocity` for RUN and `WalkVelocity` for walking). Base and standing rates are 1.0.
//!
//! The installed Sorceress `hth_townwalk` and `hth_run` clips contain 16 and 17 samples at
//! 30 Hz. Whether retail advances one sample per 25 Hz game frame remains unresolved.
//! For comparison, `D2R_LOCO_TICK25=1` scales moving modes by 25/30 ([`tick25_on`]).
//! The default uses the table speed.
//!
//! The client knows stat 96 and the non-base part of stat 67 only from the confirmed totals of its items and states
//! (`ResistanceFeed::stat_totals`); before the join completes they count 0 (UNRESOLVED until then). Other players' FRW
//! is not known to the client (their items are not all sent), so their rate is the base rate (UNRESOLVED).

/// The player locomotion modes the client draws (module note).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Locomotion {
    #[default]
    Neutral,
    TownNeutral,
    Walk,
    TownWalk,
    Run,
}

impl Locomotion {
    /// The classic mode choice (module note). `moving`: a move is in progress; `run`: it was asked as a run.
    pub fn choose(moving: bool, run: bool, in_town: bool, stamina_zero: bool) -> Self {
        match (moving, run && !stamina_zero, in_town) {
            (false, _, true) => Self::TownNeutral,
            (false, _, false) => Self::Neutral,
            (true, true, _) => Self::Run,
            (true, false, true) => Self::TownWalk,
            (true, false, false) => Self::Walk,
        }
    }

    /// Another player's mode from a 0x0F / 0x10 mode code (`PlayerMessage`), None for a non-locomotion code.
    pub fn of_other(code: u8, in_town: bool) -> Option<Self> {
        use d2_gs::movement::PlayerMessage;
        match PlayerMessage::of(code) {
            PlayerMessage::Walk => Some(Self::choose(true, false, in_town, false)),
            PlayerMessage::Run => Some(Self::Run),
            PlayerMessage::Neutral => Some(Self::choose(false, false, in_town, false)),
            _ => None,
        }
    }

    pub fn moving(self) -> bool {
        matches!(self, Self::Walk | Self::TownWalk | Self::Run)
    }

    /// The installed state machine state of the mode.
    pub fn state(self) -> &'static str {
        match self {
            Self::Neutral => "State_Neutral",
            Self::TownNeutral => "State_TownNeutral",
            Self::Walk => "State_Walk",
            Self::TownWalk => "State_TownWalk",
            Self::Run => "State_Run",
        }
    }
}

/// The confirmed movement stats of the local player (module note).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpeedStats {
    /// Stat 96 `item_fastermovevelocity` total.
    pub frw: i32,
    /// Stat 67 `velocitypercent`: the server's base value when it sent one (attribute), else None (100).
    pub velocity_base: Option<i32>,
    /// Stat 67 from items and states (the total minus the base attribute).
    pub velocity_extra: i32,
}

impl SpeedStats {
    /// From the totals (`(stat, value)`, ascending or not) and the attributes the server sent.
    pub fn of(totals: &[(u16, i32)], attributes: &std::collections::BTreeMap<u16, u32>) -> Self {
        let total = |id: u16| totals.iter().find(|(s, _)| *s == id).map_or(0, |(_, v)| *v);
        let base = attributes.get(&VELOCITY_PERCENT).map(|v| *v as i32);
        Self { frw: total(FASTER_MOVE_VELOCITY), velocity_base: base, velocity_extra: total(VELOCITY_PERCENT) - base.unwrap_or(0) }
    }
}

/// itemstatcost.txt `velocitypercent`.
pub const VELOCITY_PERCENT: u16 = 67;
/// itemstatcost.txt `item_fastermovevelocity`.
pub const FASTER_MOVE_VELOCITY: u16 = 96;
/// Diminishing returns base for faster run/walk.
const FRW_BASE: i32 = 150;
/// Player base for stat 67.
const PLAYER_VELOCITY_PERCENT: i32 = 100;
/// Minimum movement velocity percent.
const MIN_VELOCITY_PERCENT: i32 = 25;

/// charstats `WalkVelocity` / `RunVelocity` of one class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassVelocity {
    pub walk: u16,
    pub run: u16,
}

/// The mode's ground speed and clip rate (module note).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    pub locomotion: Locomotion,
    /// Velocity percent (stat 67 + FRW').
    pub velocity_percent: i32,
    /// Path velocity in units of 1/4096 subtile per game frame.
    pub path_velocity: i32,
    pub subtiles_per_second: f32,
    /// The 3D clip playback rate (1.0 = the clip's own cadence).
    pub rate: f32,
}

/// HYPOTHESIS H25 (module note): one 30 Hz clip sample per 25 Hz game frame.
pub const TICK25_SCALE: f32 = 25. / 30.;

/// Optional 25 Hz comparison (`D2R_LOCO_TICK25=1`). Default to the table speed.
pub fn tick25_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_LOCO_TICK25").is_ok_and(|v| v.trim() == "1"))
}

/// Moving clip rate `path / 256 / divisor`, scaled by 25/30 with `tick25`.
pub fn clip_rate(path_velocity: i32, divisor: i32, tick25: bool) -> f32 {
    let rate = if divisor <= 0 { 1. } else { path_velocity as f32 / 256. / divisor as f32 };
    if tick25 { rate * TICK25_SCALE } else { rate }
}

/// Effective faster run/walk bonus after diminishing returns.
pub fn frw_effective(frw: i32) -> i32 {
    if frw == 0 || frw + FRW_BASE == 0 { frw } else { frw * FRW_BASE / (frw + FRW_BASE) }
}

impl Motion {
    pub fn of(locomotion: Locomotion, class: ClassVelocity, stats: SpeedStats) -> Option<Self> {
        if class.walk == 0 {
            return None;
        }
        let (walk, run) = (i32::from(class.walk), i32::from(class.run));
        let running = if locomotion == Locomotion::Run { 100 * run / walk - 100 } else { 0 };
        let stat67 = stats.velocity_base.unwrap_or(PLAYER_VELOCITY_PERCENT) + stats.velocity_extra + running;
        let velocity_percent = (frw_effective(stats.frw) + stat67).max(MIN_VELOCITY_PERCENT);
        let path_velocity = velocity_percent * (walk << 8) / 100;
        let subtiles_per_second = path_velocity as f32 / 4096. * d2_gs::movement::GAME_FRAMES_PER_SECOND;
        let rate = if !locomotion.moving() {
            1.
        } else {
            let divisor = if locomotion == Locomotion::Run { run } else { walk };
            clip_rate(path_velocity, divisor, tick25_on()) // Optional 25 Hz comparison.
        };
        Some(Self { locomotion, velocity_percent, path_velocity, subtiles_per_second, rate })
    }
}

/// The engine's locomotion of the local hero now (world frame, drawing only): the travel mode while the
/// predicted path runs, else the standing mode.
#[cfg(feature = "world")]
pub fn hero_motion(view: &super::MovementView, now: std::time::Instant) -> d2r_render::locomotion::HeroMotion {
    use d2r_render::locomotion::Locomotion as L;
    let (mode, rate) = view.locomotion_at(now);
    let mode = match mode {
        Locomotion::Neutral => L::Neutral,
        Locomotion::TownNeutral => L::TownNeutral,
        Locomotion::Walk => L::Walk,
        Locomotion::TownWalk => L::TownWalk,
        Locomotion::Run => L::Run,
    };
    d2r_render::locomotion::HeroMotion { mode, rate }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const SORC: ClassVelocity = ClassVelocity { walk: 6, run: 9 };

    #[test]
    fn the_classic_mode_choice() {
        use Locomotion::*;
        assert_eq!(Locomotion::choose(false, true, false, false), Neutral);
        assert_eq!(Locomotion::choose(false, false, true, false), TownNeutral);
        assert_eq!(Locomotion::choose(true, false, false, false), Walk);
        assert_eq!(Locomotion::choose(true, false, true, false), TownWalk);
        assert_eq!(Locomotion::choose(true, true, false, false), Run);
        assert_eq!(Locomotion::choose(true, true, true, false), Run, "a run in town stays a run");
        assert_eq!(Locomotion::choose(true, true, false, true), Walk, "no stamina: walk");
        assert_eq!(Locomotion::choose(true, true, true, true), TownWalk);
        assert_eq!(Locomotion::of_other(0x01, false), Some(Walk));
        assert_eq!(Locomotion::of_other(0x01, true), Some(TownWalk));
        assert_eq!(Locomotion::of_other(0x17, true), Some(Run));
        assert_eq!(Locomotion::of_other(0x07, true), Some(TownNeutral));
        assert_eq!(Locomotion::of_other(0x06, false), None, "get hit is no locomotion");
        assert_eq!(Run.state(), "State_Run");
        assert_eq!(TownWalk.state(), "State_TownWalk");
    }

    /// By default the walk and run cycles use the table rate (`path / 256 / divisor`, no
    /// 25 / 30 factor): the 16-sample town walk and the 17-sample run at their 30 Hz timeStep take 0.533 s and 0.567 s
    /// at base speed, and every speed scales the clip by the table law alone.
    #[test]
    fn the_default_cycle_is_the_table_rate() {
        assert!(!tick25_on(), "D2R_LOCO_TICK25 is OFF by default");
        let cycle = |samples: f32, rate: f32| samples / 30. / rate;
        let base = SpeedStats::default();
        let town = Motion::of(Locomotion::TownWalk, SORC, base).unwrap();
        let run = Motion::of(Locomotion::Run, SORC, base).unwrap();
        assert!((cycle(16., town.rate) - 16. / 30.).abs() < 1e-6, "town walk {}", cycle(16., town.rate));
        assert!((cycle(17., run.rate) - 17. / 30.).abs() < 1e-6, "run {}", cycle(17., run.rate));
        for stats in [base, SpeedStats { frw: 20, ..base }, SpeedStats { velocity_extra: -50, ..base }, SpeedStats { frw: 60, velocity_extra: 25, ..base }] {
            for (mode, divisor) in [(Locomotion::Walk, SORC.walk), (Locomotion::TownWalk, SORC.walk), (Locomotion::Run, SORC.run)] {
                let m = Motion::of(mode, SORC, stats).unwrap();
                let table = m.path_velocity as f32 / 256. / f32::from(divisor);
                assert!((m.rate - table).abs() < 1e-6, "{mode:?} {stats:?}: rate {} table {table}", m.rate);
                assert_eq!(m.rate, clip_rate(m.path_velocity, i32::from(divisor), false));
            }
        }
    }

    #[test]
    fn base_walk_and_run_play_their_clips_at_one() {
        let base = SpeedStats::default();
        let walk = Motion::of(Locomotion::Walk, SORC, base).unwrap();
        assert_eq!((walk.velocity_percent, walk.path_velocity), (100, 1536));
        assert_eq!(walk.subtiles_per_second, 9.375);
        assert_eq!(walk.rate, 1.);
        let run = Motion::of(Locomotion::Run, SORC, base).unwrap();
        assert_eq!((run.velocity_percent, run.path_velocity), (150, 2304), "expected running velocity");
        assert_eq!(run.subtiles_per_second, 14.0625);
        assert_eq!(run.rate, 1.);
        let town = Motion::of(Locomotion::TownWalk, SORC, base).unwrap();
        assert_eq!((town.path_velocity, town.rate), (1536, 1.));
        let stand = Motion::of(Locomotion::TownNeutral, SORC, base).unwrap();
        assert_eq!(stand.rate, 1.);
    }

    /// At 25 Hz the 16-sample walk and 17-sample run approximate 19 and 20 frames at 30 fps within 2%.
    #[test]
    fn the_tick25_rate_matches_the_capture_cycle() {
        let cycle = |samples: f32, rate: f32| samples / 30. / rate;
        let (walk, run) = (clip_rate(1536, 6, true), clip_rate(2304, 9, true));
        assert!((cycle(16., walk) - 0.64).abs() < 1e-4 && (cycle(17., run) - 0.68).abs() < 1e-4);
        assert!((cycle(16., walk) / (19. / 30.) - 1.).abs() < 0.02, "walk within 2%");
        assert!((cycle(17., run) / (20. / 30.) - 1.).abs() < 0.025, "run within 2.5%");
        let (src_walk, src_run) = (clip_rate(1536, 6, false), clip_rate(2304, 9, false));
        assert_eq!((src_walk, src_run), (1., 1.));
        assert!(cycle(16., src_walk) / (19. / 30.) < 0.85, "the source rule is about 16% fast");
        assert!(!tick25_on(), "table speed is the default with 25/30 scaling off");
        // The optional 25/30 factor preserves the proportional effect of movement speed changes.
        for (path, divisor) in [(2565, 9), (1797, 6), (384, 6), (3072, 9)] {
            let (h, s) = (clip_rate(path, divisor, true), clip_rate(path, divisor, false));
            assert!((h / s - TICK25_SCALE).abs() < 1e-6 && (s - path as f32 / 256. / divisor as f32).abs() < 1e-6);
        }
    }

    #[test]
    fn frw_diminishes_and_speeds_path_and_clip_together() {
        assert_eq!(frw_effective(0), 0);
        assert_eq!(frw_effective(20), 17, "20 * 150 / 170");
        assert_eq!(frw_effective(150), 75);
        let stats = SpeedStats { frw: 20, ..Default::default() };
        let run = Motion::of(Locomotion::Run, SORC, stats).unwrap();
        assert_eq!((run.velocity_percent, run.path_velocity), (167, 2565));
        assert!((run.rate - 2565. / 256. / 9.).abs() < 1e-6);
        // the clip rate follows the ground speed exactly: stride per second / base stride
        let base = Motion::of(Locomotion::Run, SORC, SpeedStats::default()).unwrap();
        assert!((run.rate / base.rate - run.subtiles_per_second / base.subtiles_per_second).abs() < 1e-6);
        let walk = Motion::of(Locomotion::Walk, SORC, stats).unwrap();
        assert_eq!(walk.path_velocity, 117 * 1536 / 100);
    }

    #[test]
    fn slows_floor_at_25_percent_and_a_sent_base_is_not_counted_twice() {
        let frozen = SpeedStats { velocity_extra: -200, ..Default::default() };
        assert_eq!(Motion::of(Locomotion::Walk, SORC, frozen).unwrap().velocity_percent, 25);
        let cold = SpeedStats { velocity_extra: -50, ..Default::default() };
        let run = Motion::of(Locomotion::Run, SORC, cold).unwrap();
        assert_eq!(run.velocity_percent, 100);
        let mut attributes = BTreeMap::new();
        attributes.insert(67u16, 100u32);
        let s = SpeedStats::of(&[(67, 100), (96, 30)], &attributes);
        assert_eq!(s, SpeedStats { frw: 30, velocity_base: Some(100), velocity_extra: 0 });
        let s = SpeedStats::of(&[(67, -50)], &BTreeMap::new());
        assert_eq!(s, SpeedStats { frw: 0, velocity_base: None, velocity_extra: -50 });
        assert_eq!(Motion::of(Locomotion::Walk, ClassVelocity { walk: 0, run: 0 }, s), None);
    }
}
