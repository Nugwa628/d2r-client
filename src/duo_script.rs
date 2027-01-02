//! The two-client party, chat and player trade run (a test driver, off unless set).
//!
//! **Armed only by the test launcher** (`--test-drivers`) and `D2R_DUO_SCRIPT=<file>`. Two connected clients of
//! one game each run their own role file; they meet only through the server: every await step reads confirmed
//! state (the 0x5B / 0x8B / 0x8C / 0x8D roster, the 0x77 / 0x78 / 0x79 trade view, the message log, the item
//! registry, the other player's unit), and every acting step goes through the window's own actions
//! (`Action::PartyInvite`, `Action::InteractPlayer`, `Action::Wire` with the trade buttons and the typed chat line
//! through [`crate::wire::chat_input::parse_line`], `Action::TradeItem`, `Action::Move`), so the game state
//! owner's guards decide what is written.
//!
//! **File:** one step per line, `#` starts a comment. `case <name>` starts a case; the other lines are
//! `<timeout_ms> <Verb> [args]`. A case passes when all its steps pass; the first step that does not pass within its
//! timeout fails the case and the case's remaining steps are skipped. `Wait` passes when its time is up.
//!
//! | verb | passes when |
//! |---|---|
//! | `Partner` | the world is ready and another roster player has a tracked unit (the partner) |
//! | `Near D` | the partner is within `D` subtiles (runs toward it every [`NEAR_REPEAT_MS`]) |
//! | `OpenPortal`, `Portal L` | use a carried Town Portal tome (check the charge separately), or take the nearest open blue portal and wait for level L |
//! | `Walk DX DY [walk]` | the hero is within [`ARRIVE`] subtiles of its start plus (DX, DY) (one run, or walk) |
//! | `SeeTravel` | the partner's drawn unit travelled (walk or run) and then stood |
//! | `Waypoint L` | the hero stands in level `L` (else: runs to the town waypoint, operates it, travels to `L` from the menu; while no town waypoint was assigned (0x51) it runs to the [`WP_SEARCH`] points around its start) |
//! | `Invite`, `Accept`, `LeaveParty` | sent (the Party screen's buttons) |
//! | `Hostile on/off`, `Squelch on/off` | sent (the Party screen's toggles, 0x5D) |
//! | `Loot on/off` | request permission change through the Party screen's hardcore loot action |
//! | `AwaitParty in/out/invited/inviting` | the roster: one party / not / the partner invited us (state 2) / we invited (4) |
//! | `AwaitRelation to/from hostile/squelch/loot on/off` | the published flags toward / from the partner |
//! | `Say T`, `Whisper T`, `Overhead T` | the typed line (`T`, `/w <partner> T`, `!T`) was sent; `Say ?T` asks Clanker |
//! | `AwaitLog T`, `NoLog T` | a message log line holds `T` / none did until the timeout |
//! | `AwaitOverhead T` | the partner's unit shows an overhead text holding `T` |
//! | `NoOverhead T` | no overhead text of the partner's unit held `T` until the timeout (fails at the first one) |
//! | `TradeRequest` | sent (the press on the partner, client 0x13 unit type 0) |
//! | `AwaitTrade S[,S..]` | the trade window state is one of them (0: no window) |
//! | `AwaitPartnerName` | 0x78 named the partner |
//! | `TradeAgree`, `TradeDecline`, `TradeCancelRequest`, `TradeClose`, `TradeAccept`, `TradeUnaccept`, `TradeGold N` | the trade button went to the guard |
//! | `TradeOffer [CODE]` | a 1x1 bag item (of `CODE`, any size into an empty grid; `received`: of the code the partner gave last) was handed to our grid's planner |
//! | `AwaitOurItem`, `AwaitTheirItem` | the offered item stands in our grid / an item stands in the partner's grid |
//! | `AwaitOurGold N`, `AwaitTheirGold N` | 0x79 confirmed our / the partner's trade gold |
//! | `AwaitPartnerAccepted`, `AwaitUnlocked` | the partner's accept is lit / no accept lockout (0x77 0x0E) for [`STEADY_MS`] |
//! | `AwaitClosed done/cancel/declined` | a window opened since the last such step, and closed with 0x77 0x0D / 0x0C / 0x02 |
//! | `AwaitNoRoom local/partner` | the open window's last no-room answer was 0x77 0x09 (our inventory) / 0x0A (the partner's) |
//! | `Mark` | remembers the carried gold and the item codes the character holds |
//! | `GoldDelta N` | the carried gold moved by `N` (signed) since `Mark` |
//! | `Received`, `Gave` | the partner's offered code / our offered item came / went since `Mark` |
//! | `Kept` | our trade page is empty and the character holds at least as many of the offered code as at `Mark` |
//! | `Panel party/inventory` | the window toggled that panel; a tab of the editor (`items` and so on) or Clanker (`chat`, `voice`, `clanker-settings`) opens, or closes when it is shown |
//! | `Talk FILE` | the WAV file (16 kHz, 16 bit, mono) was given to Clanker as if it was spoken with the voice key held |
//! | `Launch MOD PROMPT` | Clanker started the talk of that mod, as its button does |
//! | `Shot NAME` | the next presented frame was written to the dump folder (`D2R_DUO_SCRIPT_DUMP`); never fails |
//! | `Select right/left SKILL` | the server confirmed SKILL in that hand (the window's skill select; sent again every [`RESELECT_MS`]) |
//! | `Cast right/left TARGET [N [EVERY_MS]]` | N casts (default 1, every [`CAST_EVERY_MS`]) went to the window's cast path; TARGET: `partner`, `self` (at the hero's own subtile), `monster` (the nearest living hostile monster within [`HUNT_RANGE`]; waits for one), `point DX DY` (from the hero) |
//! | `Hunt D` | a living hostile monster stands within `D` subtiles (runs toward the nearest one seen, else to the [`WP_SEARCH`] points) |
//! | `Spot`, `Back D` | remembers the hero's position / the hero stands within `D` subtiles of it (runs back every [`NEAR_REPEAT_MS`]) |
//! | `MarkXp`, `XpGained` | remembers the experience (stat 13) / it rose since `MarkXp` |
//! | `AwaitPartnerState S on/off` | the partner's published states (0xAA / 0xA7 / 0xA8 / 0xA9) hold state `S` / not |
//! | `AwaitPartnerRate fcr/attack/velocity CMP N` | the partner's derived rate compares (`=`, `>`, `<`, `>=`, `<=`) to `N` |
//! | `AwaitQuantity SKILL CMP N` | our confirmed item-skill quantity (0x22, e.g. 220 the Town Portal tome; none is 0) compares to `N` |
//! | `AwaitPartnerCast SKILL` | the server published a cast of SKILL by the partner (0x4C / 0x4D) since the step began |
//! | `Record on/off` | the in-window recorder was toggled (the record key's script press), if it was not already in that state |
//! | `Wait`, `Leave` | |
//!
//! Output: one `duo:` line per step and per case (`duo: case NAME PASS` / `FAIL at <verb>: <why>`) and a summary.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};

use d2_gs::d2gs::Position;
use d2_gs::party_roster::{relation, RelationKind};

use crate::casts::CastFeed;
use crate::presentation::{Action, Location};
use crate::trade_actions::TradeItemMove;
use crate::wire::chat_input::{parse_line, ChatLine};
use crate::wire::commands::WireCommand;
use crate::wire::player_trade::{TradeButton, TradeView};

pub const ENV: &str = "D2R_DUO_SCRIPT";
pub const DUMP_ENV: &str = "D2R_DUO_SCRIPT_DUMP";
/// The world must have stayed ready this long before the first step.
const READY_HOLD_MS: u64 = 3000;
/// `Near`: a new run toward the partner every this often.
pub const NEAR_REPEAT_MS: u64 = 1500;
/// `Walk`: arrived within this many subtiles (Chebyshev).
pub const ARRIVE: i32 = 2;
/// `AwaitUnlocked`, `Partner`: the condition held this long.
pub const STEADY_MS: u64 = 1500;
/// `Waypoint`: operate the waypoint within this many subtiles; a new run toward it every [`NEAR_REPEAT_MS`]; operate
/// again when no menu opened this long after the last operate.
pub const WP_OPERATE_WITHIN: i32 = 4;
pub const WP_MENU_MS: u64 = 4000;
/// `Waypoint` before any town waypoint is in view: run to these offsets (subtiles) from the start in turn, one every
/// [`WP_SEARCH_MS`], until the server assigns one (rooms come into view as the hero moves). AUTHORED test route.
pub const WP_SEARCH: [(i32, i32); 12] =
    [(0, -40), (-40, 0), (0, 40), (40, 0), (-70, -70), (70, -70), (70, 70), (-70, 70), (0, -110), (-110, 0), (0, 110), (110, 0)];
pub const WP_SEARCH_MS: u64 = 4000;
/// `Select`: the select goes out again after this long without the server's confirmation.
pub const RESELECT_MS: u64 = 2500;
/// `Cast`: the default time between two casts of one step.
pub const CAST_EVERY_MS: u64 = 900;
/// `Cast monster`, `Hunt`: monsters farther than this (subtiles) are not considered.
pub const HUNT_RANGE: i32 = 60;
/// objects.txt classes of the five town waypoints (Act I..V).
const TOWN_WAYPOINTS: [u16; 5] = [119, 156, 237, 398, 429];

/// tcpip-mp 1212: the games this process entered (a rejoin from the character select makes a new world).
static GAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// tcpip-mp 1212: the role file of the process's `game`-th game: `<stem>-g<game>.txt` beside `path` when it exists
/// (a rejoin runs its own steps), else `path`.
pub fn game_script(path: PathBuf, game: u32) -> PathBuf {
    if game < 2 {
        return path;
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let numbered = path.with_file_name(format!("{stem}-g{game}{ext}"));
    if numbered.is_file() { numbered } else { path }
}

/// The window's panel toggles the script asks for, taken by the next drawn frame (`presentation::window`).
pub static PANEL_TOGGLE: AtomicU16 = AtomicU16::new(0);
pub const PANEL_PARTY: u16 = 1;
pub const PANEL_INVENTORY: u16 = 2;
/// The bit of the theorycrafter editor's first tab; its other tabs and those of Clanker follow.
pub const PANEL_EDITOR: u16 = 4;
pub const EDITOR_TABS: [&str; 5] = ["items", "hero", "monsters", "damage", "settings"];
pub const CLANKER_TABS: [&str; 3] = ["chat", "voice", "clanker-settings"];
/// The recording the script wants spoken, taken by the next drawn frame.
pub static TALK: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartyWant {
    In,
    Out,
    InvitedBy,
    Inviting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    Done,
    Cancel,
    Declined,
}

impl Closed {
    fn action(self) -> u8 {
        match self {
            Closed::Done => 0x0D,
            Closed::Cancel => 0x0C,
            Closed::Declined => 0x02,
        }
    }
}

/// `Cast` targets (module note).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CastTarget {
    Partner,
    Own,
    Monster,
    Point(i32, i32),
}

/// `AwaitPartnerRate` kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateKind {
    Fcr,
    Attack,
    Velocity,
}

/// `AwaitPartnerRate` comparisons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Gt,
    Lt,
    Ge,
    Le,
}

impl Cmp {
    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "=" | "==" => Self::Eq,
            ">" => Self::Gt,
            "<" => Self::Lt,
            ">=" => Self::Ge,
            "<=" => Self::Le,
            _ => return None,
        })
    }

    fn holds(self, a: i64, b: i64) -> bool {
        match self {
            Self::Eq => a == b,
            Self::Gt => a > b,
            Self::Lt => a < b,
            Self::Ge => a >= b,
            Self::Le => a <= b,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verb {
    Partner,
    Near(i32),
    Walk { dx: i32, dy: i32, run: bool },
    SeeTravel,
    Waypoint(u16),
    OpenPortal,
    Portal(u16),
    Invite,
    Accept,
    LeaveParty,
    Loot(bool),
    Relation { kind: RelationKind, on: bool },
    AwaitParty(PartyWant),
    AwaitRelation { from_partner: bool, bit: u16, on: bool },
    Say(String),
    Whisper(String),
    Overhead(String),
    AwaitLog(String),
    NoLog(String),
    AwaitOverhead(String),
    NoOverhead(String),
    TradeRequest,
    AwaitTrade(Vec<u8>),
    AwaitPartnerName,
    Button(TradeButton),
    TradeOffer(Option<String>),
    AwaitOurItem,
    AwaitTheirItem,
    AwaitOurGold(u32),
    AwaitTheirGold(u32),
    AwaitPartnerAccepted,
    AwaitUnlocked,
    AwaitClosed(Closed),
    /// `AwaitNoRoom local/partner`: true for our inventory (0x77 0x09), false for the partner's (0x0A).
    AwaitNoRoom(bool),
    Mark,
    GoldDelta(i64),
    Received,
    Gave,
    Kept,
    Panel(u16),
    Talk(String),
    Launch(String, String),
    Shot(String),
    /// tcpip-mp 1212: skills, casts, monsters, experience, the partner's states and rates, the recorder.
    Select { left: bool, skill: u16 },
    Cast { left: bool, target: CastTarget, count: u32, every_ms: u64 },
    Hunt(i32),
    Spot,
    Back(i32),
    MarkXp,
    XpGained,
    AwaitPartnerState { state: u16, on: bool },
    AwaitPartnerRate { kind: RateKind, cmp: Cmp, value: i64 },
    /// `AwaitQuantity SKILL CMP N`: our confirmed item-skill quantity (0x22; none is 0) compares to `N`.
    AwaitQuantity { skill: u16, cmp: Cmp, value: i64 },
    AwaitPartnerCast(u32),
    Record(bool),
    Wait,
    Leave,
}

fn hand(word: &str) -> Result<bool, String> {
    match word {
        "left" => Ok(true),
        "right" => Ok(false),
        w => Err(format!("left or right expected, not {w:?}")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub case: String,
    pub timeout_ms: u64,
    pub verb: Verb,
    /// The line as written (log lines).
    pub text: String,
}

fn on_off(word: &str) -> Result<bool, String> {
    match word {
        "on" => Ok(true),
        "off" => Ok(false),
        w => Err(format!("on or off expected, not {w:?}")),
    }
}

fn relation_bit(word: &str) -> Result<u16, String> {
    match word {
        "hostile" => Ok(relation::HOSTILE),
        "squelch" => Ok(relation::SQUELCH),
        "loot" => Ok(relation::LOOT),
        w => Err(format!("hostile, squelch or loot expected, not {w:?}")),
    }
}

/// Parses a role file (module note).
pub fn parse(text: &str) -> Result<Vec<Step>, String> {
    let mut case = String::from("start");
    let mut steps = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let err = |e: String| format!("line {}: {e}: {raw:?}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        if words[0] == "case" {
            case = words.get(1).ok_or_else(|| err("case without a name".into()))?.to_string();
            continue;
        }
        let timeout_ms: u64 = words[0].parse().map_err(|_| err("timeout in ms expected".into()))?;
        let name = *words.get(1).ok_or_else(|| err("verb expected".into()))?;
        let args = &words[2..];
        let rest = args.join(" ");
        let want = |k: usize| if args.len() == k { Ok(()) } else { Err(err(format!("{name} takes {k} arguments"))) };
        let int = |i: usize| -> Result<i64, String> { args.get(i).and_then(|a| a.parse().ok()).ok_or_else(|| err(format!("{name}: number expected"))) };
        let text_arg = || if rest.is_empty() { Err(err(format!("{name}: text expected"))) } else { Ok(rest.clone()) };
        let verb = match name {
            "Partner" => { want(0)?; Verb::Partner }
            "Near" => { want(1)?; Verb::Near(int(0)? as i32) }
            "Walk" => {
                if !(2..=3).contains(&args.len()) {
                    return Err(err("Walk takes DX DY [walk]".into()));
                }
                Verb::Walk { dx: int(0)? as i32, dy: int(1)? as i32, run: args.get(2) != Some(&"walk") }
            }
            "SeeTravel" => { want(0)?; Verb::SeeTravel }
            "Waypoint" => { want(1)?; Verb::Waypoint(u16::try_from(int(0)?).map_err(|_| err("Waypoint: level id".into()))?) }
            "OpenPortal" => { want(0)?; Verb::OpenPortal }
            "Portal" => { want(1)?; Verb::Portal(u16::try_from(int(0)?).map_err(|_| err("Portal: level id".into()))?) }
            "Invite" => { want(0)?; Verb::Invite }
            "Accept" => { want(0)?; Verb::Accept }
            "LeaveParty" => { want(0)?; Verb::LeaveParty }
            "Loot" => { want(1)?; Verb::Loot(on_off(args[0]).map_err(err)?) }
            "Hostile" | "Squelch" => {
                want(1)?;
                Verb::Relation { kind: if name == "Hostile" { RelationKind::Hostile } else { RelationKind::Squelch }, on: on_off(args[0]).map_err(err)? }
            }
            "AwaitParty" => {
                want(1)?;
                Verb::AwaitParty(match args[0] {
                    "in" => PartyWant::In,
                    "out" => PartyWant::Out,
                    "invited" => PartyWant::InvitedBy,
                    "inviting" => PartyWant::Inviting,
                    w => return Err(err(format!("AwaitParty: in, out, invited or inviting, not {w:?}"))),
                })
            }
            "AwaitRelation" => {
                want(3)?;
                let from_partner = match args[0] {
                    "to" => false,
                    "from" => true,
                    w => return Err(err(format!("AwaitRelation: to or from, not {w:?}"))),
                };
                Verb::AwaitRelation { from_partner, bit: relation_bit(args[1]).map_err(err)?, on: on_off(args[2]).map_err(err)? }
            }
            "Say" => Verb::Say(text_arg()?),
            "Whisper" => Verb::Whisper(text_arg()?),
            "Overhead" => Verb::Overhead(text_arg()?),
            "AwaitLog" => Verb::AwaitLog(text_arg()?),
            "NoLog" => Verb::NoLog(text_arg()?),
            "AwaitOverhead" => Verb::AwaitOverhead(text_arg()?),
            "NoOverhead" => Verb::NoOverhead(text_arg()?),
            "TradeRequest" => { want(0)?; Verb::TradeRequest }
            "AwaitTrade" => {
                want(1)?;
                let states: Result<Vec<u8>, _> = args[0].split(',').map(str::parse).collect();
                Verb::AwaitTrade(states.map_err(|_| err("AwaitTrade: states like 3,5".into()))?)
            }
            "AwaitPartnerName" => { want(0)?; Verb::AwaitPartnerName }
            "TradeAgree" => { want(0)?; Verb::Button(TradeButton::Agree) }
            "TradeDecline" => { want(0)?; Verb::Button(TradeButton::Decline) }
            "TradeCancelRequest" => { want(0)?; Verb::Button(TradeButton::CancelRequest) }
            "TradeClose" => { want(0)?; Verb::Button(TradeButton::Close) }
            "TradeAccept" => { want(0)?; Verb::Button(TradeButton::Accept) }
            "TradeUnaccept" => { want(0)?; Verb::Button(TradeButton::Unaccept) }
            "TradeGold" => { want(1)?; Verb::Button(TradeButton::Gold(u32::try_from(int(0)?).map_err(|_| err("TradeGold: amount".into()))?)) }
            "TradeOffer" => {
                if args.len() > 1 {
                    return Err(err("TradeOffer takes [CODE]".into()));
                }
                Verb::TradeOffer(args.first().map(|c| c.to_string()))
            }
            "AwaitOurItem" => { want(0)?; Verb::AwaitOurItem }
            "AwaitTheirItem" => { want(0)?; Verb::AwaitTheirItem }
            "AwaitOurGold" => { want(1)?; Verb::AwaitOurGold(u32::try_from(int(0)?).map_err(|_| err("amount".into()))?) }
            "AwaitTheirGold" => { want(1)?; Verb::AwaitTheirGold(u32::try_from(int(0)?).map_err(|_| err("amount".into()))?) }
            "AwaitPartnerAccepted" => { want(0)?; Verb::AwaitPartnerAccepted }
            "AwaitUnlocked" => { want(0)?; Verb::AwaitUnlocked }
            "AwaitClosed" => {
                want(1)?;
                Verb::AwaitClosed(match args[0] {
                    "done" => Closed::Done,
                    "cancel" => Closed::Cancel,
                    "declined" => Closed::Declined,
                    w => return Err(err(format!("AwaitClosed: done, cancel or declined, not {w:?}"))),
                })
            }
            "AwaitNoRoom" => {
                want(1)?;
                Verb::AwaitNoRoom(match args[0] {
                    "local" => true,
                    "partner" => false,
                    w => return Err(err(format!("AwaitNoRoom: local or partner, not {w:?}"))),
                })
            }
            "Mark" => { want(0)?; Verb::Mark }
            "GoldDelta" => { want(1)?; Verb::GoldDelta(int(0)?) }
            "Received" => { want(0)?; Verb::Received }
            "Gave" => { want(0)?; Verb::Gave }
            "Kept" => { want(0)?; Verb::Kept }
            "Panel" => {
                want(1)?;
                Verb::Panel(match args[0] {
                    "party" => PANEL_PARTY,
                    "inventory" => PANEL_INVENTORY,
                    w => match EDITOR_TABS.iter().chain(&CLANKER_TABS).position(|t| *t == w) {
                        Some(tab) => PANEL_EDITOR << tab,
                        None => return Err(err(format!("Panel: party, inventory, an editor or a clanker tab, not {w:?}"))),
                    },
                })
            }
            "Talk" => { want(1)?; Verb::Talk(args[0].to_string()) }
            "Launch" => { want(2)?; Verb::Launch(args[0].to_string(), args[1].to_string()) }
            "Shot" => { want(1)?; Verb::Shot(args[0].to_string()) }
            "Select" => {
                want(2)?;
                Verb::Select { left: hand(args[0]).map_err(err)?, skill: u16::try_from(int(1)?).map_err(|_| err("Select: skill id".into()))? }
            }
            "Cast" => {
                if args.len() < 2 {
                    return Err(err("Cast takes left/right TARGET [N [EVERY_MS]]".into()));
                }
                let left = hand(args[0]).map_err(err)?;
                let (target, rest_at) = match args[1] {
                    "partner" => (CastTarget::Partner, 2),
                    "self" => (CastTarget::Own, 2),
                    "monster" => (CastTarget::Monster, 2),
                    "point" => (CastTarget::Point(int(2)? as i32, int(3)? as i32), 4),
                    w => return Err(err(format!("Cast: partner, self, monster or point DX DY, not {w:?}"))),
                };
                if args.len() > rest_at + 2 {
                    return Err(err("Cast takes left/right TARGET [N [EVERY_MS]]".into()));
                }
                let count = if args.len() > rest_at { u32::try_from(int(rest_at)?).map_err(|_| err("Cast: count".into()))?.max(1) } else { 1 };
                let every_ms = if args.len() > rest_at + 1 { u64::try_from(int(rest_at + 1)?).map_err(|_| err("Cast: every ms".into()))? } else { CAST_EVERY_MS };
                Verb::Cast { left, target, count, every_ms }
            }
            "Hunt" => { want(1)?; Verb::Hunt(int(0)? as i32) }
            "Spot" => { want(0)?; Verb::Spot }
            "Back" => { want(1)?; Verb::Back(int(0)? as i32) }
            "MarkXp" => { want(0)?; Verb::MarkXp }
            "XpGained" => { want(0)?; Verb::XpGained }
            "AwaitPartnerState" => {
                want(2)?;
                let state = u16::try_from(int(0)?).ok().filter(|&s| s < d2_gs::unit_states::STATE_LIMIT);
                Verb::AwaitPartnerState { state: state.ok_or_else(|| err("AwaitPartnerState: state id".into()))?, on: on_off(args[1]).map_err(err)? }
            }
            "AwaitPartnerRate" => {
                want(3)?;
                let kind = match args[0] {
                    "fcr" => RateKind::Fcr,
                    "attack" => RateKind::Attack,
                    "velocity" => RateKind::Velocity,
                    w => return Err(err(format!("AwaitPartnerRate: fcr, attack or velocity, not {w:?}"))),
                };
                let cmp = Cmp::parse(args[1]).ok_or_else(|| err("AwaitPartnerRate: =, >, <, >= or <=".into()))?;
                Verb::AwaitPartnerRate { kind, cmp, value: int(2)? }
            }
            "AwaitQuantity" => {
                want(3)?;
                let skill = u16::try_from(int(0)?).map_err(|_| err("AwaitQuantity: skill id".into()))?;
                let cmp = Cmp::parse(args[1]).ok_or_else(|| err("AwaitQuantity: =, >, <, >= or <=".into()))?;
                Verb::AwaitQuantity { skill, cmp, value: int(2)? }
            }
            "AwaitPartnerCast" => { want(1)?; Verb::AwaitPartnerCast(u32::try_from(int(0)?).map_err(|_| err("AwaitPartnerCast: skill id".into()))?) }
            "Record" => { want(1)?; Verb::Record(on_off(args[0]).map_err(err)?) }
            "Wait" => { want(0)?; Verb::Wait }
            "Leave" => { want(0)?; Verb::Leave }
            v => return Err(err(format!("unknown verb {v:?}"))),
        };
        steps.push(Step { case: case.clone(), timeout_ms, verb, text: line.to_string() });
    }
    Ok(steps)
}

/// The partner's drawn unit (the window's other player tracker).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PartnerUnit {
    pub generation: u32,
    /// The drawn point in subtiles.
    pub drawn: [f32; 2],
    /// The server's last point.
    pub confirmed: (u16, u16),
    /// Some(run): the drawn unit travels.
    pub travel: Option<bool>,
}

/// The other roster player (the first one other than the local player).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Partner {
    pub id: u32,
    pub name: String,
    pub class: u8,
    pub level: u16,
    pub party: Option<u16>,
    /// The local player's party state toward the partner (0x75 / 0x8B).
    pub state: Option<u16>,
    /// Relation flags of the local player toward the partner, and of the partner toward the local player (0x8C).
    pub flags_to: Option<u16>,
    pub flags_from: Option<u16>,
    pub unit: Option<PartnerUnit>,
    /// tcpip-mp 1212: the partner's published states (None while unknown), its derived rates
    /// (`play::movement::others::ItemSpeed::rates`: FCR, attack rate %), its velocity bonus (stat 67 beyond the
    /// base plus the FRW of its items and states) and its last published cast (skill, serial).
    pub states: Option<Vec<u16>>,
    pub rates: Option<(u32, u32)>,
    pub velocity: Option<i32>,
    pub cast: Option<(u32, u32)>,
}

/// An item the character holds in its bag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BagItem {
    pub id: u32,
    pub code: String,
    pub at: Location,
    pub size: Option<[u8; 2]>,
}

/// Everything a step reads, built by the game state owner each tick (`play.rs`).
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub ready: bool,
    pub local: Option<u32>,
    pub position: Option<(u16, u16)>,
    /// The level the hero stands in, and the object of the open waypoint menu (0x63).
    pub level: Option<u16>,
    pub menu: Option<u32>,
    pub local_party: Option<u16>,
    pub partner: Option<Partner>,
    pub trade: Option<TradeView>,
    /// Item ids and codes on our trade page and on the partner's.
    pub ours: Vec<(u32, String)>,
    pub theirs: Vec<(u32, String)>,
    /// The message log lines after [`DuoScript::log_seq`] (seq, colourless text).
    pub log: Vec<(u64, String)>,
    /// Overhead texts on the partner's unit.
    pub overhead: Vec<String>,
    /// Carried gold (stat 14).
    pub gold: Option<u32>,
    pub bag: Vec<BagItem>,
    /// Codes of every item the character holds (bag, body, belt), with counts.
    pub held: BTreeMap<String, u32>,
    /// tcpip-mp 1212: the confirmed hand skills, the experience (stat 13) and the living hostile monsters
    /// (unit id, point), nearest first.
    pub left_skill: Option<u16>,
    pub right_skill: Option<u16>,
    pub xp: Option<u32>,
    pub monsters: Vec<(u32, (u16, u16))>,
    /// tcpip-mp 1212: the confirmed 0x22 item-skill quantities of our skills (Town Portal 220, Identify 217: the
    /// carried tome charges), by skill id; a skill without a 0x22 is absent (quantity 0).
    pub quantities: BTreeMap<u16, u8>,
    pub portals: Vec<crate::portal_script::Portal>,
}

/// What the game state owner does for a step.
#[derive(Debug)]
pub enum Do {
    Act(Action),
    /// `Waypoint`: operate the waypoint (the window's waypoint press) once a routed run reached it, travel from its
    /// open menu (the window's `WaypointTravel`).
    OperateWaypoint(u32),
    OperatePortal(u32),
    WaypointTravel { object: u32, level: u16 },
    /// tcpip-mp 1212: the window's skill select and cast (`Action::SelectSkill`, `Action::Cast`), with the current
    /// weapon set and skill owner filled in by the owner.
    Select { left: bool, skill: u16 },
    Cast { left: bool, aim: crate::casts::CastAim },
    Leave,
}

#[derive(Default)]
struct Run {
    /// The step's start (ms) and whether its action went out.
    began: u64,
    sent: bool,
    /// `Near` / `Walk` / `Shot` bookkeeping.
    last_send: u64,
    target: Option<(u16, u16)>,
    travelled: bool,
    held_since: Option<u64>,
    shot: Option<PathBuf>,
    /// `Waypoint`: the last operate and whether the travel went out.
    operated: Option<u64>,
    travelled_wp: bool,
    /// The start point and the next [`WP_SEARCH`] point.
    search_from: Option<(u16, u16)>,
    search: usize,
    /// `Cast`: casts sent; `AwaitPartnerCast`: the partner's cast serial at the step's start.
    casts: u32,
    cast_serial: Option<Option<u32>>,
}

pub struct DuoScript {
    steps: Vec<Step>,
    at: usize,
    run: Run,
    ready_since: Option<u64>,
    started: bool,
    dump: Option<PathBuf>,
    /// Log lines seen so far (all lines, for `AwaitLog`).
    seen_log: Vec<(u64, String)>,
    log_seq: u64,
    /// The case's name, its start and whether a step failed.
    case: Option<(String, u64)>,
    failed: Option<String>,
    results: Vec<(String, bool, String)>,
    /// `Mark`, `TradeOffer`, `AwaitTheirItem`.
    marked_gold: Option<u32>,
    marked_held: BTreeMap<String, u32>,
    offered: Option<(u32, String)>,
    their_code: Option<String>,
    /// A trade window was open since the last `AwaitClosed`.
    window_seen: bool,
    /// The town waypoint object of the current level (0x51), for `Waypoint`.
    waypoint: Option<(u32, (u16, u16))>,
    shots: u32,
    role: String,
    done: bool,
    /// `MarkXp`; `Record`: whether the script's recorder toggles left it recording.
    marked_xp: Option<u32>,
    spot: Option<(u16, u16)>,
    recording: bool,
}

/// Codes a trade offer skips by default: the tomes, keys, the cube, potions and scrolls (stacks and quest tools).
fn offer_skips(code: &str) -> bool {
    matches!(code, "tbk" | "ibk" | "key" | "box" | "tsc" | "isc")
        || ["hp", "mp", "rv", "yps", "vps", "wms"].iter().any(|p| code.starts_with(p))
}

fn chebyshev(a: (u16, u16), b: (u16, u16)) -> i32 {
    (i32::from(a.0) - i32::from(b.0)).abs().max((i32::from(a.1) - i32::from(b.1)).abs())
}

impl DuoScript {
    pub fn from_env() -> Option<Self> {
        let path = game_script(PathBuf::from(std::env::var_os(ENV)?), GAMES.fetch_add(1, Ordering::Relaxed) + 1);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("duo: script {path:?} not read: {e}");
                return None;
            }
        };
        let steps = match parse(&text) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("duo: script {path:?}: {e}");
                return None;
            }
        };
        let role = PathBuf::from(&path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let dump = std::env::var_os(DUMP_ENV).map(PathBuf::from);
        eprintln!("duo: role {role}, {} steps, frames {dump:?}", steps.len());
        Some(Self::new(steps, dump, role))
    }

    pub fn new(steps: Vec<Step>, dump: Option<PathBuf>, role: String) -> Self {
        Self {
            steps,
            at: 0,
            run: Run::default(),
            ready_since: None,
            started: false,
            dump,
            seen_log: Vec::new(),
            log_seq: 0,
            case: None,
            failed: None,
            results: Vec::new(),
            marked_gold: None,
            marked_held: BTreeMap::new(),
            offered: None,
            their_code: None,
            window_seen: false,
            waypoint: None,
            shots: 0,
            role,
            done: false,
            marked_xp: None,
            spot: None,
            recording: false,
        }
    }

    /// A server object (0x51): a town waypoint is the `Waypoint` route's target.
    pub fn on_object(&mut self, guid: u32, class: u16, at: (u16, u16)) {
        if TOWN_WAYPOINTS.contains(&class) {
            if self.waypoint.map(|w| w.0) != Some(guid) {
                eprintln!("duo: town waypoint {guid} (class {class}) at {at:?}");
            }
            self.waypoint = Some((guid, at));
        }
    }

    /// The last log line the script has read (the owner passes only newer lines).
    pub fn log_seq(&self) -> u64 {
        self.log_seq
    }

    pub fn results(&self) -> &[(String, bool, String)] {
        &self.results
    }

    pub fn finished(&self) -> bool {
        self.done
    }

    fn end_case(&mut self, now: u64) {
        if let Some((name, began)) = self.case.take() {
            let failed = self.failed.take();
            let line = match &failed {
                None => format!("duo: case {name} PASS ({} ms)", now.saturating_sub(began)),
                Some(why) => format!("duo: case {name} FAIL {why}"),
            };
            eprintln!("{line}");
            self.results.push((name, failed.is_none(), failed.unwrap_or_default()));
        }
    }

    fn finish(&mut self, now: u64) {
        self.end_case(now);
        let pass = self.results.iter().filter(|r| r.1).count();
        let fail = self.results.len() - pass;
        let failed: Vec<&str> = self.results.iter().filter(|r| !r.1).map(|r| r.0.as_str()).collect();
        eprintln!("duo: summary role {} pass {pass} fail {fail} failed {failed:?}", self.role);
        self.done = true;
    }

    fn next_step(&mut self, now: u64) {
        self.at += 1;
        self.run = Run { began: now, ..Run::default() };
    }

    /// One tick: `None` while waiting; a step's action for the owner otherwise.
    pub fn tick(&mut self, now: u64, feed: &CastFeed, facts: &Facts) -> Option<Do> {
        let d = self.tick_with(now, facts, |path| feed.dump(path))?;
        self.routed(d, facts.position, |here, to| {
            if d2r_game::client_route::on() {
                crate::cast_script::route_step(feed, here, to)
            } else {
                Some(crate::cast_script::follow_route(feed, here, to))
            }
        })
    }

    /// tcpip-mp 1212: a step's run goes along the window's walk route over the plan collision, as the cast script's
    /// (`cast_script::route_step`). A player's server path is the straight one beyond 18 sub-tiles of its
    /// target and stops at the first blocked sub-tile. A direct 0x04 can stall at camp walls.
    /// `route(here, target)` returns the next route point. While the window has no answer for this
    /// start, send nothing and retry next tick. `Walk` keeps its straight offset.
    pub fn routed(&mut self, d: Do, here: Option<(u16, u16)>, mut route: impl FnMut((u16, u16), (u16, u16)) -> Option<(u16, u16)>) -> Option<Do> {
        let straight = matches!(self.steps.get(self.at).map(|s| &s.verb), Some(Verb::Walk { .. }));
        let (Do::Act(Action::Move { target, run }), Some(here), false) = (&d, here, straight) else { return Some(d) };
        match route(here, (target.x, target.y)) {
            Some((x, y)) => {
                if (x, y) != (target.x, target.y) {
                    eprintln!("duo: route from {here:?} toward {:?}: run to {:?}", (target.x, target.y), (x, y));
                }
                Some(Do::Act(Action::Move { target: Position { x, y }, run: *run }))
            }
            None => {
                self.run.last_send = 0;
                self.run.sent = false;
                None
            }
        }
    }

    /// [`Self::tick`] with the frame request as a closure (CPU tests).
    pub fn tick_with(&mut self, now: u64, facts: &Facts, mut dump: impl FnMut(PathBuf)) -> Option<Do> {
        if self.done {
            return None;
        }
        for (seq, text) in &facts.log {
            if *seq > self.log_seq {
                eprintln!("duo: log {seq} {text}");
                self.log_seq = *seq;
                self.seen_log.push((*seq, text.clone()));
            }
        }
        if facts.trade.as_ref().is_some_and(|t| t.window_state != 0) {
            self.window_seen = true;
        }
        if !self.started {
            self.ready_since = if facts.ready { Some(self.ready_since.unwrap_or(now)) } else { None };
            if !self.ready_since.is_some_and(|r| now.saturating_sub(r) >= READY_HOLD_MS) {
                return None;
            }
            self.started = true;
            self.run = Run { began: now, ..Run::default() };
            let bag: Vec<String> = facts.bag.iter().map(|b| format!("{}:{}@{:?}{:?}", b.id, b.code, b.at, b.size)).collect();
            eprintln!("duo: start role {} local {:?} at {:?} gold {:?} bag [{}]", self.role, facts.local, facts.position, facts.gold, bag.join(" "));
        }
        loop {
            let Some(step) = self.steps.get(self.at).cloned() else {
                self.finish(now);
                return None;
            };
            if self.case.as_ref().map(|c| &c.0) != Some(&step.case) {
                self.end_case(now);
                self.case = Some((step.case.clone(), now));
                eprintln!("duo: case {} begins", step.case);
            } else if self.failed.is_some() {
                eprintln!("duo: step {}.{} skipped: {}", step.case, self.at, step.text);
                self.next_step(now);
                continue;
            }
            let elapsed = now.saturating_sub(self.run.began);
            let (verdict, out) = self.eval(&step, now, facts, &mut dump);
            match verdict {
                Verdict::Pass(detail) => {
                    eprintln!("duo: step {}.{} ok {} ({elapsed} ms): {detail}", step.case, self.at, step.text);
                    self.next_step(now);
                    if out.is_some() {
                        return out;
                    }
                }
                Verdict::Wait if elapsed >= step.timeout_ms && !matches!(step.verb, Verb::Shot(_)) => {
                    let why = format!("at {}: timed out after {} ms ({})", step.text, step.timeout_ms, self.wait_note(&step, facts));
                    eprintln!("duo: step {}.{} FAIL {why}", step.case, self.at);
                    self.failed = Some(why);
                    self.next_step(now);
                }
                Verdict::Wait => return out,
                Verdict::Fail(why) => {
                    let why = format!("at {}: {why}", step.text);
                    eprintln!("duo: step {}.{} FAIL {why}", step.case, self.at);
                    self.failed = Some(why);
                    self.next_step(now);
                    if out.is_some() {
                        return out;
                    }
                }
            }
        }
    }

    /// What the awaited fact is now (the timeout line).
    fn wait_note(&self, step: &Step, facts: &Facts) -> String {
        let p = facts.partner.as_ref();
        match &step.verb {
            Verb::Partner | Verb::Near(_) | Verb::SeeTravel => format!("partner {:?}, us at {:?}", p.map(|p| (p.id, &p.name, p.unit)), facts.position),
            Verb::Walk { .. } => format!("us at {:?}, target {:?}", facts.position, self.run.target),
            Verb::Waypoint(_) => format!("us at {:?} level {:?}, waypoint {:?}, menu {:?}", facts.position, facts.level, self.waypoint, facts.menu),
            Verb::Portal(_) => format!("us at {:?} level {:?}, portals {:?}", facts.position, facts.level, facts.portals),
            Verb::AwaitParty(_) | Verb::AwaitRelation { .. } => format!(
                "local party {:?}, partner party {:?} state {:?} flags to {:?} from {:?}",
                facts.local_party, p.and_then(|p| p.party), p.and_then(|p| p.state), p.and_then(|p| p.flags_to), p.and_then(|p| p.flags_from)
            ),
            Verb::AwaitOverhead(_) | Verb::NoOverhead(_) => format!("partner overhead {:?}", facts.overhead),
            Verb::AwaitLog(_) => format!("{} log lines", self.seen_log.len()),
            Verb::Mark | Verb::GoldDelta(_) | Verb::Received | Verb::Gave => format!("gold {:?} marked {:?}", facts.gold, self.marked_gold),
            Verb::Kept => format!("offered {:?}, ours {:?}, held {:?}, marked {:?}", self.offered, facts.ours, facts.held, self.marked_held),
            Verb::Select { .. } => format!("hands left {:?} right {:?}", facts.left_skill, facts.right_skill),
            Verb::Spot | Verb::Back(_) => format!("us at {:?}, spot {:?}", facts.position, self.spot),
            Verb::Cast { .. } | Verb::Hunt(_) => format!("us at {:?}, {} casts, nearest monsters {:?}", facts.position, self.run.casts, &facts.monsters[..facts.monsters.len().min(3)]),
            Verb::MarkXp | Verb::XpGained => format!("xp {:?} marked {:?}", facts.xp, self.marked_xp),
            Verb::AwaitQuantity { .. } => format!("quantities {:?}, held {:?}", facts.quantities, facts.held),
            Verb::AwaitPartnerState { .. } | Verb::AwaitPartnerRate { .. } | Verb::AwaitPartnerCast(_) => format!(
                "partner states {:?} rates {:?} velocity {:?} cast {:?}",
                p.and_then(|p| p.states.clone()), p.and_then(|p| p.rates), p.and_then(|p| p.velocity), p.and_then(|p| p.cast)
            ),
            _ => format!("trade {:?}, ours {:?}, theirs {:?}", facts.trade, facts.ours, facts.theirs),
        }
    }

    fn eval(&mut self, step: &Step, now: u64, facts: &Facts, dump: &mut impl FnMut(PathBuf)) -> (Verdict, Option<Do>) {
        use Verdict::{Fail, Pass, Wait};
        let partner = facts.partner.as_ref();
        let view = facts.trade.clone().unwrap_or_default();
        let once = |run: &mut Run, action: Option<Action>, detail: String| -> (Verdict, Option<Do>) {
            run.sent = true;
            match action {
                Some(a) => (Pass(detail), Some(Do::Act(a))),
                None => (Fail(detail), None),
            }
        };
        match &step.verb {
            Verb::Wait => (if now.saturating_sub(self.run.began) >= step.timeout_ms { Pass(String::new()) } else { Wait }, None),
            Verb::Leave => (Pass("leaving".into()), Some(Do::Leave)),
            Verb::Partner => {
                let seen = facts.ready && partner.is_some_and(|p| p.unit.is_some());
                self.run.held_since = if seen { Some(self.run.held_since.unwrap_or(now)) } else { None };
                match partner {
                    Some(p) if self.run.held_since.is_some_and(|s| now.saturating_sub(s) >= STEADY_MS) => {
                        (Pass(format!("{} id {} class {} level {} unit {:?}", p.name, p.id, p.class, p.level, p.unit)), None)
                    }
                    _ => (Wait, None),
                }
            }
            Verb::Near(d) => {
                let (Some(p), Some(here)) = (partner.and_then(|p| p.unit), facts.position) else { return (Wait, None) };
                let there = (p.drawn[0].round().clamp(0., 65535.) as u16, p.drawn[1].round().clamp(0., 65535.) as u16);
                if chebyshev(here, there) <= *d {
                    return (Pass(format!("us {here:?} partner {there:?}")), None);
                }
                if self.run.last_send == 0 || now.saturating_sub(self.run.last_send) >= NEAR_REPEAT_MS {
                    self.run.last_send = now.max(1);
                    return (Wait, Some(Do::Act(Action::Move { target: Position { x: there.0, y: there.1 }, run: true })));
                }
                (Wait, None)
            }
            Verb::Walk { dx, dy, run } => {
                let Some(here) = facts.position else { return (Wait, None) };
                let target = *self.run.target.get_or_insert_with(|| {
                    ((i32::from(here.0) + dx).clamp(0, 65535) as u16, (i32::from(here.1) + dy).clamp(0, 65535) as u16)
                });
                if self.run.sent && chebyshev(here, target) <= ARRIVE {
                    return (Pass(format!("at {here:?}")), None);
                }
                if !self.run.sent {
                    self.run.sent = true;
                    return (Wait, Some(Do::Act(Action::Move { target: Position { x: target.0, y: target.1 }, run: *run })));
                }
                (Wait, None)
            }
            Verb::SeeTravel => {
                let Some(u) = partner.and_then(|p| p.unit) else { return (Wait, None) };
                if u.travel.is_some() {
                    if !self.run.travelled {
                        eprintln!("duo: partner drawn travelling ({}) at {:?}", if u.travel == Some(true) { "run" } else { "walk" }, u.drawn);
                    }
                    self.run.travelled = true;
                    return (Wait, None);
                }
                (if self.run.travelled { Pass(format!("partner stood at {:?} (server {:?})", u.drawn, u.confirmed)) } else { Wait }, None)
            }
            Verb::OpenPortal => {
                let tome = facts.bag.iter().find(|b| b.code == "tbk");
                once(&mut self.run, tome.map(|b| Action::UseItem(b.id)), format!("tome {:?}", tome.map(|b| b.id)))
            }
            Verb::Portal(level) => {
                if facts.level == Some(*level) {
                    return (Pass(format!("level {level} at {:?}", facts.position)), None);
                }
                let Some(here) = facts.position.filter(|_| facts.ready) else { return (Wait, None) };
                let nearest = facts.portals.iter()
                    .filter(|p| p.1 == crate::portal_script::OBJECT_TOWN_PORTAL && p.2 == 2)
                    .map(|p| (p.0, (p.3[0] as u16, p.3[1] as u16)))
                    .min_by_key(|(_, at)| chebyshev(here, *at));
                let Some((guid, at)) = nearest else { return (Wait, None) };
                if chebyshev(here, at) <= WP_OPERATE_WITHIN {
                    if self.run.operated.is_none_or(|t| now.saturating_sub(t) >= WP_MENU_MS) {
                        self.run.operated = Some(now);
                        return (Wait, Some(Do::OperatePortal(guid)));
                    }
                } else if self.run.last_send == 0 || now.saturating_sub(self.run.last_send) >= NEAR_REPEAT_MS {
                    self.run.last_send = now.max(1);
                    return (Wait, Some(Do::Act(Action::Move { target: Position { x: at.0, y: at.1 }, run: true })));
                }
                (Wait, None)
            }
            Verb::Waypoint(level) => {
                if facts.level == Some(*level) && (!self.run.travelled_wp || facts.menu.is_none()) {
                    return (Pass(format!("level {level} at {:?}", facts.position)), None);
                }
                let Some(here) = facts.position else { return (Wait, None) };
                let Some((guid, at)) = self.waypoint else {
                    let from = *self.run.search_from.get_or_insert(here);
                    let due = self.run.last_send == 0 || now.saturating_sub(self.run.last_send) >= WP_SEARCH_MS;
                    let Some(&(dx, dy)) = WP_SEARCH.get(self.run.search).filter(|_| due) else { return (Wait, None) };
                    self.run.search += 1;
                    self.run.last_send = now.max(1);
                    let to = |v: u16, d: i32| (i32::from(v) + d).clamp(0, 65535) as u16;
                    let target = Position { x: to(from.0, dx), y: to(from.1, dy) };
                    eprintln!("duo: no town waypoint in view at {here:?}; search point {} {target:?}", self.run.search);
                    return (Wait, Some(Do::Act(Action::Move { target, run: true })));
                };
                if self.run.travelled_wp {
                    return (Wait, None);
                }
                if facts.menu == Some(guid) {
                    self.run.travelled_wp = true;
                    return (Wait, Some(Do::WaypointTravel { object: guid, level: *level }));
                }
                if chebyshev(here, at) <= WP_OPERATE_WITHIN {
                    if self.run.operated.is_none_or(|t| now.saturating_sub(t) >= WP_MENU_MS) {
                        self.run.operated = Some(now);
                        return (Wait, Some(Do::OperateWaypoint(guid)));
                    }
                    return (Wait, None);
                }
                // Route to the waypoint cell. A direct 0x04 can stall at the camp walls.
                if self.run.last_send == 0 || now.saturating_sub(self.run.last_send) >= NEAR_REPEAT_MS {
                    self.run.last_send = now.max(1);
                    return (Wait, Some(Do::Act(Action::Move { target: Position { x: at.0, y: at.1 }, run: true })));
                }
                (Wait, None)
            }
            Verb::Invite | Verb::Accept | Verb::TradeRequest => {
                let Some(p) = partner else { return (Fail("no partner".into()), None) };
                let action = match step.verb {
                    Verb::Invite => Some(Action::PartyInvite { player: p.id }),
                    Verb::Accept => Some(Action::PartyAccept { player: p.id }),
                    _ => p.unit.map(|u| Action::InteractPlayer { player: p.id, generation: u.generation }),
                };
                once(&mut self.run, action, format!("partner {}", p.id))
            }
            Verb::LeaveParty => once(&mut self.run, Some(Action::PartyLeave), String::new()),
            Verb::Loot(allow) => {
                let Some(p) = partner else { return (Fail("no partner".into()), None) };
                once(&mut self.run, Some(Action::PartyLoot { player: p.id, allow: *allow }), format!("partner {}", p.id))
            }
            Verb::Relation { kind, on } => {
                let Some(p) = partner else { return (Fail("no partner".into()), None) };
                once(&mut self.run, Some(Action::Wire(WireCommand::Relation { kind: *kind, player: p.id, on: *on })), format!("partner {}", p.id))
            }
            Verb::AwaitParty(want) => {
                let Some(p) = partner else { return (Wait, None) };
                let in_party = facts.local_party.is_some() && p.party == facts.local_party;
                let ok = match want {
                    PartyWant::In => in_party,
                    PartyWant::Out => !in_party,
                    PartyWant::InvitedBy => p.state == Some(2),
                    PartyWant::Inviting => p.state == Some(4),
                };
                (if ok { Pass(format!("local party {:?} partner party {:?} state {:?}", facts.local_party, p.party, p.state)) } else { Wait }, None)
            }
            Verb::AwaitRelation { from_partner, bit, on } => {
                let Some(p) = partner else { return (Wait, None) };
                let flags = if *from_partner { p.flags_from } else { p.flags_to };
                (if flags.is_some_and(|f| (f & *bit != 0) == *on) { Pass(format!("flags {flags:?}")) } else { Wait }, None)
            }
            // The chat box gives such a line to Clanker.
            Verb::Say(t) if t.starts_with('?') => {
                use crate::mods::clanker::ai;
                ai::clanker().ask(ai::Ask::Text(t[1..].trim().to_string()));
                (Pass("asked Clanker".into()), None)
            }
            // A command of the DevTools mod, as the chat line takes it.
            Verb::Say(t) if crate::mods::devtools::typed::take(t, crate::mods::devtools::link::link().session()) => (Pass("ran a DevTools command".into()), None),
            Verb::Say(t) | Verb::Whisper(t) | Verb::Overhead(t) => {
                let name = partner.map_or("", |p| p.name.as_str());
                if name.is_empty() && matches!(step.verb, Verb::Whisper(_)) {
                    return (Fail("no partner".into()), None);
                }
                let typed = match step.verb {
                    Verb::Say(_) => t.clone(),
                    Verb::Whisper(_) => format!("/w {name} {t}"),
                    _ => format!("!{t}"),
                };
                match parse_line(&typed, |n| n.eq_ignore_ascii_case(name)) {
                    Ok(ChatLine::Send(command)) => once(&mut self.run, Some(Action::Wire(command)), format!("typed {typed:?}")),
                    other => (Fail(format!("typed {typed:?} sends nothing: {other:?}")), None),
                }
            }
            Verb::AwaitLog(t) => match self.seen_log.iter().find(|(_, line)| line.contains(t.as_str())) {
                Some((seq, line)) => (Pass(format!("line {seq}: {line}")), None),
                None => (Wait, None),
            },
            Verb::NoLog(t) => match self.seen_log.iter().find(|(_, line)| line.contains(t.as_str())) {
                Some((seq, line)) => (Fail(format!("line {seq}: {line}")), None),
                None if now.saturating_sub(self.run.began) >= step.timeout_ms => (Pass("no such line".into()), None),
                None => (Wait, None),
            },
            Verb::AwaitOverhead(t) => match facts.overhead.iter().find(|o| o.contains(t.as_str())) {
                Some(o) => (Pass(o.clone()), None),
                None => (Wait, None),
            },
            Verb::NoOverhead(t) => match facts.overhead.iter().find(|o| o.contains(t.as_str())) {
                Some(o) => (Fail(format!("overhead {o:?}")), None),
                None if now.saturating_sub(self.run.began) >= step.timeout_ms => (Pass("no such overhead".into()), None),
                None => (Wait, None),
            },
            Verb::AwaitTrade(states) => (if states.contains(&view.window_state) { Pass(format!("{view:?}")) } else { Wait }, None),
            Verb::AwaitPartnerName => match (partner, view.partner_name.as_deref()) {
                (Some(p), Some(name)) if name.eq_ignore_ascii_case(&p.name) => (Pass(format!("{name} unit {:?}", view.partner_unit)), None),
                _ => (Wait, None),
            },
            Verb::Button(button) => once(&mut self.run, Some(Action::Wire(WireCommand::Trade(*button))), format!("state {}", view.window_state)),
            Verb::TradeOffer(code) => {
                let code = match code.as_deref() {
                    Some("received") => match &self.their_code {
                        Some(c) => Some(c.clone()),
                        None => return (Fail("no partner item seen".into()), None),
                    },
                    c => c.map(str::to_string),
                };
                // A named code may be larger than 1x1 (a tome, 1x2) when our grid is still empty: it goes to (0, 0).
                let pick = facts.bag.iter().find(|b| {
                    matches!(b.at, Location::Bag { .. }) && match &code {
                        Some(c) => b.code == *c && (b.size == Some([1, 1]) || facts.ours.is_empty()),
                        None => b.size == Some([1, 1]) && !offer_skips(&b.code),
                    }
                });
                let Some(item) = pick else { return (Fail(format!("no offerable bag item {code:?}")), None) };
                let cell = if item.size == Some([1, 1]) { free_cell(&facts.ours) } else { Some((0, 0)) };
                let Some((column, row)) = cell else { return (Fail("our grid is full".into()), None) };
                self.offered = Some((item.id, item.code.clone()));
                let action = Action::TradeItem(TradeItemMove::Offer { item_id: item.id, from: item.at, column, row });
                once(&mut self.run, Some(action), format!("item {} {} from {:?} to ({column}, {row})", item.id, item.code, item.at))
            }
            Verb::AwaitOurItem => match &self.offered {
                Some((id, code)) if facts.ours.iter().any(|(i, _)| i == id) => (Pass(format!("{id} {code}")), None),
                Some(_) => (Wait, None),
                None => (Fail("nothing offered".into()), None),
            },
            Verb::AwaitTheirItem => match facts.theirs.first() {
                Some((id, code)) => {
                    self.their_code = Some(code.clone());
                    (Pass(format!("{id} {code}")), None)
                }
                None => (Wait, None),
            },
            Verb::AwaitOurGold(n) => (if view.gold_amount == Some(*n) { Pass(String::new()) } else { Wait }, None),
            Verb::AwaitTheirGold(n) => (if view.partner_gold == Some(*n) { Pass(String::new()) } else { Wait }, None),
            Verb::AwaitPartnerAccepted => (if view.partner_accepted { Pass(format!("state {}", view.window_state)) } else { Wait }, None),
            Verb::AwaitUnlocked => {
                let open = (3..=7).contains(&view.window_state) && !view.item_desc_pending;
                self.run.held_since = if open { Some(self.run.held_since.unwrap_or(now)) } else { None };
                (if self.run.held_since.is_some_and(|s| now.saturating_sub(s) >= STEADY_MS) { Pass(String::new()) } else { Wait }, None)
            }
            Verb::AwaitClosed(how) => {
                if self.window_seen && view.window_state == 0 && view.closed == Some(how.action()) {
                    self.window_seen = false;
                    return (Pass(format!("closed {:?} last {:?}", view.closed, view.last_action)), None);
                }
                (Wait, None)
            }
            Verb::AwaitNoRoom(local) => match view.no_room {
                Some(side) if side == *local => (Pass(format!("state {} last {:?}", view.window_state, view.last_action)), None),
                _ => (Wait, None),
            },
            Verb::Mark => {
                self.marked_gold = facts.gold;
                self.marked_held = facts.held.clone();
                (Pass(format!("gold {:?}, {} codes", facts.gold, facts.held.len())), None)
            }
            Verb::GoldDelta(n) => {
                let (Some(was), Some(now_gold)) = (self.marked_gold, facts.gold) else { return (Wait, None) };
                let delta = i64::from(now_gold) - i64::from(was);
                (if delta == *n { Pass(format!("{was} -> {now_gold}")) } else { Wait }, None)
            }
            Verb::Received => {
                let Some(code) = self.their_code.clone() else { return (Fail("no partner item seen".into()), None) };
                let (was, is) = (self.marked_held.get(&code).copied().unwrap_or(0), facts.held.get(&code).copied().unwrap_or(0));
                (if is > was { Pass(format!("{code}: {was} -> {is}")) } else { Wait }, None)
            }
            Verb::Gave => {
                let Some((id, code)) = self.offered.clone() else { return (Fail("nothing offered".into()), None) };
                let (was, is) = (self.marked_held.get(&code).copied().unwrap_or(0), facts.held.get(&code).copied().unwrap_or(0));
                let gone = !facts.bag.iter().any(|b| b.id == id) && !facts.ours.iter().any(|(i, _)| *i == id);
                (if gone && is < was { Pass(format!("{id} {code}: {was} -> {is}")) } else { Wait }, None)
            }
            Verb::Kept => {
                let Some((_, code)) = self.offered.clone() else { return (Fail("nothing offered".into()), None) };
                let (was, is) = (self.marked_held.get(&code).copied().unwrap_or(0), facts.held.get(&code).copied().unwrap_or(0));
                (if facts.ours.is_empty() && is >= was { Pass(format!("{code}: {was} -> {is}")) } else { Wait }, None)
            }
            Verb::Launch(mod_id, prompt) => match crate::mods::clanker::launch(mod_id, prompt, &Default::default()) {
                Ok(()) => (Pass(String::new()), None),
                Err(e) => (Fail(e), None),
            },
            Verb::Talk(file) => {
                *TALK.lock().unwrap_or_else(|e| e.into_inner()) = Some(file.into());
                (Pass(String::new()), None)
            }
            Verb::Panel(bit) => {
                PANEL_TOGGLE.fetch_or(*bit, Ordering::Relaxed);
                (Pass(String::new()), None)
            }
            Verb::Select { left, skill } => {
                let have = if *left { facts.left_skill } else { facts.right_skill };
                if have == Some(*skill) && self.run.sent {
                    return (Pass(format!("{} hand {skill}", if *left { "left" } else { "right" })), None);
                }
                if !self.run.sent || now.saturating_sub(self.run.last_send) >= RESELECT_MS {
                    self.run.sent = true;
                    self.run.last_send = now.max(1);
                    return (Wait, Some(Do::Select { left: *left, skill: *skill }));
                }
                (Wait, None)
            }
            Verb::Cast { left, target, count, every_ms } => {
                if self.run.casts >= *count {
                    return (Pass(format!("{} casts", self.run.casts)), None);
                }
                if self.run.casts > 0 && now.saturating_sub(self.run.last_send) < *every_ms {
                    return (Wait, None);
                }
                let Some(here) = facts.position else { return (Wait, None) };
                let aim = match target {
                    CastTarget::Partner => match partner {
                        Some(p) => crate::casts::CastAim::Unit { unit_type: 0, unit_id: p.id },
                        None => return (Fail("no partner".into()), None),
                    },
                    // A self skill (Burst of Speed, an aura) goes out at the hero's own subtile, as the window
                    // sends a press: the cast guard knows no unit position for the local player (UnknownUnit).
                    CastTarget::Own => crate::casts::CastAim::Point { x: here.0, y: here.1 },
                    CastTarget::Monster => match facts.monsters.first() {
                        Some(&(id, _)) => crate::casts::CastAim::Unit { unit_type: 1, unit_id: id },
                        None => return (Wait, None),
                    },
                    CastTarget::Point(dx, dy) => {
                        let to = |v: u16, d: i32| (i32::from(v) + d).clamp(0, 65535) as u16;
                        crate::casts::CastAim::Point { x: to(here.0, *dx), y: to(here.1, *dy) }
                    }
                };
                self.run.casts += 1;
                self.run.last_send = now.max(1);
                eprintln!("duo: cast {} {}/{count} at {aim:?}", if *left { "left" } else { "right" }, self.run.casts);
                (Wait, Some(Do::Cast { left: *left, aim }))
            }
            Verb::Hunt(d) => {
                let Some(here) = facts.position else { return (Wait, None) };
                if let Some(&(id, at)) = facts.monsters.first() {
                    if chebyshev(here, at) <= *d {
                        return (Pass(format!("monster {id} at {at:?}, us {here:?}")), None);
                    }
                    // The first run toward a monster goes at once, even right after a search move.
                    if !self.run.sent || now.saturating_sub(self.run.last_send) >= NEAR_REPEAT_MS {
                        self.run.sent = true;
                        self.run.last_send = now.max(1);
                        return (Wait, Some(Do::Act(Action::Move { target: Position { x: at.0, y: at.1 }, run: true })));
                    }
                    return (Wait, None);
                }
                let from = *self.run.search_from.get_or_insert(here);
                let due = self.run.last_send == 0 || now.saturating_sub(self.run.last_send) >= WP_SEARCH_MS;
                let Some(&(dx, dy)) = WP_SEARCH.get(self.run.search).filter(|_| due) else { return (Wait, None) };
                self.run.search += 1;
                self.run.last_send = now.max(1);
                let to = |v: u16, d: i32| (i32::from(v) + d).clamp(0, 65535) as u16;
                (Wait, Some(Do::Act(Action::Move { target: Position { x: to(from.0, dx), y: to(from.1, dy) }, run: true })))
            }
            Verb::Spot => {
                self.spot = facts.position;
                (if facts.position.is_some() { Pass(format!("spot {:?}", facts.position)) } else { Wait }, None)
            }
            Verb::Back(d) => {
                let Some(spot) = self.spot else { return (Fail("no Spot".into()), None) };
                let Some(here) = facts.position else { return (Wait, None) };
                if chebyshev(here, spot) <= *d {
                    return (Pass(format!("us {here:?}, spot {spot:?}")), None);
                }
                if self.run.last_send == 0 || now.saturating_sub(self.run.last_send) >= NEAR_REPEAT_MS {
                    self.run.last_send = now.max(1);
                    return (Wait, Some(Do::Act(Action::Move { target: Position { x: spot.0, y: spot.1 }, run: true })));
                }
                (Wait, None)
            }
            Verb::MarkXp => {
                self.marked_xp = facts.xp;
                (if facts.xp.is_some() { Pass(format!("xp {:?}", facts.xp)) } else { Wait }, None)
            }
            Verb::XpGained => match (self.marked_xp, facts.xp) {
                (Some(was), Some(is)) if is > was => (Pass(format!("{was} -> {is} (+{})", is - was)), None),
                (None, _) => (Fail("no MarkXp".into()), None),
                _ => (Wait, None),
            },
            Verb::AwaitPartnerState { state, on } => {
                let Some(states) = partner.and_then(|p| p.states.as_ref()) else { return (Wait, None) };
                (if states.contains(state) == *on { Pass(format!("states {states:?}")) } else { Wait }, None)
            }
            Verb::AwaitPartnerRate { kind, cmp, value } => {
                let Some(p) = partner else { return (Wait, None) };
                let have = match kind {
                    RateKind::Fcr => p.rates.map(|r| i64::from(r.0)),
                    RateKind::Attack => p.rates.map(|r| i64::from(r.1)),
                    RateKind::Velocity => p.velocity.map(i64::from),
                };
                (if have.is_some_and(|h| cmp.holds(h, *value)) { Pass(format!("{kind:?} {have:?} (rates {:?} velocity {:?})", p.rates, p.velocity)) } else { Wait }, None)
            }
            Verb::AwaitQuantity { skill, cmp, value } => {
                let have = facts.quantities.get(skill).copied().unwrap_or(0);
                (if cmp.holds(i64::from(have), *value) { Pass(format!("skill {skill} quantity {have}")) } else { Wait }, None)
            }
            Verb::AwaitPartnerCast(skill) => {
                let Some(p) = partner else { return (Wait, None) };
                let start = *self.run.cast_serial.get_or_insert(p.cast.map(|c| c.1));
                match p.cast {
                    Some((s, serial)) if s == *skill && Some(serial) != start => (Pass(format!("skill {s} serial {serial}, rates {:?}", p.rates)), None),
                    _ => (Wait, None),
                }
            }
            Verb::Record(on) => {
                if self.recording != *on {
                    self.recording = *on;
                    crate::ui::recorder::SCRIPT_TOGGLE.store(true, Ordering::Relaxed);
                }
                (Pass(format!("recording {on}")), None)
            }
            Verb::Shot(name) => {
                let Some(dir) = self.dump.clone() else { return (Pass("no dump folder".into()), None) };
                match &self.run.shot {
                    None => {
                        self.shots += 1;
                        let path = dir.join(format!("{:02}-{}-{}.png", self.shots, self.role, name));
                        let _ = std::fs::remove_file(&path);
                        dump(path.clone());
                        self.run.shot = Some(path);
                        (Wait, None)
                    }
                    Some(path) if path.exists() => (Pass(path.display().to_string()), None),
                    Some(path) if now.saturating_sub(self.run.began) >= step.timeout_ms => (Pass(format!("{} not written", path.display())), None),
                    Some(_) => (Wait, None),
                }
            }
        }
    }
}

enum Verdict {
    Pass(String),
    Wait,
    Fail(String),
}

/// The first cell of our 10x4 grid that no own trade item uses (1x1 offers; the planner checks the footprint).
fn free_cell(ours: &[(u32, String)]) -> Option<(u8, u8)> {
    // Our offers are 1x1 and placed by this script in order, so the next index is free.
    let n = ours.len() as u8;
    (n < 40).then(|| (n % 10, n / 10))
}

/// The facts of the confirmed world (all but the partner's drawn unit, which the window's tracker adds), with the log
/// lines after `after_seq`.
pub fn world_facts(world: &crate::world::ClientWorld, wire: &crate::wire::Wire, ready: bool, after_seq: u64) -> Facts {
    use crate::live_items::Place;
    let roster = &world.party;
    let local = roster.local().or(world.player_id);
    let members = roster.members();
    let local_party = local.and_then(|l| members.iter().find(|m| m.player == l)).and_then(|m| m.party());
    let partner = members.iter().find(|m| Some(m.player) != local).map(|m| Partner {
        id: m.player,
        name: m.name.clone(),
        class: m.class,
        level: m.level,
        party: m.party(),
        state: m.party_state,
        flags_to: local.and_then(|l| roster.flags(l, m.player)),
        flags_from: local.and_then(|l| roster.flags(m.player, l)),
        unit: None,
        states: None,
        rates: None,
        velocity: None,
        cast: None,
    });
    let code = |item: &crate::live_items::LiveItem| item.code.as_ref().map_or("?", |c| c.as_str()).trim().to_string();
    let mut ours = Vec::new();
    let mut theirs = Vec::new();
    let mut bag = Vec::new();
    let mut held = BTreeMap::new();
    for item in world.items.items() {
        match item.place {
            Place::Trade { .. } => ours.push((item.id, code(item))),
            Place::TradeOffer { .. } => theirs.push((item.id, code(item))),
            _ => {}
        }
        if !world.items.is_local(item) {
            continue;
        }
        if matches!(item.place, Place::Bag { .. } | Place::Equipped(_) | Place::Belt(_) | Place::Cube { .. } | Place::Stash { .. }) {
            *held.entry(code(item)).or_insert(0) += 1;
        }
        if let (Place::Bag { .. }, Some(at)) = (item.place, world.items.panel_location(item)) {
            bag.push(BagItem { id: item.id, code: code(item), at, size: world.items.size_of(item) });
        }
    }
    let overhead = partner
        .as_ref()
        .map(|p| wire.log.overhead().into_iter().filter(|o| o.unit_type == 0 && o.unit_id == p.id).map(|o| crate::wire::chat_view::strip_colors(&o.text)).collect())
        .unwrap_or_default();
    Facts {
        ready,
        local,
        position: world.position.map(|p| (p.x, p.y)),
        level: world.current_level(),
        menu: world.waypoints.open().map(|m| m.object),
        local_party,
        partner,
        trade: wire.trade.view(),
        ours,
        theirs,
        log: wire.log.lines().iter().filter(|l| l.seq > after_seq).map(|l| (l.seq, crate::wire::chat_view::strip_colors(&l.text))).collect(),
        overhead,
        gold: world.hud.attributes.get(&14).copied(),
        bag,
        held,
        left_skill: world.hud.left_skill,
        right_skill: world.hud.right_skill,
        xp: world.hud.attributes.get(&13).copied(),
        monsters: hostile_monsters(world),
        quantities: [217u16, 218, 219, 220].into_iter().filter_map(|id| Some((id, world.skills.skill(id)?.quantity?))).collect(),
        portals: Vec::new(),
    }
}

/// tcpip-mp 1212: the living hostile monsters (no NPC, no pet or hireling), nearest to the hero first, within
/// [`HUNT_RANGE`].
fn hostile_monsters(world: &crate::world::ClientWorld) -> Vec<(u32, (u16, u16))> {
    let Some(here) = world.position.map(|p| (p.x, p.y)) else { return Vec::new() };
    let mut near: Vec<(i32, u32, (u16, u16))> = world
        .monsters
        .units()
        .filter(|u| u.alive() && !u.class.npc && world.pets.assignment(u.id.0).is_none())
        .map(|u| {
            let at = (u.position.x, u.position.y);
            (chebyshev(here, at), u.id.0, at)
        })
        .filter(|m| m.0 <= HUNT_RANGE)
        .collect();
    near.sort();
    near.into_iter().map(|(_, id, at)| (id, at)).collect()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod velocity_tests {
    use super::*;
    use crate::world::ClientWorld;
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_gs::unit_states::{StateMessage, StateStat};
    use d2_gs::party_roster::{Decoded, SRV_PLAYER_JOIN, decode};

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/_hook_duo_script_tests.rs"));

}
