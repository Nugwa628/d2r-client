//! The damage the game server reports: a log, damage per second and the numbers over monsters.
//!
//! The server half of the mod forwards `server.combat.hit` and `server.unit.killed` unchanged. Damage is counted in
//! 256ths and is what remains after defenses, before the server takes it from the victim's life.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;

const MESSAGE_HIT: u8 = b'1';
const MESSAGE_KILL: u8 = b'2';

pub const ELEMENTS: [&str; 6] = ["physical", "magic", "fire", "lightning", "cold", "poison"];

pub const UNIT_PLAYER: u8 = 0;
pub const UNIT_MONSTER: u8 = 1;

const LOG_LIMIT: usize = 5000;
/// A pause this long ends a fight.
const FIGHT_GAP: Duration = Duration::from_secs(5);
pub const FLOAT_TIME: Duration = Duration::from_millis(1100);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub attacker: u32,
    pub attacker_kind: u8,
    pub victim: u32,
    pub victim_kind: u8,
    pub victim_class: i32,
    /// By [`ELEMENTS`], in 256ths.
    pub parts: [i32; 6],
    pub total: i32,
    pub flags: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Message {
    Hit(Hit),
    Kill { killer: u32, victim: u32, victim_class: i32, level: i32, experience: i32 },
}

/// A message of the server half: one digit and the JSON payload of the hook.
pub fn decode(bytes: &[u8]) -> Option<Message> {
    let (kind, body) = bytes.split_first()?;
    let v: Value = serde_json::from_slice(body).ok()?;
    let word = |key: &str| v[key].as_u64().and_then(|n| u32::try_from(n).ok());
    let int = |key: &str| v[key].as_i64().and_then(|n| i32::try_from(n).ok());
    let kind_of = |key: &str| v[key].as_u64().and_then(|n| u8::try_from(n).ok());
    match *kind {
        MESSAGE_HIT => Some(Message::Hit(Hit {
            attacker: word("attacker_guid")?,
            attacker_kind: kind_of("attacker_kind")?,
            victim: word("victim_guid")?,
            victim_kind: kind_of("victim_kind")?,
            victim_class: int("victim_class")?,
            parts: [int("phys")?, int("mag")?, int("fire")?, int("light")?, int("cold")?, int("pois")?],
            total: int("dmg_total")?,
            flags: word("hit_flags")?,
        })),
        MESSAGE_KILL => Some(Message::Kill {
            killer: word("killer_guid")?,
            victim: word("victim_guid")?,
            victim_class: int("victim_class")?,
            level: int("victim_level")?,
            experience: int("base_experience")?,
        }),
        _ => None,
    }
}

/// The marker of the server half in the log of the local server, before a message.
const LOG_MARK: &str = "[mod:theorycrafter] INFO: damage ";

/// A message from a line of the local server's log. The mod works only in games this client hosts, so the log of its
/// own server reaches it in every version, and the game's wire stays unchanged.
pub fn from_log(line: &str) -> Option<Message> {
    decode(line.strip_prefix(LOG_MARK)?.as_bytes())
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// Since the log started.
    pub at: Duration,
    pub message: Message,
}

#[derive(Clone, Copy, Debug)]
pub struct Floater {
    pub victim: u32,
    pub victim_kind: u8,
    /// In points of life, at least 1.
    pub amount: i64,
    /// Index into [`ELEMENTS`] of the largest part.
    pub element: usize,
    pub born: Instant,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fight {
    pub hits: u32,
    pub kills: u32,
    pub total: f64,
    pub parts: [f64; 6],
    pub biggest: f64,
    pub seconds: f64,
    pub taken: f64,
    pub by_victim: BTreeMap<i32, f64>,
}

impl Fight {
    pub fn dps(&self) -> f64 {
        // A single hit has no length; count it over one second.
        self.total / self.seconds.max(1.0)
    }
}

pub struct Log {
    start: Instant,
    pub entries: VecDeque<Entry>,
    pub floaters: Vec<Floater>,
    pub fight: Fight,
    pub session: Fight,
    fight_start: Instant,
    last_hit: Option<Instant>,
}

impl Default for Log {
    fn default() -> Self {
        Self::at(Instant::now())
    }
}

impl Log {
    pub fn at(now: Instant) -> Self {
        Self {
            start: now,
            entries: VecDeque::new(),
            floaters: Vec::new(),
            fight: Fight::default(),
            session: Fight::default(),
            fight_start: now,
            last_hit: None,
        }
    }

    /// Adds a message. `own` says whether a unit is the player or fights for the player.
    pub fn push(&mut self, message: Message, now: Instant, own: impl Fn(u8, u32) -> bool) {
        if self.entries.len() == LOG_LIMIT {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry { at: now.saturating_duration_since(self.start), message });
        match message {
            Message::Hit(hit) => {
                let gap = self.last_hit.map(|last| now.saturating_duration_since(last));
                if gap.is_none_or(|g| g > FIGHT_GAP) {
                    self.fight = Fight::default();
                    self.fight_start = now;
                } else if let Some(gap) = gap {
                    // Only time spent fighting counts for the session.
                    self.session.seconds += gap.as_secs_f64();
                }
                self.last_hit = Some(now);
                let amount = f64::from(hit.total) / 256.0;
                let dealt = own(hit.attacker_kind, hit.attacker) && hit.victim_kind == UNIT_MONSTER;
                for fight in [&mut self.fight, &mut self.session] {
                    if dealt {
                        fight.hits += 1;
                        fight.total += amount;
                        fight.biggest = fight.biggest.max(amount);
                        for (sum, part) in fight.parts.iter_mut().zip(hit.parts) {
                            *sum += f64::from(part) / 256.0;
                        }
                        *fight.by_victim.entry(hit.victim_class).or_default() += amount;
                    } else if hit.victim_kind == UNIT_PLAYER {
                        fight.taken += amount;
                    }
                }
                self.fight.seconds = now.saturating_duration_since(self.fight_start).as_secs_f64();
                let element = (0..6).max_by_key(|i| (hit.parts[*i], 6 - i)).unwrap_or(0);
                self.floaters.push(Floater { victim: hit.victim, victim_kind: hit.victim_kind, amount: (amount.round() as i64).max(1), element, born: now });
            }
            Message::Kill { .. } => {
                self.fight.kills += 1;
                self.session.kills += 1;
            }
        }
    }

    pub fn tick(&mut self, now: Instant) {
        self.floaters.retain(|f| now.saturating_duration_since(f.born) < FLOAT_TIME);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn csv(&self, name: impl Fn(i32) -> String) -> String {
        let mut out = format!("seconds,event,attacker,victim,victim name,total,{}\n", ELEMENTS.join(","));
        for e in &self.entries {
            let at = e.at.as_secs_f64();
            let quoted = |class| format!("\"{}\"", name(class).replace('"', "'"));
            out += &match e.message {
                Message::Hit(h) => {
                    let parts: Vec<_> = h.parts.iter().map(|p| format!("{:.2}", f64::from(*p) / 256.0)).collect();
                    let victim = if h.victim_kind == UNIT_MONSTER { quoted(h.victim_class) } else { "\"player\"".into() };
                    format!("{at:.2},hit,{},{},{victim},{:.2},{}\n", h.attacker, h.victim, f64::from(h.total) / 256.0, parts.join(","))
                }
                Message::Kill { killer, victim, victim_class, .. } => format!("{at:.2},kill,{killer},{victim},{},,,,,,,\n", quoted(victim_class)),
            };
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The field names and their order are those of the server's hook payload.
    fn hit(total: i32, fire: i32) -> Vec<u8> {
        format!(
            r#"1{{"attacker_guid":7,"attacker_kind":0,"victim_guid":9,"victim_kind":1,"victim_class":19,"phys":{},"fire":{fire},"light":0,"cold":0,"mag":0,"pois":0,"dmg_total":{total},"hit_flags":3}}"#,
            total - fire
        )
        .into_bytes()
    }

    #[test]
    fn a_hit_decodes_by_element_and_a_broken_one_does_not() {
        let bytes = hit(2560, 512);
        let Some(Message::Hit(h)) = decode(&bytes) else { panic!("not a hit") };
        assert_eq!((h.attacker, h.victim, h.victim_class, h.total, h.flags), (7, 9, 19, 2560, 3));
        assert_eq!(h.parts, [2048, 0, 512, 0, 0, 0]);
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(b"1{}"), None);
        assert_eq!(decode(b"9{}"), None);
        assert_eq!(decode(&[]), None);
    }

    #[test]
    fn a_kill_decodes() {
        let kill = br#"2{"attacker_guid":5,"killer_guid":7,"victim_guid":9,"victim_class":19,"victim_level":3,"base_experience":18}"#;
        assert_eq!(decode(kill), Some(Message::Kill { killer: 7, victim: 9, victim_class: 19, level: 3, experience: 18 }));
    }

    #[test]
    fn the_log_line_of_a_hit_reads_like_its_message() {
        let bytes = hit(2560, 512);
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert_eq!(from_log(&format!("{LOG_MARK}{text}")), decode(&bytes));
        assert_eq!(from_log(&text), None);
        assert_eq!(from_log("d2-server: ready"), None);
    }

    #[test]
    fn damage_per_second_counts_own_hits_of_one_fight() {
        let t = Instant::now();
        let mut log = Log::at(t);
        let message = decode(&hit(25600, 0)).unwrap();
        let own = |kind, id| kind == UNIT_PLAYER && id == 7;
        for s in [0, 1, 2, 4] {
            log.push(message, t + Duration::from_secs(s), own);
        }
        assert_eq!((log.fight.hits, log.fight.total, log.fight.seconds, log.fight.dps()), (4, 400.0, 4.0, 100.0));
        // A foreign hit is logged and not counted.
        log.push(message, t + Duration::from_secs(4), |_, _| false);
        assert_eq!((log.fight.hits, log.entries.len()), (4, 5));
        // After a pause a new fight starts; the session keeps both and leaves the pause out.
        log.push(message, t + Duration::from_secs(60), own);
        assert_eq!((log.fight.hits, log.session.hits, log.session.seconds), (1, 5, 4.0));
        log.tick(t + Duration::from_secs(60));
        assert_eq!(log.floaters.iter().map(|f| f.amount).collect::<Vec<_>>(), [100]);
        assert_eq!(log.csv(|c| format!("m{c}")).lines().count(), 7);
    }
}
