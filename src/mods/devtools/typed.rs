//! Commands typed in the chat line: `/heal`, `/gold 5000`, `/spawn_monsters hell bovine 10`, `/travel cow level`.
//!
//! A name may have several words. `key=value` gives any argument, whatever its place.

use serde_json::{Map, Value};

use super::link::{NO_COMMANDS, Session, link};
use super::tools::{Call, typed};
use crate::mods::Origin;
use crate::mods::clanker::extensions::Runner;

/// Lists the commands.
const LIST: &str = "devtools";

/// The value of one argument, or `None` when the words do not fit its type.
fn value(kind: &str, words: &str) -> Option<Value> {
    Some(match kind {
        "integer" => words.parse::<i64>().ok()?.into(),
        "number" => words.parse::<f64>().ok()?.into(),
        "boolean" => match words.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" | "1" => true.into(),
            "off" | "false" | "no" | "0" => false.into(),
            _ => return None,
        },
        "string" => words.into(),
        // The server takes more than one type here.
        _ => words.parse::<i64>().map_or_else(|_| words.into(), Value::from),
    })
}

fn usage(call: &Call) -> String {
    let required = call.tool.schema["required"].as_array().cloned().unwrap_or_default();
    let shown = call.order.iter().map(|o| if required.iter().any(|r| r == o.as_str()) { format!(" <{o}>") } else { format!(" [{o}]") });
    format!("/{}{}", call.tool.name, shown.collect::<String>())
}

fn arguments(call: &Call, rest: &str) -> Result<Value, String> {
    let fault = || format!("Usage: {}", usage(call));
    let kind = |key: &str| call.tool.schema["properties"][key]["type"].as_str().unwrap_or("");
    let mut out = Map::new();
    let mut words: Vec<&str> = Vec::new();
    for word in rest.split_whitespace() {
        match word.split_once('=') {
            Some((key, given)) if call.order.iter().any(|o| o == key) => drop(out.insert(key.into(), value(kind(key), given).ok_or_else(fault)?)),
            _ => words.push(word),
        }
    }
    let mut words = words.as_slice();
    for key in &call.order {
        if words.is_empty() {
            break;
        }
        if out.contains_key(key) {
            continue;
        }
        // A name ends where a number begins.
        let take = if kind(key) == "string" { 1 + words[1..].iter().take_while(|w| w.parse::<i64>().is_err()).count() } else { 1 };
        out.insert(key.clone(), value(kind(key), &words[..take].join(" ")).ok_or_else(fault)?);
        words = &words[take..];
    }
    let missing = call.tool.schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|r| !out.contains_key(r));
    if missing || !words.is_empty() { Err(fault()) } else { Ok(out.into()) }
}

/// A result in one line.
fn line(result: &Value) -> String {
    let plain = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let Some(fields) = result.as_object() else { return plain(result) };
    let shown: Vec<_> = fields.iter().filter(|f| !f.1.is_null()).map(|(k, v)| format!("{}: {}", k.replace('_', " "), plain(v))).collect();
    if shown.is_empty() { "done".into() } else { shown.join(", ") }
}

/// The result after the name of its command, unless it starts with the same word.
fn answered(name: &str, line: &str) -> String {
    if line.split(':').next() == Some(name) { line.into() } else { format!("{name}: {line}") }
}

/// The command of a chat line and its arguments; `None` when the line is none of `calls`.
fn find<'a>(calls: &'a [Call], text: &str) -> Option<(&'a Call, Result<Value, String>)> {
    let (word, rest) = text.trim().strip_prefix('/').map(|t| t.split_once(char::is_whitespace).unwrap_or((t, "")))?;
    let word = word.to_ascii_lowercase().replace('-', "_");
    let call = calls.iter().find(|c| c.tool.name == word)?;
    Some((call, arguments(call, rest)))
}

/// Takes a chat line that is a command of this game. Any other line is left to the game.
pub fn take(text: &str, game: Session<'static>) -> bool {
    if !link().enabled() {
        return false;
    }
    let asked = Origin { game: crate::mods::private_game(), session: game.number() };
    let calls = typed(&game.specs(), game, asked);
    if text.trim().strip_prefix('/').is_some_and(|t| t.eq_ignore_ascii_case(LIST)) {
        let all: Vec<_> = calls.iter().map(usage).collect();
        game.notice(!all.is_empty(), if all.is_empty() { NO_COMMANDS.into() } else { all.join("  ") });
        return true;
    }
    let Some((call, arguments)) = find(&calls, text) else { return false };
    let (name, run) = (call.tool.name.clone(), call.tool.run.clone());
    match (arguments, run) {
        (Err(e), _) => game.notice(false, e),
        (Ok(arguments), Runner::Native(run)) => {
            // The answer comes over the network, so the window does not wait for it.
            let _ = std::thread::Builder::new().name("devtools command".into()).spawn(move || match run(&arguments, asked) {
                Ok(result) => game.notice(true, answered(&name, &line(&result))),
                Err(e) => game.notice(false, format!("{name}: {e}")),
            });
        }
        (Ok(_), Runner::Hook(_)) => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat_lines_become_commands() {
        let calls = typed(&super::super::tools::tests::listed(), link().session(), Origin::default());
        let found = |text: &str| find(&calls, text).map(|(c, a)| (c.tool.name.clone(), a));
        let ok = |name: &str, arguments: Value| Some((name.to_string(), Ok(arguments)));
        assert_eq!(found("/heal"), ok("heal", json!({})));
        assert_eq!(found("/GOD on"), ok("god", json!({ "on": true })));
        assert_eq!(found("/god"), ok("god", json!({})));
        assert_eq!(found("/gold 5000"), ok("gold", json!({ "amount": 5000 })));
        assert_eq!(found("/spawn-monsters hell bovine 10 4"), ok("spawn_monsters", json!({ "monster": "hell bovine", "count": 10, "distance": 4 })));
        assert_eq!(found("/spawn_monsters corpses=yes fallen"), ok("spawn_monsters", json!({ "monster": "fallen", "corpses": true })));
        assert_eq!(found("/travel the secret cow level"), ok("travel", json!({ "area": "the secret cow level" })));
        for wrong in ["/travel", "/gold much", "/heal now", "/spawn_monsters fallen 1 2 on 5"] {
            assert!(found(wrong).unwrap().1.unwrap_err().starts_with("Usage: /"), "{wrong}");
        }
        assert_eq!(usage(find(&calls, "/spawn_monsters").unwrap().0), "/spawn_monsters <monster> [count] [distance] [corpses]");
        // Everything else belongs to the game. `/players` has its own command in the chat line.
        for other in ["hello", "/w friend hi", "/players 8", "heal", "/"] {
            assert_eq!(found(other), None, "{other}");
        }
    }

    #[test]
    fn results_are_one_line() {
        assert_eq!(line(&json!({ "gold": 5, "problem": null, "hero_name": "A" })), "gold: 5, hero name: A");
        assert_eq!(line(&json!({})), "done");
        assert_eq!(answered("gold", "gold: 5"), "gold: 5");
        assert_eq!(answered("killall", "killed: 3"), "killall: killed: 3");
    }
}
