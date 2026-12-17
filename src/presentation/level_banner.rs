//! The level entry title ("Entering The Blood Moor"): red text centred in the upper screen for a moment whenever the
//! local hero's level changes, the game join included.
//!
//! SOURCE (installed `data/global/ui/layouts/hudlevelnameshd.json`, `LevelNamePanel` `HUDLevelNames`):
//! - `anchor` (0.5, 0.25) of the output. `NameText` has no rect, so the bottom of its line box (alignment h center,
//!   v bottom) sits on the anchor.
//! - `NameText` style: pointSize 54, fontColor 200/20/0, `$DefaultDropShadow`. It names no fontFace (Exocet, the
//!   default face) and no spacing (kerning 1).
//! - `displaySeconds` 2.5: how long the title shows.
//! - `denOfEvilQuestHack` `@EnteringTheDenOfEvilInQuest`: the Den of Evil's (level 8) title while its quest is
//!   available.
//! - The text: levels.txt `LevelEntry` of the level, a levels.json key (`EnteringTheBloodMoor` -> "Entering The Blood
//!   Moor"). Public community documentation (D2R data guide, locbones.github.io/D2R_DataGuide): `LevelEntry` is used
//!   "for displaying the UI popup title string when the player enters the area level".
//!
//! The classic layout places the red area title 140 units above the vertical centre
//! (`hudlevelnames.json` sets `rect.y` to -140). Its image name comes from levels.txt `EntryFile`.
//! - Every frame the level of the room under the hero is compared with the last one. A change starts the title of the
//!   new level and replaces one still showing, so walking back and forth over a border shows every entry.
//! - Without a change there is no title: arriving on the level the hero is already on shows nothing.
//! - While the hero has no room nothing is drawn, and the last level is kept.
//! - The classic swaps the image of the Den of Evil (quest 1) and the Forgotten Tower (quest 5) while their quest is
//!   available. D2R names only the Den (`denOfEvilQuestHack`), so only the Den swaps here. Availability: byte 1 of the
//!   the server's 0x5E quest picks.
//!
//! Show the starting level's title on join, as in retail D2R.
//!
//! Client policy: the timer starts only once no loading screen covers the world, so a join or a waypoint travel
//! behind the loading panel shows the title for its whole time when the world appears. An act travel counts as
//! covered from the moment it is sent: the server's act load moves the hero to the destination level about 40 ms
//! later, while the old act is still drawn.
//!
//! UNRESOLVED: a fade in or out. `LevelNamePanel` has no fade field and the classic draws its image solid for its
//! whole time, so the title is drawn solid for `displaySeconds`.
//! In a negotiated D2R game, a confirmed active area also shows DesecratedText. The two installed
//! durations run from the same uncovered entry. Rotations do not restart the entry timer.
//! While DesecratedText shows, the area name stays up with it for `desecratedDisplaySeconds` (4.0) instead of
//! `displaySeconds` (2.5). Evidence: the supplied retail capture (row terror-zone-entry-95032, 60 fps) shows
//! "Entering The Blood Moor" and "Terrorized" appear in the same frame (1.050 s) and leave in the same frame
//! (last at 5.050 s), 4.0 s, both solid without a fade. Without the terror line the name keeps `displaySeconds`. See [`lines_at`].
//!
//! `D2R_CLIENT_LEVEL_BANNER=0` turns the title off. `D2R_CLIENT_LEVEL_BANNER_DUMP=<dir>` writes a frame with the UI
//! ([`DUMP_AFTER`] into each title) as `<dir>/banner-<n>-L<level>-ui.png` for headless checks.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use d2r_ui::assets::Assets;
use d2r_ui::draw::Rect;
use d2r_ui::jsonc;
use d2r_ui::style::style_of;
use d2r_ui::text::{HAlign, Style, VAlign, em_px};
use d2r_ui::ui::{LAYOUT_HEIGHT, Ui};
use serde_json::Value;

/// The installed layout of the title.
pub const LAYOUT: &str = "hudlevelnameshd.json";
/// Its path in the game files.
pub const LAYOUT_PATH: &str = "data/global/ui/layouts/hudlevelnameshd.json";
/// The panel widget and its text widget.
pub const PANEL: &str = "HUDLevelNames";
pub const NAME_TEXT: &str = "NameText";
/// levels.txt `Id` of the Den of Evil.
pub const LEVEL_DEN_OF_EVIL: u16 = 8;
/// The 0x5E quest pick of the Den of Evil (the quest log's quest index).
pub const DEN_QUEST_PICK: usize = 1;

/// Whether the title is drawn (`D2R_CLIENT_LEVEL_BANNER=0`: off).
pub fn enabled() -> bool {
    std::env::var("D2R_CLIENT_LEVEL_BANNER").map_or(true, |v| v.trim() != "0")
}

/// The installed title text of every level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntryTitles {
    by_level: HashMap<u16, String>,
    den_in_quest: Option<String>,
}

impl EntryTitles {
    /// `entries`: levels.txt (`Id`, `LevelEntry` key); `strings`: levels.json `Key` -> enUS; `den_hack`: the layout's
    /// `denOfEvilQuestHack` (`@Key`). An empty key gives the level no title; a key the strings lack is shown as is.
    pub fn new(entries: impl IntoIterator<Item = (u16, String)>, strings: &HashMap<String, String>, den_hack: Option<&str>) -> Self {
        let text = |key: &str| strings.get(key).cloned().unwrap_or_else(|| key.to_owned());
        let by_level = entries
            .into_iter()
            .filter_map(|(id, key)| {
                let key = key.trim();
                (id > 0 && !key.is_empty()).then(|| (id, text(key)))
            })
            .collect();
        let den_in_quest = den_hack.map(str::trim).and_then(|k| k.strip_prefix('@')).filter(|k| !k.is_empty()).map(text);
        Self { by_level, den_in_quest }
    }

    /// The title of `level`. `den_available`: the Den of Evil quest is available (None: not known yet).
    pub fn title(&self, level: u16, den_available: Option<bool>) -> Option<&str> {
        if level == LEVEL_DEN_OF_EVIL && den_available == Some(true) && let Some(t) = &self.den_in_quest {
            return Some(t);
        }
        self.by_level.get(&level).map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.by_level.is_empty()
    }
}

/// The `denOfEvilQuestHack` of the installed layout text.
pub fn den_hack_of(layout: &str) -> Option<String> {
    let v = jsonc::parse(layout).ok()?;
    jsonc::find(&v, PANEL)?.get("fields")?.get("denOfEvilQuestHack")?.as_str().map(str::to_owned)
}

/// The confirmed inputs of one frame.
#[derive(Clone, Copy, Debug)]
pub struct Inputs<'a> {
    /// The character name; empty: not known yet.
    pub character: &'a str,
    /// The server's `0x03` map seed; None: not in a game (the state is dropped).
    pub game: Option<u32>,
    /// The level of the room under the hero (`Snapshot::hero_level`); None: no room.
    pub level: Option<u16>,
    /// A loading screen covers the world this frame.
    pub covered: bool,
    pub now: Instant,
}

/// When the title shows (see the module notes).
#[derive(Clone, Debug, Default)]
pub struct LevelBanner {
    /// The game (character, seed) the last level belongs to.
    game: Option<(String, u32)>,
    level: Option<u16>,
    /// The level whose title shows, and when it first showed (None: not drawn yet).
    shown: Option<(u16, Option<Instant>)>,
}

impl LevelBanner {
    /// One frame: the level whose title to draw, if any. `hold`: the layout's `displaySeconds`.
    pub fn frame(&mut self, i: Inputs<'_>, hold: Duration) -> Option<u16> {
        let (Some(seed), false) = (i.game, i.character.is_empty()) else {
            *self = Self::default();
            return None;
        };
        if self.game.as_ref().is_none_or(|(name, s)| *s != seed || name != i.character) {
            *self = Self { game: Some((i.character.to_owned(), seed)), ..Self::default() };
        }
        let level = i.level?;
        if self.level != Some(level) {
            self.level = Some(level);
            self.shown = Some((level, None));
        }
        if i.covered {
            return None;
        }
        let (shown, since) = self.shown.as_mut()?;
        let since = *since.get_or_insert(i.now);
        if i.now.saturating_duration_since(since) >= hold {
            self.shown = None;
            return None;
        }
        Some(*shown)
    }
}

/// The installed look of the title.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub anchor: [f32; 2],
    /// `NameText` rect position (layout units from the anchor).
    pub offset: [f32; 2],
    pub style: Style,
    pub hold: Duration,
}

impl Look {
    /// From the installed layout; None when it is missing or has no `NameText`.
    pub fn from_assets(assets: &Assets) -> Option<Self> {
        let lay = assets.layout(LAYOUT);
        let panel = jsonc::fields(&lay, &assets.profile, PANEL)?;
        let name = jsonc::fields(&lay, &assets.profile, NAME_TEXT)?;
        Self::of(&panel, &name)
    }

    fn desecrated(assets: &Assets) -> Option<Self> {
        let lay = assets.layout(LAYOUT);
        let panel = jsonc::fields(&lay, &assets.profile, PANEL)?;
        let text = jsonc::fields(&lay, &assets.profile, "DesecratedText")?;
        Self::text(&panel, &text, "desecratedDisplaySeconds")
    }

    /// From the resolved `fields` of the panel and of its `NameText`.
    pub fn of(panel: &Value, name: &Value) -> Option<Self> {
        Self::text(panel, name, "displaySeconds")
    }

    fn text(panel: &Value, name: &Value, duration: &str) -> Option<Self> {
        let anchor = jsonc::xy_of(panel.get("anchor"));
        let seconds = jsonc::num(panel.get(duration)).filter(|s| s.is_finite() && *s > 0.)?;
        let r = jsonc::rect_of(name.get("rect"));
        Some(Self { anchor, offset: [r.x, r.y], style: style_of(name.get("style")?), hold: Duration::from_secs_f32(seconds) })
    }
}

/// How long into a title its check frame is dumped.
pub const DUMP_AFTER: Duration = Duration::from_millis(600);

impl LevelBanner {
    /// The title that shows and when it started (None: none, or not drawn yet).
    pub fn showing(&self) -> Option<(u16, Instant)> {
        self.shown.and_then(|(level, since)| Some((level, since?)))
    }
}

/// Check frames of the titles (`D2R_CLIENT_LEVEL_BANNER_DUMP`).
#[derive(Clone, Debug, Default)]
pub struct Dumps {
    dir: Option<PathBuf>,
    last: Option<(u16, Instant)>,
    count: u32,
}

impl Dumps {
    pub fn from_env() -> Self {
        Self { dir: std::env::var_os("D2R_CLIENT_LEVEL_BANNER_DUMP").filter(|v| !v.is_empty()).map(PathBuf::from), ..Self::default() }
    }

    #[cfg(test)]
    fn to(dir: impl Into<PathBuf>) -> Self {
        Self { dir: Some(dir.into()), ..Self::default() }
    }

    /// The frame to dump now, once per title, [`DUMP_AFTER`] into it.
    pub fn due(&mut self, showing: Option<(u16, Instant)>, now: Instant) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        let (level, since) = showing?;
        if self.last == Some((level, since)) || now.saturating_duration_since(since) < DUMP_AFTER {
            return None;
        }
        self.last = Some((level, since));
        self.count += 1;
        Some(dir.join(format!("banner-{}-L{level}-ui.png", self.count)))
    }
}

/// The window's title state: the rule, the installed look (read once) and the check frames.
#[derive(Debug, Default)]
pub struct Presenter {
    pub banner: LevelBanner,
    look: Option<Option<Look>>,
    desecrated: Option<Option<Look>>,
    dumps: Option<Dumps>,
}

#[derive(Default)]
pub struct Entry<'a> {
    name: Option<(Look, &'a str)>,
    desecrated: Option<Look>,
}

impl Entry<'_> {
    pub fn draw(&self, u: &mut Ui) {
        if let Some((look, text)) = &self.name {
            draw(u, look, text);
        }
        if let Some(look) = &self.desecrated {
            let text = u.assets.text("@EnteringDesecratedLevelNotification");
            draw(u, look, &text);
        }
    }
}

/// Which lines of one entry show `elapsed` after it started: (area name, terror line). `desecrated`: the
/// `desecratedDisplaySeconds` while the hero's confirmed area is terrorized, None otherwise. The name stays up as
/// long as the terror line (retail capture, see the module notes); a clear of the area drops the terror line at
/// once, and the name with it once `displaySeconds` has passed.
pub fn lines_at(elapsed: Duration, name: Duration, desecrated: Option<Duration>) -> (bool, bool) {
    let extra = desecrated.is_some_and(|d| elapsed < d);
    (elapsed < name || extra, extra)
}

/// Shared by the entry title and the hosted audio tick. A nearby waypoint or
/// cached map is not evidence that the hero is inside a terrorized area.
pub fn in_terror_zone(level: Option<u16>, game: Option<&crate::server_caps::TerrorGame>) -> bool {
    level.zip(game).is_some_and(|(level, game)| game.contains(level))
}

impl Presenter {
    /// Both lines belong to the same entry. A clear must remove the extra line immediately,
    /// even if the area name has already timed out.
    pub fn frame<'t>(
        &mut self, assets: &Assets, titles: &'t EntryTitles, i: Inputs<'_>, den_available: Option<bool>,
        game: Option<&crate::server_caps::TerrorGame>,
    ) -> (Entry<'t>, Option<PathBuf>) {
        let Some(look) = *self.look.get_or_insert_with(|| {
            let look = Look::from_assets(assets);
            if look.is_none() {
                eprintln!("d2r-client level_banner: {LAYOUT} has no {PANEL} {NAME_TEXT}; no level entry title");
            }
            look
        }) else {
            return (Entry::default(), None);
        };
        let desecrated = if in_terror_zone(i.level, game) {
            *self.desecrated.get_or_insert_with(|| Look::desecrated(assets))
        } else {
            None
        };
        let hold = desecrated.map_or(look.hold, |d| look.hold.max(d.hold));
        let mut entry = Entry::default();
        if let Some(level) = self.banner.frame(i, hold) && let Some((_, since)) = self.banner.showing() {
            let (name, extra) = lines_at(i.now.saturating_duration_since(since), look.hold, desecrated.map(|d| d.hold));
            if name {
                entry.name = titles.title(level, den_available).map(|t| (look, t));
            }
            if entry.name.is_some() {
                entry.desecrated = desecrated.filter(|_| extra);
            }
        }
        let dump = self.dumps.get_or_insert_with(Dumps::from_env).due(self.banner.showing(), i.now);
        (entry, dump)
    }
}

#[cfg(test)]
#[test]
fn tz_retail_audio_enters_once_for_adjacent_active_rooms_and_leaves_on_clear() {
    use crate::server_caps::TerrorGame;
    use d2r_audio::music::{TERROR_ENV, TerrorEdge, TerrorZone};

    let game = TerrorGame { active: vec![(34, 86), (35, 91)] };
    let mut director = TerrorZone::default();
    let mut step = |level, state: Option<&TerrorGame>| {
        let edge = director.step(in_terror_zone(level, state));
        (edge, director.overlay())
    };
    let entered = (Some(TerrorEdge::Entered), Some(TERROR_ENV));
    let left = (Some(TerrorEdge::Left), None);
    assert_eq!(step(None, Some(&game)), (None, None));
    assert_eq!(step(Some(33), Some(&game)), (None, None));
    assert_eq!(step(Some(34), Some(&game)), entered);
    assert_eq!(step(Some(34), Some(&game)), (None, Some(TERROR_ENV)));
    assert_eq!(step(Some(35), Some(&game)), (None, Some(TERROR_ENV)));
    assert_eq!(step(Some(35), None), left);
    assert_eq!(step(Some(35), Some(&game)), entered);
    assert_eq!(step(None, Some(&game)), left);
    assert_eq!(step(None, None), (None, None));
}

#[cfg(test)]
#[test]
fn installed_terror_entry_uses_its_own_duration_and_clears_on_rotation() {
    use crate::server_caps::TerrorGame;
    use d2r_ui::assets::GameReader;
    d2r_assets::gamefiles::require();
    let reader = GameReader::new().expect("installed files");
    let tables = crate::presentation::tables::Tables::load(&reader);
    let titles = tables.level_entries();
    let assets = Assets::load(Box::new(reader)).unwrap();
    let game = TerrorGame { active: vec![(2, 88)] };
    let t0 = Instant::now();
    let mut presenter = Presenter { dumps: Some(Dumps::default()), ..Default::default() };
    let mut at = |ms, level, covered, active: bool| {
        let i = Inputs { character: "Hero", game: Some(11), level: Some(level), covered, now: t0 + Duration::from_millis(ms) };
        presenter.frame(&assets, titles, i, None, active.then_some(&game)).0
    };
    assert!(at(0, 2, true, true).desecrated.is_none());
    let start = at(5000, 2, false, true);
    assert_eq!(start.name.map(|(_, text)| text), Some("Entering The Blood Moor"));
    assert_eq!(titles.title(39, None), Some("Entering The Moo Moo Farm"));
    assert_eq!(titles.title(111, None), Some("Entering The Frigid Highlands"));
    let extra = start.desecrated.unwrap();
    assert_eq!((extra.hold, extra.offset), (Duration::from_secs(4), [0., 100.]));
    assert_eq!(assets.text("@EnteringDesecratedLevelNotification"), "Terrorized");
    // Retail keeps the area name up with the terror line for the whole 4 s.
    let later = at(7500, 2, false, true);
    assert!(later.name.is_some() && later.desecrated.is_some());
    let last = at(8999, 2, false, true);
    assert!(last.name.is_some() && last.desecrated.is_some());
    assert!(at(9000, 2, false, true).desecrated.is_none());
    assert!(at(9100, 3, false, true).desecrated.is_none());
    assert!(at(9200, 2, false, true).desecrated.is_some());
    let cleared = at(9300, 2, false, false);
    assert!(cleared.name.is_some() && cleared.desecrated.is_none());
    assert!(at(9400, 3, false, true).desecrated.is_none());
    assert!(at(9500, 2, false, true).desecrated.is_some());
    assert!(at(12000, 2, false, true).desecrated.is_some());
    let cleared_late = at(12001, 2, false, false);
    assert!(cleared_late.name.is_none() && cleared_late.desecrated.is_none());
    // Sub-level crossing inside a multi-level Terror Zone refreshes both lines cleanly.
    let multi = TerrorGame { active: vec![(2, 88), (8, 88)] };
    let i_den = Inputs { character: "Hero", game: Some(11), level: Some(8), covered: false, now: t0 + Duration::from_millis(12100) };
    let sub = presenter.frame(&assets, titles, i_den, Some(true), Some(&multi)).0;
    assert_eq!(sub.name.map(|(_, text)| text), Some("Entering The Den of Evil"));
    let sub_extra = sub.desecrated.expect("sub-zone keeps Terrorized line");
    assert_eq!(sub_extra.style.color, [154. / 255., 72. / 255., 252. / 255., 1.]);
    // Exiting to a non-terrorized area shows only the 1-line area title.
    let i_town = Inputs { character: "Hero", game: Some(11), level: Some(1), covered: false, now: t0 + Duration::from_millis(12200) };
    let exit = presenter.frame(&assets, titles, i_town, Some(true), Some(&multi)).0;
    assert_eq!(exit.name.map(|(_, text)| text), Some("Entering The Rogue Encampment"));
    assert!(exit.desecrated.is_none());
    // A level with no entry title never draws an orphan Terrorized line.
    let empty_titles = EntryTitles::default();
    let i_untitled = Inputs { character: "Hero", game: Some(11), level: Some(2), covered: false, now: t0 + Duration::from_millis(12300) };
    let untitled = presenter.frame(&assets, &empty_titles, i_untitled, None, Some(&multi)).0;
    assert!(untitled.name.is_none() && untitled.desecrated.is_none());
}

fn classic_draw(u: &Ui, look: &Look, text: &str) -> (Style, [f32; 2]) {
    let ratio = u.mode.layout_height() / LAYOUT_HEIGHT;
    let mut style = look.style;
    style.size *= ratio;
    if let Some((c, off)) = style.shadow {
        style.shadow = Some((c, [off[0] * ratio, off[1] * ratio]));
    }
    let offset = [look.offset[0] * ratio, look.offset[1] * ratio];
    let vp = u.viewport();
    let max_w = (vp.w - 4.).max(1.).min(vp.w);
    let max_h = (vp.h - 4.).max(1.).min(vp.h);
    for _ in 0..4 {
        let em = em_px(style.size, u.scale);
        let Some(ink) = u.fonts.ink(style.face, em, style.kerning, text) else { break };
        let (sx, sy) = style.shadow.map_or((0., 0.), |(_, off)| (off[0] * u.scale, off[1] * u.scale));
        let ink_w = (ink[2] + sx.max(0.)) - (ink[0] + sx.min(0.)) + 2.;
        let ink_h = (ink[3] + sy.max(0.)) - (ink[1] + sy.min(0.)) + 2.;
        if (ink_w <= max_w && ink_h <= max_h) || em <= 1. {
            break;
        }
        let shrink = (max_w / ink_w.max(1.)).min(max_h / ink_h.max(1.)).min(0.95);
        style.size *= shrink;
        if let Some((c, off)) = style.shadow {
            style.shadow = Some((c, [off[0] * shrink, off[1] * shrink]));
        }
    }
    let mut o = u.anchored(look.anchor, offset);
    let em = em_px(style.size, u.scale);
    if let Some(ink) = u.fonts.ink(style.face, em, style.kerning, text) {
        let width = u.fonts.measure(style.face, em, style.kerning, text);
        let (asc, desc) = u.fonts.metrics(style.face, em);
        let x = match style.h {
            HAlign::Left => o[0],
            HAlign::Center => o[0] - width * 0.5,
            HAlign::Right => o[0] - width,
        };
        let line_h = asc - desc;
        let top = match style.v {
            VAlign::Top => o[1],
            VAlign::Center => o[1] - line_h * 0.5,
            VAlign::Bottom => o[1] - line_h,
        };
        let baseline = top + asc;
        let (sx, sy) = style.shadow.map_or((0., 0.), |(_, off)| (off[0] * u.scale, off[1] * u.scale));
        let min_x = (x + ink[0] + sx.min(0.)).floor() - 1.;
        let max_x = (x + ink[2] + sx.max(0.)).ceil() + 1.;
        let min_y = (baseline + ink[1] + sy.min(0.)).floor() - 1.;
        let max_y = (baseline + ink[3] + sy.max(0.)).ceil() + 1.;
        if min_x < vp.x {
            o[0] += vp.x - min_x;
        } else if max_x > vp.right() {
            o[0] -= max_x - vp.right();
        }
        if min_y < vp.y {
            o[1] += vp.y - min_y;
        } else if max_y > vp.bottom() {
            o[1] -= max_y - vp.bottom();
        }
    }
    (style, o)
}

/// Draws `text` at the title's place.
pub fn draw(u: &mut Ui, look: &Look, text: &str) {
    if !u.mode.is_classic() {
        let o = u.anchored(look.anchor, look.offset);
        u.text(text, &look.style, Rect::new(o[0], o[1], 0., 0.));
        return;
    }
    let vp = u.viewport();
    if vp.w <= 0. || vp.h <= 0. {
        return;
    }
    let (style, o) = classic_draw(u, look, text);
    u.push_clip(vp);
    u.text(text, &style, Rect::new(o[0], o[1], 0., 0.));
    u.pop_clip();
}

#[cfg(test)]
mod tests;
