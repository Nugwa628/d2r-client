//! Commands for test drivers: one JSON object `{"id", "op", ...}` per line on the client's standard input.
//!
//! Each is answered with one line `devtools: {"id", "op", "ok", ...}` on the standard output. This is how a script that
//! started the client runs commands in its game; it needs the test drivers and `D2R_DEVTOOLS_STDIN=1`.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

use super::link::{Reply, link};

/// The answer to one line. The operation `ready` tells whether commands can run.
fn answer(text: &str, run: impl FnOnce(&str, &Value) -> Reply) -> Value {
    let mut body = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(body)) => body,
        _ => return json!({ "ok": false, "error": "a command is a JSON object" }),
    };
    let id = body.remove("id").unwrap_or_default();
    let op = match body.remove("op") {
        Some(Value::String(op)) => op,
        _ => return json!({ "id": id, "ok": false, "error": "a command needs 'op'" }),
    };
    let mut out = match run(&op, &body.into()) {
        Ok(Value::Object(fields)) => fields,
        Ok(other) => [("result".to_string(), other)].into_iter().collect(),
        Err(e) => return json!({ "id": id, "op": op, "ok": false, "error": e }),
    };
    out.extend([("id".into(), id), ("op".into(), op.into()), ("ok".into(), true.into())]);
    out.into()
}

pub fn start() {
    if !std::env::var("D2R_DEVTOOLS_STDIN").is_ok_and(|v| v == "1") {
        return;
    }
    let _ = std::thread::Builder::new().name("devtools input".into()).spawn(|| {
        for text in std::io::stdin().lock().lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()) {
            let answer = answer(&text, |op, arguments| match op {
                "ready" => Ok(json!({ "commands": link().session().specs().iter().map(|s| s.op.clone()).collect::<Vec<_>>() })),
                _ => link().session().run(op, arguments),
            });
            let mut out = std::io::stdout().lock();
            if writeln!(out, "devtools: {answer}").and_then(|()| out.flush()).is_err() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_answered_with_its_id() {
        let run = |op: &str, v: &Value| if op == "warp" { Ok(json!({ "level": v["level"] })) } else { Err("no".to_string()) };
        assert_eq!(answer(r#"{"id":"a","op":"warp","level":3}"#, run), json!({ "id": "a", "op": "warp", "ok": true, "level": 3 }));
        assert_eq!(answer(r#"{"id":2,"op":"fly"}"#, run), json!({ "id": 2, "op": "fly", "ok": false, "error": "no" }));
        assert_eq!(answer(r#"{"id":2}"#, run)["ok"], false);
        assert_eq!(answer("x", run)["ok"], false);
    }
}
