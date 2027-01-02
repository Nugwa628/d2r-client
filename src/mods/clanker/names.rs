//! Names of the game for speech recognition: a word list for the recognizer, and a correction of what it misheard.
//!
//! Speech models know few of the game's names and write what sounds alike ("tall russia amulet"). The correction
//! compares runs of words with every name the mods know by sound and by letters. Ordinary words are left alone.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Words of everyday speech and of orders to Clanker. Alone they are never taken for a misheard name.
const ORDINARY: &str = "a able about above act add after again against ago ahead all almost alone along already also always am an and another any \
anyone anything are area around as ask at attack away back bad be because been before behind being best better between big bit boots both bow bring but buy by call \
came can cannot cast change character charm check chest class clear close cold come could cow cows create damage day dead deal defense delete did die different \
difficulty do does done down drop drops each easy edit eight eighty elite else end enemies enemy enough equip even ever every everything example faster few \
fifteen fifty fight find fine fire first five for forty found four from full game games gave get getting give gloves go going gold gone good got great group had half hand hard \
has have he heal health hell hello help her here hero high highest him his hit hold how hundred i if immune in inside instead into inventory is it item items its \
jewel just keep kill killed know large last least leave left less let level life light lightning like list little long look lot low lower made magic make mana \
many map max maximum may maybe me mean middle might mine minute monster monsters more most move much must my name near need never new next nice nightmare nine ninety no none \
normal not nothing now number of off okay old on once one only open or other our out over own perfect per physical place play player players please point points poison \
possible potion power pretty put quality quick quickly random rare rate reach really remove resistance resistances right ring room run runes said same save say second see seem set \
seven seventy she shield should show side since six sixty skill skills slot slow small so socket sockets some something soon spawn speed spell stand start stash stats stay still stop \
strength strong stuff super sure sword take talk tell ten than thank thanks that the their them then there these they thing things think third thirty this those thousand three \
through time times to today together tomorrow too took top total town travel try turn twelve twenty two under unique until up upgrade us use used using value very wait walk want \
was watch way we weapon wear well went were what when where which while who whole why will win with without work works world worse worst would wrong year yes yet you your";

/// Lowercase letters and digits only, for forgiving name matches.
pub fn norm(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The single letters to add, drop or change until `a` is `b`.
pub fn distance(a: &str, b: &str) -> u32 {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<u32> = (0..=b.len() as u32).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i as u32 + 1;
        for (j, y) in b.iter().enumerate() {
            let changed = diagonal + u32::from(x != *y);
            diagonal = row[j + 1];
            row[j + 1] = changed.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()]
}

struct Entry {
    name: String,
    letters: String,
    sound: String,
    words: usize,
    /// A single word out of a longer name.
    part: bool,
}

pub struct Names {
    entries: Vec<Entry>,
    exact: HashMap<String, usize>,
    words: HashSet<String>,
    ordinary: HashSet<&'static str>,
}

/// A stretch of text. `heard` has the recognizer's words where a name replaced them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub heard: Option<String>,
}

/// How a word sounds, roughly: its consonants in groups that are easily confused, without repeats.
fn sound(letters: &str) -> String {
    let c: Vec<char> = letters.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        let next = c.get(i + 1).copied().unwrap_or(' ');
        let (code, used) = match (c[i], next) {
            ('p', 'h') => ("f", 2),
            ('c', 'k' | 'h') | ('k', 'h') => ("k", 2),
            ('s', 'h') => ("s", 2),
            ('t', 'h') => ("t", 2),
            ('g', 'h') => ("k", 2),
            ('c', 'e' | 'i' | 'y') => ("s", 1),
            ('c' | 'k' | 'q' | 'g', _) => ("k", 1),
            ('x', _) => ("ks", 1),
            ('s' | 'z', _) => ("s", 1),
            ('f' | 'v', _) => ("f", 1),
            ('d' | 't', _) => ("t", 1),
            ('b' | 'p', _) => ("p", 1),
            ('a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'h' | 'w' | '\'', _) => ("", 1),
            (other, _) => {
                if !out.ends_with(other) {
                    out.push(other);
                }
                ("", 1)
            }
        };
        for k in code.chars() {
            if !out.ends_with(k) {
                out.push(k);
            }
        }
        i += used;
    }
    out
}

fn likeness(a: &str, b: &str) -> f32 {
    let longest = a.chars().count().max(b.chars().count()).max(1);
    1.0 - distance(a, b) as f32 / longest as f32
}

impl Names {
    pub fn from_list(names: &[&str]) -> Self {
        let mut me = Self { entries: Vec::new(), exact: HashMap::new(), words: HashSet::new(), ordinary: ORDINARY.split_whitespace().collect() };
        for name in names {
            me.add(name, false);
            // "Tal Rasha's Adjudication" is also asked for as a Tal Rasha amulet.
            if let Some((owner, _)) = name.split_once("'s ").filter(|o| o.0.contains(' ')) {
                me.add(owner, false);
            }
        }
        for name in names {
            for word in name.split_whitespace() {
                let letters = norm(word.trim_end_matches("'s"));
                if letters.chars().count() >= 6 && !me.ordinary.contains(letters.as_str()) {
                    me.add(word.trim_end_matches("'s").trim_matches(|c: char| !c.is_alphanumeric()), true);
                }
                me.words.insert(letters);
                me.words.insert(norm(word));
            }
        }
        me
    }

    /// The names of all mods, made once for each set of lists.
    pub fn current(lists: &[Arc<Vec<String>>]) -> Arc<Self> {
        static MADE: Mutex<Option<(Vec<Arc<Vec<String>>>, Arc<Names>)>> = Mutex::new(None);
        let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((of, names)) = made.as_ref() && of.len() == lists.len() && of.iter().zip(lists).all(|(a, b)| Arc::ptr_eq(a, b) || a == b) {
            return names.clone();
        }
        let names = Arc::new(Self::from_list(&lists.iter().flat_map(|l| l.iter().map(String::as_str)).collect::<Vec<_>>()));
        *made = Some((lists.to_vec(), names.clone()));
        names
    }

    fn add(&mut self, name: &str, part: bool) {
        let letters = norm(name);
        if letters.chars().count() < 3 || name.chars().any(|c| c.is_control()) || self.exact.contains_key(&letters) {
            return;
        }
        self.exact.insert(letters.clone(), self.entries.len());
        self.entries.push(Entry { name: name.to_string(), sound: sound(&letters), letters, words: name.split_whitespace().count(), part });
    }

    fn known(&self, word: &str) -> bool {
        let one = |w: &str| self.ordinary.contains(w) || self.words.contains(w);
        one(word)
            || word.strip_suffix('s').is_some_and(one)
            || word.strip_suffix("es").is_some_and(one)
            || word.strip_suffix("ies").is_some_and(|w| one(&format!("{w}y")))
            || word.chars().all(|c| c.is_ascii_digit())
    }

    /// The best name for some words that are none, with its score.
    fn misheard(&self, words: &[&str]) -> Option<(usize, f32)> {
        let letters: String = words.concat();
        let count = letters.chars().count();
        if count < 5 || words.iter().all(|w| self.known(w)) {
            return None;
        }
        let heard = sound(&letters);
        let mut best: Option<(usize, f32)> = None;
        for (i, e) in self.entries.iter().enumerate() {
            let length = e.letters.chars().count();
            if length < 5 || words.len() > e.words + 2 || e.words > words.len() + 2 || length.abs_diff(count) > 1 + length / 3 {
                continue;
            }
            let same_sound = e.sound == heard && heard.chars().count() >= 3;
            let like = likeness(&letters, &e.letters);
            let needed = match (same_sound, e.part || words.len() == 1) {
                (true, false) => 0.55,
                (true, true) => 0.62,
                (false, _) if length >= 7 => 0.80,
                _ => 0.85,
            };
            // A whole name goes before a word of another one.
            let score = like + if same_sound { 0.15 } else { 0.0 } - if e.part { 0.05 } else { 0.0 };
            if like >= needed && best.is_none_or(|b| score > b.1) {
                best = Some((i, score));
            }
        }
        best
    }

    /// Puts installed names where the recognizer wrote something that sounds like them.
    pub fn correct(&self, text: &str) -> Vec<Piece> {
        struct Word<'t> {
            whole: &'t str,
            /// Punctuation before and after the word, and a possessive ending.
            before: &'t str,
            after: &'t str,
            core: String,
        }
        let words: Vec<Word> = text
            .split_whitespace()
            .map(|whole| {
                let start = whole.find(char::is_alphanumeric).unwrap_or(whole.len());
                let end = whole.rfind(char::is_alphanumeric).map_or(start, |i| i + whole[i..].chars().next().map_or(1, char::len_utf8));
                let mut core = &whole[start..end];
                for ending in ["'s", "’s"] {
                    core = core.strip_suffix(ending).unwrap_or(core);
                }
                Word { whole, before: &whole[..start], after: &whole[start + core.len()..], core: norm(core) }
            })
            .collect();
        // Words of one name have no punctuation between them, a possessive aside.
        let joined = |from: usize, n: usize| {
            words[from..from + n].iter().enumerate().all(|(i, w)| {
                !w.core.is_empty() && (i == 0 || w.before.is_empty()) && (i + 1 == n || matches!(w.after, "" | "'s" | "’s"))
            })
        };
        let mut taken = vec![false; words.len()];
        let mut names: Vec<(usize, usize, usize, bool)> = Vec::new();
        for n in (1..=6).rev() {
            for from in 0..(words.len() + 1).saturating_sub(n) {
                if taken[from..from + n].iter().any(|t| *t) || !joined(from, n) {
                    continue;
                }
                let plain: String = words[from..from + n].iter().map(|w| w.core.as_str()).collect();
                let owned: String = words[from..from + n].iter().map(|w| norm(&format!("{}{}", w.core, w.after))).collect();
                if let Some(i) = self.exact.get(&plain).or_else(|| self.exact.get(&owned)) && (n > 1 || !self.known(&plain)) {
                    taken[from..from + n].fill(true);
                    names.push((from, n, *i, false));
                }
            }
        }
        let mut maybe: Vec<(f32, usize, usize, usize)> = Vec::new();
        for n in 1..=5 {
            for from in 0..(words.len() + 1).saturating_sub(n) {
                if taken[from..from + n].iter().any(|t| *t) || !joined(from, n) {
                    continue;
                }
                let run: Vec<&str> = words[from..from + n].iter().map(|w| w.core.as_str()).collect();
                if let Some((i, score)) = self.misheard(&run) {
                    maybe.push((score, from, n, i));
                }
            }
        }
        maybe.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, from, n, i) in maybe {
            if !taken[from..from + n].iter().any(|t| *t) {
                taken[from..from + n].fill(true);
                names.push((from, n, i, true));
            }
        }
        names.sort_by_key(|n| n.0);
        let mut pieces: Vec<Piece> = Vec::new();
        let mut plain: Vec<&str> = Vec::new();
        let mut at = 0;
        for (from, n, i, wrong) in names {
            plain.extend(words[at..from].iter().map(|w| w.whole));
            at = from + n;
            if !wrong {
                plain.extend(words[from..at].iter().map(|w| w.whole));
                continue;
            }
            if !plain.is_empty() {
                pieces.push(Piece { text: std::mem::take(&mut plain).join(" "), heard: None });
            }
            let heard = words[from..at].iter().map(|w| w.whole).collect::<Vec<_>>().join(" ");
            pieces.push(Piece { text: format!("{}{}{}", words[from].before, self.entries[i].name, words[at - 1].after), heard: Some(heard) });
        }
        plain.extend(words[at..].iter().map(|w| w.whole));
        if !plain.is_empty() {
            pieces.push(Piece { text: plain.join(" "), heard: None });
        }
        pieces
    }
}

pub fn joined(pieces: &[Piece]) -> String {
    pieces.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// As many of the names as fit in `letters`.
pub fn within(names: &[String], letters: usize) -> String {
    let mut out = String::new();
    for n in names {
        if out.chars().count() + n.chars().count() + 2 > letters {
            break;
        }
        if !out.is_empty() {
            out += ", ";
        }
        out += n;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Names {
        Names::from_list(&[
            "Runeword", "Breakpoint", "Harlequin Crest", "Arachnid Mesh", "The Stone of Jordan", "Tal Rasha's Adjudication", "War Traveler",
            "Enigma", "Call to Arms", "Spirit", "Mephisto", "Fallen", "Zombie", "Andariel",
        ])
    }

    #[test]
    fn misheard_names_are_put_right() {
        let names = names();
        for (heard, meant) in [
            ("Create a tall russia amulet, please.", "Create a Tal Rasha amulet, please."),
            ("What does mefisto drop, and a racnid mesh?", "What does Mephisto drop, and Arachnid Mesh?"),
            ("Give me a harley quin crest.", "Give me a Harlequin Crest."),
            ("Where is Andarial's room?", "Where is Andariel's room?"),
            ("the runeward enigma", "the Runeword enigma"),
        ] {
            assert_eq!(joined(&names.correct(heard)), meant);
        }
        let pieces = names.correct("a tall russia amulet");
        assert_eq!(pieces[1], Piece { text: "Tal Rasha".into(), heard: Some("tall russia".into()) });
    }

    #[test]
    fn ordinary_speech_and_right_names_stay_as_they_are() {
        let names = names();
        for text in [
            "Spawn ten zombies and kill all monsters in this room.",
            "How much faster cast rate do I need for the next breakpoint?",
            "Give me a Harlequin Crest and a Stone of Jordan, then spawn ten Fallen.",
            "call to arms, spirit, 25 percent",
            "",
        ] {
            let pieces = names.correct(text);
            assert_eq!(joined(&pieces), text);
            assert!(pieces.iter().all(|p| p.heard.is_none()), "{pieces:?}");
        }
    }

    #[test]
    fn the_word_list_keeps_to_its_length() {
        let list = ["One".to_string(), "Two".into(), "Three".into()];
        assert_eq!(within(&list, 10), "One, Two");
        assert_eq!(within(&list, 2), "");
    }
}
