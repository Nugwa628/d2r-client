//! Tools and talks for the bundled Clanker mod.
//!
//! The `[clanker]` section of `mod.toml` describes the tools. [`export_clanker_tools!`](crate::export_clanker_tools)
//! carries them out, [`listen`] switches them on, and [`ask`] opens a draft for the player to review.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::{self, Write};

use crate::abi::{HookPhase, host_register_hook};

/// The callback number of the hook for tools. Use other numbers for your own hooks.
pub const CALLBACK: u32 = 0xA551;
const DEPTH_LIMIT: usize = 32;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "d2r_host")]
unsafe extern "C" {
    fn dispatch_hook(name_ptr: i32, name_len: i32, payload_ptr: i32, payload_len: i32, out_ptr: i32, out_cap: i32) -> i32;
}
#[cfg(not(target_arch = "wasm32"))]
unsafe fn dispatch_hook(_: i32, _: i32, _: i32, _: i32, _: i32, _: i32) -> i32 {
    -1
}

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn object<const N: usize>(entries: [(&str, Json); N]) -> Self {
        Self::Object(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut p = Parser { text, at: 0 };
        let value = p.value(0)?;
        p.space();
        (p.at == text.len()).then_some(value)
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

impl From<&str> for Json {
    fn from(v: &str) -> Self {
        Self::Text(v.to_string())
    }
}

impl From<String> for Json {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}

impl From<bool> for Json {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<u32> for Json {
    fn from(v: u32) -> Self {
        Self::Number(v.into())
    }
}

impl From<i32> for Json {
    fn from(v: i32) -> Self {
        Self::Number(v.into())
    }
}

impl From<f64> for Json {
    fn from(v: f64) -> Self {
        Self::Number(v)
    }
}

fn write_text(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_char('"')?;
    for c in text.chars() {
        match c {
            '"' | '\\' => write!(f, "\\{c}")?,
            c if c < ' ' => write!(f, "\\u{:04x}", c as u32)?,
            c => f.write_char(c)?,
        }
    }
    f.write_char('"')
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(n) if n.is_finite() => write!(f, "{n}"),
            Self::Null | Self::Number(_) => f.write_str("null"),
            Self::Bool(b) => write!(f, "{b}"),
            Self::Text(t) => write_text(f, t),
            Self::List(list) => {
                f.write_char('[')?;
                for (i, v) in list.iter().enumerate() {
                    if i > 0 {
                        f.write_char(',')?;
                    }
                    write!(f, "{v}")?;
                }
                f.write_char(']')
            }
            Self::Object(entries) => {
                f.write_char('{')?;
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        f.write_char(',')?;
                    }
                    write_text(f, k)?;
                    write!(f, ":{v}")?;
                }
                f.write_char('}')
            }
        }
    }
}

struct Parser<'t> {
    text: &'t str,
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.at += 1;
        }
    }

    fn take(&mut self, token: &str) -> Option<()> {
        self.text[self.at..].starts_with(token).then(|| self.at += token.len())
    }

    /// Tells after a value whether another one follows.
    fn more(&mut self, end: u8) -> Option<bool> {
        self.space();
        let byte = self.peek()?;
        self.at += 1;
        if byte == b',' { Some(true) } else { (byte == end).then_some(false) }
    }

    fn empty(&mut self, end: u8) -> bool {
        self.space();
        let empty = self.peek() == Some(end);
        self.at += usize::from(empty);
        empty
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > DEPTH_LIMIT {
            return None;
        }
        self.space();
        Some(match self.peek()? {
            b'n' => self.take("null").map(|()| Json::Null)?,
            b't' => self.take("true").map(|()| Json::Bool(true))?,
            b'f' => self.take("false").map(|()| Json::Bool(false))?,
            b'"' => Json::Text(self.string()?),
            b'[' => {
                self.at += 1;
                let mut list = Vec::new();
                let mut more = !self.empty(b']');
                while more {
                    list.push(self.value(depth + 1)?);
                    more = self.more(b']')?;
                }
                Json::List(list)
            }
            b'{' => {
                self.at += 1;
                let mut entries = Vec::new();
                let mut more = !self.empty(b'}');
                while more {
                    self.space();
                    let key = self.string()?;
                    self.space();
                    self.take(":")?;
                    entries.push((key, self.value(depth + 1)?));
                    more = self.more(b'}')?;
                }
                Json::Object(entries)
            }
            _ => {
                let start = self.at;
                while matches!(self.peek(), Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')) {
                    self.at += 1;
                }
                Json::Number(self.text[start..self.at].parse().ok()?)
            }
        })
    }

    fn string(&mut self) -> Option<String> {
        self.take("\"")?;
        let mut out = String::new();
        loop {
            let c = self.text[self.at..].chars().next()?;
            self.at += c.len_utf8();
            match c {
                '"' => return Some(out),
                '\\' => {
                    let escape = self.peek()?;
                    self.at += 1;
                    out.push(match escape {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => self.unicode()?,
                        b'"' | b'\\' | b'/' => escape as char,
                        _ => return None,
                    });
                }
                c => out.push(c),
            }
        }
    }

    fn unit(&mut self) -> Option<u32> {
        let digits = self.text.get(self.at..self.at + 4)?;
        self.at += 4;
        u32::from_str_radix(digits, 16).ok()
    }

    fn unicode(&mut self) -> Option<char> {
        let first = self.unit()?;
        if !(0xD800..0xDC00).contains(&first) {
            return char::from_u32(first);
        }
        self.take("\\u")?;
        let second = self.unit()?.checked_sub(0xDC00).filter(|v| *v < 0x400)?;
        char::from_u32(0x10000 + ((first - 0xD800) << 10) + second)
    }
}

/// A tool Clanker wants to use. The client has checked the arguments against `mod.toml`.
#[derive(Clone, Debug)]
pub struct Call {
    pub tool: String,
    pub arguments: Json,
}

impl Call {
    pub fn text(&self, name: &str) -> Option<&str> {
        match self.arguments.get(name) {
            Some(Json::Text(t)) => Some(t),
            _ => None,
        }
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        match self.arguments.get(name) {
            Some(Json::Number(n)) => Some(*n),
            _ => None,
        }
    }

    pub fn flag(&self, name: &str) -> Option<bool> {
        match self.arguments.get(name) {
            Some(Json::Bool(b)) => Some(*b),
            _ => None,
        }
    }
}

/// Listens to the hook for tools. Call it from `init`.
pub fn listen(mod_id: &str) -> bool {
    let hook = alloc::format!("mod:{}.clanker", mod_id.replace('.', "-"));
    host_register_hook(&hook, HookPhase::Before, 0, CALLBACK) > 0
}

/// Opens an editable draft from a `mod.toml` prompt. `values` fill the `{name}` places in its text.
/// Even with `send = true`, the player must press Enter or click Send.
/// `Ok(())` means Clanker accepted the draft. It does not indicate delivery to a provider.
pub fn ask(mod_id: &str, prompt: &str, values: &[(&str, &str)]) -> Result<(), String> {
    let values = values.iter().map(|(k, v)| (k.to_string(), Json::from(*v))).collect();
    let payload = Json::object([("mod", mod_id.into()), ("prompt", prompt.into()), ("values", Json::Object(values))]).to_string();
    // One call with room for the answer: asking for its length first would open the talk twice.
    let mut out = vec![0u8; payload.len() * 2 + 1024];
    let written = unsafe {
        dispatch_hook(
            HOOK.as_ptr() as i32, HOOK.len() as i32, payload.as_ptr() as i32, payload.len() as i32, out.as_mut_ptr() as i32, out.len() as i32,
        )
    };
    let answer = usize::try_from(written).ok().and_then(|n| core::str::from_utf8(out.get(..n)?).ok()).and_then(Json::parse);
    match answer {
        Some(a) if a.get("accepted") == Some(&Json::Bool(true)) => Ok(()),
        Some(a) => Err(match a.get("error") {
            Some(Json::Text(e)) => e.clone(),
            _ => "the Clanker mod is off".to_string(),
        }),
        None => Err("the Clanker mod gave no answer".to_string()),
    }
}

const HOOK: &str = "mod:clanker.ask";

/// The answer to the payload of the hook for tools.
fn answer(payload: &str, run: fn(&Call) -> Result<Json, String>) -> Option<String> {
    let Json::Object(mut entries) = Json::parse(payload)? else { return None };
    let given = |key: &str| entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let Json::Text(tool) = given("tool")? else { return None };
    let call = Call { tool, arguments: given("arguments")? };
    entries.push(match run(&call) {
        Ok(result) => ("result".to_string(), result),
        Err(error) => ("error".to_string(), error.into()),
    });
    Some(Json::Object(entries).to_string())
}

/// Called by [`export_clanker_tools!`](crate::export_clanker_tools).
pub fn invoke(ptr: i32, len: i32, run: fn(&Call) -> Result<Json, String>) -> i64 {
    if ptr <= 0 || len <= 0 {
        return -2;
    }
    // SAFETY: the host wrote `len` bytes into memory that `d2r_mod_alloc` gave it.
    let payload = unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) };
    let Some(out) = core::str::from_utf8(payload).ok().and_then(|p| answer(p, run)) else { return -3 };
    let out_ptr = crate::__runtime::alloc(out.len() as i32);
    // SAFETY: `alloc` gave room for exactly this text.
    unsafe { core::ptr::copy_nonoverlapping(out.as_ptr(), out_ptr as *mut u8, out.len()) };
    (i64::from(out_ptr) << 32) | out.len() as i64
}

/// Exports `d2r_mod_invoke` for the tools of the mod. A second function gets the callbacks of your other hooks.
#[macro_export]
macro_rules! export_clanker_tools {
    ($run:path) => {
        $crate::export_clanker_tools!($run, |_: u32, _: i32, _: i32| 0i64);
    };
    ($run:path, $other:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_invoke(callback_id: u32, payload_ptr: i32, payload_len: i32) -> i64 {
            if callback_id == $crate::clanker::CALLBACK {
                $crate::clanker::invoke(payload_ptr, payload_len, $run)
            } else {
                ($other)(callback_id, payload_ptr, payload_len)
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_survives_the_way_there_and_back() {
        let text = r#"{"a":[1,-2.5,true,null],"b":{"c":"x \"y\" \\ \u000a"},"d":[],"e":{}}"#;
        assert_eq!(Json::parse(text).unwrap().to_string(), text);
        assert_eq!(Json::parse(r#" [ "\ud83d\ude00\/é" ] "#), Some(Json::List(vec!["😀/é".into()])));
        for bad in ["", "{", "[1,]", "{\"a\"}", "1 2", "\"\\ud83d\"", "tru", "\"\\ud83d\\u0041\""] {
            assert_eq!(Json::parse(bad), None, "{bad}");
        }
        assert_eq!(Json::parse(&"[".repeat(5000)), None);
    }

    #[test]
    fn a_tool_call_gets_a_result_or_an_error() {
        fn run(call: &Call) -> Result<Json, String> {
            match call.tool.as_str() {
                "add" => Ok((call.number("a").unwrap() + 1.0).into()),
                _ => Err("no".to_string()),
            }
        }
        let payload = r#"{"tool":"add","arguments":{"a":2}}"#;
        assert_eq!(answer(payload, run).unwrap(), r#"{"tool":"add","arguments":{"a":2},"result":3}"#);
        assert!(answer(r#"{"tool":"x","arguments":{}}"#, run).unwrap().ends_with(r#""error":"no"}"#));
        assert_eq!(answer("[]", run), None);
    }
}
