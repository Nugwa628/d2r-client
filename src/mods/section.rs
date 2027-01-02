//! Reads tables of a mod's manifest and names every mistake.

use d2r_ui::bindings::mod_keys::Combo;
use serde_json::{Map, Value};

/// Model services take tool names of up to 64 letters, and the programs put the server's name in front.
pub const NAME_LIMIT: usize = 50;
pub const SHORT_LIMIT: usize = 1_000;

/// A table of the manifest whose keys are all taken. What is left over was misspelled.
pub struct Section<'v> {
    place: String,
    table: &'v Map<String, Value>,
    known: Vec<&'static str>,
}

impl<'v> Section<'v> {
    pub fn of(place: String, v: &'v Value) -> Result<Self, String> {
        let table = v.as_object().ok_or_else(|| format!("{place} must be a table"))?;
        Ok(Self { place, table, known: Vec::new() })
    }

    pub fn get(&mut self, key: &'static str) -> Option<&'v Value> {
        self.known.push(key);
        self.table.get(key)
    }

    pub fn wrong(&self, key: &str, what: &str) -> String {
        format!("{} {key} {what}", self.place).trim_start().to_string()
    }

    pub fn text(&mut self, key: &'static str, limit: usize) -> Result<String, String> {
        let Some(v) = self.get(key) else { return Ok(String::new()) };
        let text = v.as_str().ok_or_else(|| self.wrong(key, "must be a text"))?.trim();
        if text.len() > limit {
            return Err(self.wrong(key, &format!("is longer than {limit} bytes")));
        }
        Ok(text.to_string())
    }

    pub fn needed(&mut self, key: &'static str, limit: usize) -> Result<String, String> {
        let text = self.text(key, limit)?;
        if text.is_empty() { Err(self.wrong(key, "is missing")) } else { Ok(text) }
    }

    pub fn name(&mut self, key: &'static str) -> Result<String, String> {
        let name = self.needed(key, NAME_LIMIT)?;
        // Prompts may also have a minus sign, as mod names do.
        let fits = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if fits { Ok(name) } else { Err(self.wrong(key, "may have only letters, digits, _ and -")) }
    }

    /// A key such as `Ctrl+F9`. Only a command `on_item` can have the right mouse button.
    pub fn combo(&mut self, key: &'static str, on_item: bool) -> Result<Option<Combo>, String> {
        let text = self.text(key, 40)?;
        if text.is_empty() {
            return Ok(None);
        }
        let combo = Combo::parse(&text).ok_or_else(|| self.wrong(key, "is no key such as Ctrl+F9"))?;
        if !combo.fits(on_item) {
            return Err(self.wrong(key, "needs on_item = true for the right mouse button"));
        }
        Ok(Some(combo))
    }

    pub fn flag(&mut self, key: &'static str, default: bool) -> Result<bool, String> {
        match self.get(key) {
            None => Ok(default),
            Some(v) => v.as_bool().ok_or_else(|| self.wrong(key, "must be true or false")),
        }
    }

    pub fn list(&mut self, key: &'static str, limit: usize) -> Result<&'v [Value], String> {
        let Some(v) = self.get(key) else { return Ok(&[]) };
        let list = v.as_array().ok_or_else(|| self.wrong(key, "must be a list"))?;
        if list.len() > limit { Err(self.wrong(key, &format!("has more than {limit} entries"))) } else { Ok(list) }
    }

    pub fn end(self) -> Result<(), String> {
        match self.table.keys().find(|k| !self.known.contains(&k.as_str())) {
            Some(k) => Err(self.wrong(k, "is not known")),
            None => Ok(()),
        }
    }
}
