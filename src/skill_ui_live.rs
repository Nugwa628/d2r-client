//! Console verbs of the headless live check (the wire console, `D2R_WIRE_CONSOLE=1`;
//! three skillui HOOK lines there). They drive the same client paths the window uses and print `K` lines:
//!
//! - `skillui point <id>`: `LocalSkills::request_skill_point` with the installed skill requirements (the play
//!   loop's `Action::AddSkillPoint` path), then `Session::send_skill_point` (C2S 0x3B);
//! - `skillui swap`: `UiCommandGuard::swap_to` to the other confirmed set (the `Action::SelectWeaponSet` path), then
//!   `Session::send_ui` (C2S 0x60);
//! - `skillui state`: unspent points, confirmed weapon set and the exact hard / effective ranks;
//! - `skillui tip <id>`: the Skill Tree tooltip lines of that skill from the confirmed inputs (`skill_desc`).
//!
//! Each server event feeds the guard as the play loop does (0x1D..0x1F attributes, UI packets, load complete). A rank
//! or unspent-point change prints `K rank` / `K points`; a confirmed set change prints `K set` and, through
//! `SwapCue`, the cue name the window would play (`K cue`).

use std::collections::BTreeMap;
use std::io;

use d2_gs::d2gs::{Session, WorldEvent};
use d2_gs::skill_packets::{Effective, HardRank};
use d2_gs::ui_commands::{ActiveWeaponSet, UiCommandGuard};

use crate::presentation::skill_desc::{SkillDescTable, TipKind};
use crate::presentation::skill_ui::SwapCue;
use crate::presentation::WeaponSet;
use crate::skill_requirements::SkillRequirementsTable;
use crate::world::ClientWorld;

const SKILL_POINTS: u8 = 5;

pub(crate) struct Live {
    rules: Option<SkillRequirementsTable>,
    desc: Option<SkillDescTable>,
    ui: UiCommandGuard,
    cue: SwapCue,
    ranks: BTreeMap<u16, (Option<u8>, Option<u16>)>,
    points: Option<u32>,
}

impl Live {
    pub(crate) fn new() -> Self {
        Self { rules: rules(), desc: desc(), ui: UiCommandGuard::new(), cue: SwapCue::default(), ranks: BTreeMap::new(), points: None }
    }

    /// Ok(true): the line was a skillui verb (handled here).
    pub(crate) fn input(&mut self, session: &mut Session, world: &mut ClientWorld, line: &str, now: u64) -> io::Result<bool> {
        let mut words = line.split_whitespace();
        if words.next() != Some("skillui") {
            return Ok(false);
        }
        // The join's game flags (D2GS 0x01), as play.rs gives them to its guard: the swap needs an expansion game.
        self.ui.set_expansion(session.flags.expansion);
        match (words.next(), words.next().and_then(|w| w.parse::<u16>().ok())) {
            (Some("point"), Some(skill)) => {
                let Some(req) = self.rules.as_ref().map(|t| t.get(skill)) else {
                    println!("K refused point {skill} no skill requirements table");
                    return Ok(true);
                };
                let req = match req {
                    Ok(req) => *req,
                    Err(why) => {
                        println!("K refused point {skill} {why:?}");
                        return Ok(true);
                    }
                };
                match world.skills.request_skill_point(skill, &req, now) {
                    Ok(command) => {
                        session.send_skill_point(&command)?;
                        println!("K sent 3b {skill}");
                    }
                    Err(why) => println!("K refused point {skill} {why:?}"),
                }
            }
            (Some("swap"), _) => {
                let target = match self.ui.weapon_set() {
                    Some(ActiveWeaponSet::First) => ActiveWeaponSet::Second,
                    Some(ActiveWeaponSet::Second) => ActiveWeaponSet::First,
                    None => {
                        println!("K refused swap no confirmed weapon set");
                        return Ok(true);
                    }
                };
                match self.ui.swap_to(target, now) {
                    Ok(Some(command)) => {
                        session.send_ui(&command)?;
                        println!("K sent 60 {target:?}");
                    }
                    Ok(None) => println!("K swap nothing to send"),
                    Err(why) => println!("K refused swap {why:?}"),
                }
            }
            (Some("state"), _) => {
                let ranks: Vec<String> = self.ranks.iter().map(|(id, (h, e))| format!("{id}:{}/{}", opt(h), opt(e))).collect();
                println!("K state points {} set {:?} ranks {}", opt(&self.points), self.ui.weapon_set(), ranks.join(" "));
                // The presentation-only levels (`skill_ui_bonus`) and the tooltip inputs they feed.
                let levels = crate::skill_ui_bonus::levels(world);
                let (inputs, _) = crate::skill_ui_feed::skills_view_inputs(world);
                let shown: Vec<String> = levels.ranks.iter().map(|(id, r)| format!("{id}:{r}")).collect();
                println!("K levels computed {} mismatches {:?} unknown {:?} ranks {}", levels.computed, levels.mismatches, levels.unknown, shown.join(" "));
                println!("K inputs mastery {:?} level {:?}", inputs.as_ref().map(|i| i.mastery), inputs.as_ref().and_then(|i| i.level));
            }
            (Some("tip"), Some(skill)) => {
                let (inputs, _) = crate::skill_ui_feed::skills_view_inputs(world);
                match (self.desc.as_ref(), inputs) {
                    (Some(table), Some(inputs)) => match table.lines(&inputs, skill, TipKind::Tree) {
                        Some(lines) => println!("K tip {skill} {}", lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" | ")),
                        None => println!("K tip {skill} none"),
                    },
                    (None, _) => println!("K tip {skill} no installed skill descriptions"),
                    (_, None) => println!("K tip {skill} no confirmed inputs"),
                }
            }
            _ => println!("K unknown {line}"),
        }
        Ok(true)
    }

    /// After `world.apply(event)`.
    pub(crate) fn event(&mut self, world: &ClientWorld, event: &WorldEvent, now: u64) {
        let done = match event {
            WorldEvent::Attribute { .. } | WorldEvent::WideAttribute { .. } => {
                event.attribute().and_then(|(id, raw)| self.ui.on_attribute(u8::try_from(id).ok()?, raw))
            }
            WorldEvent::Ui(packet) => self.ui.on_server_packet(*packet),
            WorldEvent::LoadComplete => {
                self.ui.on_load_complete();
                None
            }
            _ => None,
        }
        .or_else(|| self.ui.tick(now));
        if let Some(done) = done {
            println!("K ui {:?} {:?}", done.command, done.outcome);
        }
        let set = self.ui.weapon_set().map(|s| match s {
            ActiveWeaponSet::First => WeaponSet::One,
            ActiveWeaponSet::Second => WeaponSet::Two,
        });
        let before = self.cue_last();
        if let Some(cue) = self.cue.frame(set) {
            println!("K set {before:?} -> {set:?}");
            println!("K cue {cue}");
        }
        for (id, state) in world.skills.skills() {
            let hard = match state.hard {
                HardRank::Known(h) => Some(h),
                _ => None,
            };
            let effective = match state.effective() {
                Effective::Exact(e) => Some(e),
                _ => None,
            };
            if self.ranks.insert(id, (hard, effective)) != Some((hard, effective)) && hard.is_some_and(|h| h > 0) {
                println!("K rank {id} hard {} effective {}", opt(&hard), opt(&effective));
            }
        }
        let points = world.hud.attributes.get(&u16::from(SKILL_POINTS)).copied();
        if points != self.points {
            println!("K points {}", opt(&points));
            self.points = points;
        }
    }

    fn cue_last(&self) -> Option<WeaponSet> {
        self.cue.last()
    }
}

fn opt<T: std::fmt::Display>(v: &Option<T>) -> String {
    v.as_ref().map_or_else(|| "?".into(), T::to_string)
}

fn rules() -> Option<SkillRequirementsTable> {
    use d2r_assets::item_catalog::CatalogFiles;
    let files = d2r_assets::gamefiles::active()?;
    SkillRequirementsTable::load(|rel| CatalogFiles::read(files, rel)).map_err(|e| println!("K no skill requirements {e}")).ok()
}

fn desc() -> Option<SkillDescTable> {
    let reader = d2r_ui::assets::GameReader::new().map_err(|e| println!("K no game files {e}")).ok()?;
    SkillDescTable::load(&reader).map_err(|e| println!("K no skill descriptions {e}")).ok()
}
