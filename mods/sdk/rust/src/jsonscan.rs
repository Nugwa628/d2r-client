//! Streaming reader for a JSON array of objects, for fuel-metered Wasm mods.
//!
//! Building a [`crate::hud::json::Value`] tree for a megabyte of string tables costs hundreds of millions of guest instructions.
//! [`scan_objects`] walks the array once without allocating per value and hands over only the string fields a mod asked for.

use alloc::borrow::Cow;
use alloc::format;
use alloc::string::String;

use crate::swar::{find_either, load, non_ws_bits};

/// The wanted string fields of one object, in the order of the requested keys.
pub type Fields<'a, const N: usize> = [Option<Cow<'a, str>>; N];

/// Calls `each` for every object of the top-level array in `json` with the string values of `keys` (`None` for an absent or non-string field).
///
/// Works on bytes so no pass over the whole text validates UTF-8; only the extracted values are checked. Nested arrays and objects are
/// skipped, a leading byte-order mark is ignored, and strings borrow from `json` unless they contain escapes.
pub fn scan_objects<'a, const N: usize>(
    json: &'a [u8],
    keys: [&str; N],
    mut each: impl FnMut(Fields<'a, N>),
) -> Result<(), String> {
    let bytes = json.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(json);
    let mut at = skip_ws(bytes, 0);
    if bytes.get(at) != Some(&b'[') {
        return Err("expected a JSON array".into());
    }
    at += 1;
    loop {
        at = skip_ws(bytes, at);
        match bytes.get(at) {
            Some(b']') => return Ok(()),
            Some(b',') => at += 1,
            Some(b'{') => {
                let (values, next) = scan_object(bytes, at + 1, &keys)?;
                each(values);
                at = next;
            }
            _ => return Err(format!("expected an object at offset {at}")),
        }
    }
}

/// Reads one object body starting after its `{`; returns the wanted fields and the offset past the closing `}`.
fn scan_object<'a, const N: usize>(bytes: &'a [u8], from: usize, keys: &[&str; N]) -> Result<(Fields<'a, N>, usize), String> {
    let mut values = [const { None }; N];
    let mut at = from;
    loop {
        // Between fields only whitespace and a comma precede the next key or the closing brace.
        at = find_either(bytes, at, b'"', b'}').ok_or("unterminated object")?;
        if bytes[at] == b'}' {
            return Ok((values, at + 1));
        }
        let (key_end, key_escaped) = close_quote(bytes, at).ok_or("unterminated string")?;
        let key = &bytes[at + 1..key_end];
        at = key_end + 1;
        // Pretty-printed JSON writes `": "`; anything else takes the general whitespace path.
        if bytes[at..].starts_with(b": ") {
            at += 2;
        } else {
            at = skip_ws(bytes, at);
            if bytes.get(at) != Some(&b':') {
                return Err(format!("expected `:` at offset {at}"));
            }
            at = skip_ws(bytes, at + 1);
        }
        match bytes.get(at) {
            Some(b'"') => {
                let (value_end, value_escaped) = close_quote(bytes, at).ok_or("unterminated string")?;
                if !key_escaped && let Some(slot) = keys.iter().position(|k| k.as_bytes() == key) {
                    values[slot] = Some(decode(&bytes[at + 1..value_end], value_escaped)?);
                }
                at = value_end + 1;
            }
            Some(b'{' | b'[') => at = skip_nested(bytes, at)?,
            Some(_) => at = find_either(bytes, at, b',', b'}').ok_or("unterminated object")?,
            None => return Err("unexpected end of JSON".into()),
        }
    }
}

/// Index of the quote closing the string opened at `open`, and whether the string holds escapes.
#[inline(always)]
fn close_quote(bytes: &[u8], open: usize) -> Option<(usize, bool)> {
    let (mut at, mut escaped) = (open + 1, false);
    loop {
        at = find_either(bytes, at, b'"', b'\\')?;
        if bytes[at] == b'"' {
            return Some((at, escaped));
        }
        escaped = true;
        at += 2;
    }
}

/// Offset past the array or object that starts at `open`.
fn skip_nested(bytes: &[u8], open: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    let mut at = open;
    while at < bytes.len() {
        match bytes[at] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(at + 1);
                }
            }
            b'"' => {
                at = skip_string(bytes, at)?;
                continue;
            }
            _ => {}
        }
        at += 1;
    }
    Err("unterminated array or object".into())
}

fn skip_string(bytes: &[u8], open: usize) -> Result<usize, String> {
    close_quote(bytes, open).map(|(end, _)| end + 1).ok_or_else(|| "unterminated string".into())
}

/// Offset of the first byte after `at` that is not whitespace (a control character or space).
fn skip_ws(bytes: &[u8], mut at: usize) -> usize {
    while at + 8 <= bytes.len() {
        let non_ws = non_ws_bits(load(bytes, at));
        if non_ws != 0 {
            return at + (non_ws.trailing_zeros() / 8) as usize;
        }
        at += 8;
    }
    while matches!(bytes.get(at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        at += 1;
    }
    at
}

fn decode(raw: &[u8], escaped: bool) -> Result<Cow<'_, str>, String> {
    let text = core::str::from_utf8(raw).map_err(|e| format!("invalid UTF-8 in a string: {e}"))?;
    if !escaped {
        return Ok(Cow::Borrowed(text));
    }
    unescape(text)
}

fn unescape(raw: &str) -> Result<Cow<'_, str>, String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next().ok_or("dangling escape")? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => out.push(unicode_escape(&mut chars)?),
            other => return Err(format!("invalid escape `\\{other}`")),
        }
    }
    Ok(Cow::Owned(out))
}

fn hex4(chars: &mut core::str::Chars<'_>) -> Result<u32, String> {
    let mut v = 0;
    for _ in 0..4 {
        v = v * 16 + chars.next().and_then(|c| c.to_digit(16)).ok_or("invalid \\u escape")?;
    }
    Ok(v)
}

fn unicode_escape(chars: &mut core::str::Chars<'_>) -> Result<char, String> {
    let first = hex4(chars)?;
    let code = if (0xD800..0xDC00).contains(&first) {
        if chars.next() != Some('\\') || chars.next() != Some('u') {
            return Err("lone surrogate".into());
        }
        let low = hex4(chars)?;
        if !(0xDC00..0xE000).contains(&low) {
            return Err("lone surrogate".into());
        }
        0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00)
    } else {
        first
    };
    char::from_u32(code).ok_or_else(|| "invalid unicode escape".into())
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    fn scan(text: &str) -> Result<Vec<[Option<String>; 2]>, String> {
        let mut rows = Vec::new();
        scan_objects(text.as_bytes(), ["Key", "enUS"], |v| rows.push(v.map(|c| c.map(Cow::into_owned))))?;
        Ok(rows)
    }

    fn row(key: &str, name: &str) -> [Option<String>; 2] {
        [Some(key.into()), Some(name.into())]
    }

    #[test]
    fn reads_pretty_printed_objects_with_a_bom_and_crlf() {
        let text = "\u{feff}[\r\n  {\r\n    \"id\": 1,\r\n    \"Key\": \"a\",\r\n    \"enUS\": \"A name\",\r\n    \"deDE\": \"x\"\r\n  },\r\n  {\r\n    \"id\": 2, \"Key\": \"b\", \"enUS\": \"\"\r\n  }\r\n]\r\n";
        assert_eq!(scan(text).unwrap(), [row("a", "A name"), row("b", "")]);
    }

    #[test]
    fn absent_and_non_string_fields_read_none_and_nested_values_are_skipped() {
        let text = r#"[{"Key":"k","enUS":5},{"enUS":"only","extra":{"Key":"inner","a":[1,{"enUS":"deep"}],"s":"}]"}},{"Key":true,"Key":"late","n":null,"enUS":"z"},{}]"#;
        assert_eq!(
            scan(text).unwrap(),
            [[Some("k".into()), None], [None, Some("only".into())], [Some("late".into()), Some("z".into())], [None, None]]
        );
    }

    #[test]
    fn escapes_are_decoded_and_never_confuse_the_string_end() {
        let text = r#"[{"Key":"q\"uote","enUS":"a\\b \u00e9 \ud83d\ude00 \/ \n"},{"K\u0065y":"hidden","enUS":"x"}]"#;
        let rows = scan(text).unwrap();
        assert_eq!(rows[0], row("q\"uote", "a\\b é 😀 / \n"));
        assert_eq!(rows[1], [None, Some("x".into())], "an escaped key name is not matched");
    }

    #[test]
    fn empty_arrays_and_malformed_input_are_reported() {
        assert!(scan("[]").unwrap().is_empty());
        assert!(scan(" [ ] ").unwrap().is_empty());
        for bad in ["", "{}", "[1]", "[{\"Key\":\"a\"", "[{\"Key\":\"a\\", "[{\"Key\" \"a\"}]", "[{\"Key\":\"\\ud800\"}]", "[{\"a\":[1,2}]"] {
            assert!(scan(bad).is_err(), "{bad:?}");
        }
    }
}
