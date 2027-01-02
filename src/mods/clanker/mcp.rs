//! The tools of all mods as an MCP server on the loopback interface (Streamable HTTP, one JSON reply per request).
//!
//! Every request needs the bearer token. Requests that carry an `Origin` are refused, so no web page can use the
//! server, and only loopback `Host` names are answered.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::chat::chat;
use super::extensions::{Extensions, extensions};
use crate::mods::Origin;

pub const SERVER_NAME: &str = "d2r";
const VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const BODY_LIMIT: usize = 1 << 20;
const CONNECTION_LIMIT: usize = 16;

/// The tokens of the programs that run now, each with the game of the message it is answering.
static PASSES: Mutex<Vec<(String, Option<Origin>)>> = Mutex::new(Vec::new());

fn passes() -> MutexGuard<'static, Vec<(String, Option<Origin>)>> {
    PASSES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Opens the local server to one program for as long as this exists.
pub(super) struct Pass(String);

impl Pass {
    pub fn new() -> Self {
        let token = random_token();
        passes().push((token.clone(), None));
        Self(token)
    }

    pub fn token(&self) -> &str {
        &self.0
    }

    /// The program may use tools, for this game, as long as the result exists.
    pub fn asked(&self, game: Origin) -> Asked {
        set_game(&self.0, Some(game));
        Asked(self.0.clone())
    }
}

fn set_game(token: &str, game: Option<Origin>) {
    passes().iter_mut().filter(|p| p.0 == token).for_each(|p| p.1 = game);
}

/// The message that a program is answering.
pub(super) struct Asked(String);

impl Drop for Asked {
    fn drop(&mut self) {
        set_game(&self.0, None);
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        passes().retain(|p| p.0 != self.0);
    }
}

/// Whose token opens a server.
#[derive(Clone)]
enum Guests {
    One(String),
    /// Every holder of a [`Pass`].
    Passes,
}

impl Guests {
    /// The game for which the holder of the token may use tools, if it is a guest. A program outside the game asks for
    /// the one that runs `now`.
    fn game(&self, token: &str, now: Origin) -> Option<Option<Origin>> {
        match self {
            Self::One(t) => same(token.as_bytes(), t.as_bytes()).then_some(Some(now)),
            Self::Passes => passes().iter().find(|p| same(token.as_bytes(), p.0.as_bytes())).map(|p| p.1),
        }
    }

    /// The game for a request that began to arrive when that was `began`. Its program may have got the next message
    /// since, for which it did not send this.
    fn still(&self, token: &str, began: Option<Origin>) -> Option<Origin> {
        match self {
            Self::One(_) => began,
            Self::Passes => self.game(token, Origin::default()).flatten().filter(|game| Some(*game) == began),
        }
    }
}

/// A token from the operating system's random hash keys, which hold 128 random bits.
pub(super) fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let keys = std::collections::hash_map::RandomState::new();
    (0..4u8)
        .map(|i| {
            let mut h = keys.build_hasher();
            h.write_u8(i);
            format!("{:016x}", h.finish())
        })
        .collect()
}

/// Returns the address.
fn listen(port: u16, guests: Guests, tools: &'static Extensions) -> std::io::Result<String> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
    let address = format!("http://127.0.0.1:{}/mcp", listener.local_addr()?.port());
    std::thread::Builder::new().name("clanker mcp".into()).spawn(move || {
        static OPEN: AtomicUsize = AtomicUsize::new(0);
        for stream in listener.incoming().flatten() {
            if OPEN.load(Ordering::Relaxed) >= CONNECTION_LIMIT {
                continue;
            }
            OPEN.fetch_add(1, Ordering::Relaxed);
            let guests = guests.clone();
            let served = std::thread::Builder::new().name("clanker mcp client".into()).spawn(move || {
                let _ = serve(&stream, &guests, tools);
                OPEN.fetch_sub(1, Ordering::Relaxed);
            });
            if served.is_err() {
                OPEN.fetch_sub(1, Ordering::Relaxed);
            }
        }
    })?;
    Ok(address)
}

/// The address of the server Clanker uses, on a free port. Each of its programs needs a [`Pass`].
pub(super) fn local() -> Result<String, String> {
    static LOCAL: OnceLock<Result<String, String>> = OnceLock::new();
    LOCAL.get_or_init(|| listen(0, Guests::Passes, extensions()).map_err(|e| format!("the tool server cannot start: {e}"))).clone()
}

/// The server for programs outside the game. Its token stays the same, so that a program is connected only once.
pub fn external(port: u16) -> Result<String, String> {
    static EXTERNAL: OnceLock<Result<String, String>> = OnceLock::new();
    let start = || {
        let path = super::settings::directory().ok_or("no settings directory")?.join("mcp-token.txt");
        let token = match std::fs::read_to_string(&path) {
            Ok(t) if t.trim().len() >= 32 => t.trim().to_string(),
            _ => {
                let token = random_token();
                crate::mods::files::write_file(&path, token.as_bytes())?;
                token
            }
        };
        listen(port, Guests::One(token), extensions()).map_err(|e| format!("port {port}: {e}"))
    };
    EXTERNAL.get_or_init(start).clone()
}

struct Request {
    method: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0 == name).map(|h| h.1.as_str())
    }

    fn token(&self) -> &str {
        self.header("authorization").and_then(|a| a.strip_prefix("Bearer ")).unwrap_or("")
    }
}

/// Returns the next request with what `began` says once its header is here. The body can take much longer.
fn read_request<T>(reader: &mut impl BufRead, began: impl FnOnce(&Request) -> T) -> std::io::Result<Option<(Request, T)>> {
    let bad = |text: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, text.to_string());
    let mut head = reader.take(16 * 1024);
    let mut line = String::new();
    if head.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let method = line.split(' ').next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if head.read_line(&mut line)? == 0 {
            return Err(bad("the header ends early"));
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').ok_or_else(|| bad("a header without a colon"))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    let mut request = Request { method, headers, body: Vec::new() };
    let began = began(&request);
    let reader = head.into_inner();
    if request.header("transfer-encoding").is_some_and(|e| e.eq_ignore_ascii_case("chunked")) {
        loop {
            let mut size = String::new();
            reader.take(64).read_line(&mut size)?;
            let size = usize::from_str_radix(size.trim().split(';').next().unwrap_or(""), 16).map_err(|_| bad("a bad chunk"))?;
            if request.body.len().saturating_add(size) > BODY_LIMIT {
                return Err(bad("the body is too large"));
            }
            let start = request.body.len();
            request.body.resize(start + size, 0);
            reader.read_exact(&mut request.body[start..])?;
            reader.read_exact(&mut [0; 2])?;
            if size == 0 {
                break;
            }
        }
    } else if let Some(length) = request.header("content-length") {
        let length = length.parse().ok().filter(|l| *l <= BODY_LIMIT).ok_or_else(|| bad("the body is too large"))?;
        request.body.resize(length, 0);
        reader.read_exact(&mut request.body)?;
    }
    Ok(Some((request, began)))
}

fn serve(stream: &TcpStream, guests: &Guests, tools: &Extensions) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(300)))?;
    stream.set_write_timeout(Some(Duration::from_secs(20)))?;
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(stream);
    while let Some((request, began)) = read_request(&mut reader, |r| guests.game(r.token(), Origin::now()))? {
        let (status, body) = answer(&request, began, guests, tools);
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut out = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n", body.len());
        if !body.is_empty() {
            out += "Content-Type: application/json\r\n";
        }
        out += "\r\n";
        out += &body;
        (&mut &*stream).write_all(out.as_bytes())?;
        if request.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) {
            break;
        }
    }
    Ok(())
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// `began` is what [`Guests::game`] said when the request began to arrive.
fn answer(request: &Request, began: Option<Option<Origin>>, guests: &Guests, tools: &Extensions) -> (&'static str, Option<Value>) {
    let host = request.header("host").unwrap_or("").rsplit_once(':').map_or("", |h| h.0);
    if request.header("origin").is_some() || !matches!(host, "127.0.0.1" | "localhost") {
        return ("403 Forbidden", None);
    }
    let (Some(began), Some(_)) = (began, guests.game(request.token(), Origin::default())) else {
        return ("401 Unauthorized", None);
    };
    if request.method != "POST" {
        return ("405 Method Not Allowed", None);
    }
    let Ok(message) = serde_json::from_slice::<Value>(&request.body) else {
        return ("400 Bad Request", Some(failure(&Value::Null, -32700, "not JSON")));
    };
    match message.get("id") {
        Some(id) if message.get("method").is_some() => {
            let game = guests.still(request.token(), began);
            ("200 OK", Some(reply(tools, &message, id, chat().enabled(), game)))
        }
        _ => ("202 Accepted", None),
    }
}

fn failure(id: &Value, code: i32, text: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": text } })
}

/// One JSON-RPC request. Tools run only while the mod is `on`, and for the `game` in which they were asked for.
fn reply(tools: &Extensions, message: &Value, id: &Value, on: bool, game: Option<Origin>) -> Value {
    let params = message.get("params").unwrap_or(&Value::Null);
    let result = match message["method"].as_str().unwrap_or("") {
        "initialize" => {
            let wanted = params["protocolVersion"].as_str().unwrap_or("");
            let version = VERSIONS.iter().find(|v| **v == wanted).unwrap_or(&VERSIONS[1]);
            json!({ "protocolVersion": version, "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER_NAME, "version": super::VERSION }, "instructions": super::ai::instructions(None) })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools.tools().into_iter().map(|t| json!({
            "name": t.name, "description": t.tool.description, "inputSchema": t.tool.schema, "annotations": { "readOnlyHint": !t.tool.writes, "openWorldHint": false },
        })).collect::<Vec<_>>() }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            if !tools.tools().iter().any(|t| t.name == name) {
                return failure(id, -32602, "no such tool");
            }
            let empty = json!({});
            let arguments = params.get("arguments").filter(|a| a.is_object()).unwrap_or(&empty);
            let called = match game {
                _ if !on => Err("the Clanker mod is switched off".into()),
                Some(game) => tools.call(d2_mod::global_hooks(), name, arguments, game, crate::mods::private_game()),
                None => Err("the message this was asked for has been answered".into()),
            };
            let (text, error) = match called {
                Ok(v) => (v.to_string(), false),
                Err(e) => (e, true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": error })
        }
        _ => return failure(id, -32601, "no such method"),
    };
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::extensions::{Extension, Runner, Tool};
    use std::sync::Arc;

    fn post(address: &str, extra: &str, body: &str) -> (String, String) {
        let address = address.trim_start_matches("http://").trim_end_matches("/mcp");
        let mut stream = TcpStream::connect(address).unwrap();
        write!(stream, "POST /mcp HTTP/1.1\r\nHost: {address}\r\n{extra}Connection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        (head.lines().next().unwrap().to_string(), body.to_string())
    }

    fn at(game: u64) -> Origin {
        Origin { game, session: 0 }
    }

    fn tools() -> &'static Extensions {
        let tools = Box::leak(Box::<Extensions>::default());
        let tool = |name: &str, run: fn(&Value, Origin) -> Result<Value, String>| Tool {
            name: name.into(), description: "Counts.".into(), schema: json!({ "type": "object", "properties": {} }), writes: true, online: true, run: Runner::Native(Arc::new(run)),
        };
        tools.register("test-mod", Extension { tools: vec![tool("count", |_, _| Err("nothing to count".into())), tool("sum", |_, game| Ok(json!({ "sum": 3, "game": game.game })))], ..Default::default() });
        tools
    }

    #[test]
    fn only_the_token_opens_the_server_and_web_pages_stay_out() {
        let secret = random_token();
        let endpoint = listen(0, Guests::One(secret.clone()), tools()).unwrap();
        let list = r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#;
        let token = format!("Authorization: Bearer {secret}\r\n");
        assert!(post(&endpoint, "", list).0.contains("401"));
        assert!(post(&endpoint, "Authorization: Bearer no\r\n", list).0.contains("401"));
        assert!(post(&endpoint, &format!("{token}Origin: http://example.org\r\n"), list).0.contains("403"));
        let (status, body) = post(&endpoint, &token, list);
        assert!(status.contains("200"), "{status}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["id"], 7);
        assert_eq!(body["result"]["tools"][0]["name"], "test_mod_count");
        assert_eq!(body["result"]["tools"][0]["annotations"]["readOnlyHint"], false);
        assert!(post(&endpoint, &token, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).0.contains("202"));
    }

    #[test]
    fn a_program_that_has_ended_reaches_no_tool() {
        let endpoint = listen(0, Guests::Passes, tools()).unwrap();
        let (old, new) = (Pass::new(), Pass::new());
        let header = |p: &Pass| format!("Authorization: Bearer {}\r\n", p.token());
        let (old_header, ping) = (header(&old), r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#);
        assert!(post(&endpoint, &old_header, ping).0.contains("200"));
        drop(old);
        assert!(post(&endpoint, &old_header, ping).0.contains("401"));
        assert!(post(&endpoint, &header(&new), ping).0.contains("200"));
        assert!(post(&endpoint, "", ping).0.contains("401"));
    }

    #[test]
    fn a_program_uses_tools_for_the_game_of_its_message() {
        let pass = Pass::new();
        let call = || {
            let game = Guests::Passes.game(pass.token(), at(9)).expect("it is a guest");
            reply(tools(), &json!({ "method": "tools/call", "params": { "name": "test_mod_sum" } }), &json!(1), true, game)["result"]["content"][0]["text"].as_str().unwrap().to_string()
        };
        assert!(call().contains("has been answered"));
        let asked = pass.asked(at(5));
        assert_eq!(call(), r#"{"game":5,"sum":3}"#, "whatever runs now");
        drop(asked);
        assert!(call().contains("has been answered"));
        assert_eq!(Guests::One("own".into()).game("own", at(9)), Some(Some(at(9))));
    }

    /// One program answers all messages. A request that it sent for the first one arrives in full only when the hero
    /// plays the next game.
    #[test]
    fn a_late_request_does_not_act_for_the_next_message() {
        struct Late<F: FnMut()>(&'static [u8], F);
        impl<F: FnMut()> std::io::Read for Late<F> {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                (self.1)();
                self.0.read(out)
            }
        }
        const BODY: &[u8] = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"test_mod_sum"}}"#;
        let _one = crate::mods::hotkeys::INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
        chat().set_enabled(true);
        // The message that the program answers, before and after the header has arrived.
        let text = |before: Option<Origin>, after: Option<Origin>| {
            let pass = Pass::new();
            set_game(pass.token(), before);
            let head = format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:1\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n", pass.token(), BODY.len());
            let next = Late(BODY, || set_game(pass.token(), after));
            let mut reader = BufReader::new(std::io::Read::chain(head.as_bytes(), next));
            let (request, began) = read_request(&mut reader, |r| Guests::Passes.game(r.token(), at(0))).unwrap().unwrap();
            answer(&request, began, &Guests::Passes, tools()).1.unwrap()["result"]["content"][0]["text"].as_str().unwrap().to_string()
        };
        let texts = [text(Some(at(5)), Some(at(5))), text(Some(at(5)), Some(at(6))), text(Some(at(5)), None), text(None, Some(at(6))), text(Some(at(5)), Some(Origin { game: 5, session: 1 }))];
        chat().set_enabled(false);
        assert_eq!(texts[0], r#"{"game":5,"sum":3}"#);
        assert!(texts[1..].iter().all(|t| t.contains("has been answered")), "{texts:?}");
        assert_eq!(Guests::One("own".into()).still("own", Some(at(5))), Some(at(5)), "the game in which it was sent");
    }

    /// A program outside the game sends its header while no game runs, and the rest when a game with others has begun.
    /// That game offers the same tools. The test runs in a process of its own, because the connection, the tools and the
    /// commands belong to the whole process.
    #[test]
    fn a_request_from_between_two_games_reaches_neither() {
        use crate::mods::devtools::{MOD_ID, link::link};
        use crate::play::mod_net::{ModNetSessionGuard, global_sender};
        const ALONE: &str = "D2R_TEST_BETWEEN_GAMES";
        if std::env::var_os(ALONE).is_none() {
            let ran = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "mods::clanker::mcp::tests::a_request_from_between_two_games_reaches_neither", "--nocapture"])
                .env(ALONE, "1").output().unwrap();
            let text = format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
            assert!(ran.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        struct Late<F: FnMut()>(Vec<u8>, usize, F);
        impl<F: FnMut()> std::io::Read for Late<F> {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                (self.2)();
                let n = (&self.0[self.1..]).read(out)?;
                self.1 += n;
                Ok(n)
            }
        }
        // The same steps as in `serve`. `meanwhile` happens between the header and the body.
        let ask = |tool: &str, meanwhile: &mut dyn FnMut()| {
            let guests = Guests::One("own".into());
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": format!("devtools_{tool}") } }).to_string();
            let head = format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:1\r\nAuthorization: Bearer own\r\nContent-Length: {}\r\n\r\n", body.len());
            let mut reader = BufReader::new(std::io::Read::chain(head.as_bytes(), Late(body.into_bytes(), 0, meanwhile)));
            let (request, began) = read_request(&mut reader, |r| guests.game(r.token(), Origin::now())).unwrap().unwrap();
            answer(&request, began, &guests, extensions()).1.unwrap()["result"].clone()
        };
        // A connection to a game with others, whose server lists its commands.
        let begin = || {
            let mut channels = d2_mod::ModChannelMap::new();
            channels.insert_exact(7, MOD_ID.to_string()).unwrap();
            let game = ModNetSessionGuard::activate(channels);
            let list = json!({ "ok": true, "commands": [{ "op": "player" }, { "op": "monster" }] });
            link().receive(&[&[0; 4][..], list.to_string().as_bytes()].concat()).unwrap();
            game
        };
        chat().set_enabled(true);
        link().set_enabled(true);
        assert_eq!(crate::mods::private_game(), crate::mods::NO_GAME);
        // The first game of the client, and one after another game.
        for _ in 0..2 {
            for tool in ["player", "monster"] {
                let mut game = None;
                let late = ask(tool, &mut || {
                    game.get_or_insert_with(&begin);
                });
                assert!(late["isError"] == true && late["content"][0]["text"].as_str().unwrap().contains("has ended"), "{late}");
                assert!(global_sender().is_attached() && global_sender().drain_outbound().is_empty(), "nothing is sent to the new game");
                // The same request of this game runs, also when its body is late.
                let answered = std::thread::scope(|scope| {
                    let asked = scope.spawn(|| ask(tool, &mut || ()));
                    let until = std::time::Instant::now() + Duration::from_secs(8);
                    let sent = loop {
                        if let Some(m) = global_sender().drain_outbound().pop() {
                            break m.payload;
                        }
                        assert!(std::time::Instant::now() < until, "it is sent");
                        std::thread::yield_now();
                    };
                    link().receive(&[&sent[..4], b"{\"ok\":true,\"level\":3}"].concat()).unwrap();
                    asked.join().unwrap()
                });
                assert!(answered["isError"] == false && answered["content"][0]["text"] == r#"{"level":3}"#, "{answered}");
                drop(game);
                assert!(!global_sender().is_attached());
            }
        }
    }

    #[test]
    fn a_failing_tool_is_a_result_the_clanker_can_read() {
        let call = |name: &str, on| {
            let called = reply(tools(), &json!({ "method": "tools/call", "params": { "name": name } }), &json!(1), on, Some(at(0)))["result"].clone();
            (called["content"][0]["text"].as_str().unwrap().to_string(), called["isError"].as_bool().unwrap())
        };
        assert_eq!(call("test_mod_count", true), ("nothing to count".into(), true));
        assert_eq!(call("test_mod_sum", true), (r#"{"game":0,"sum":3}"#.into(), false));
        assert_eq!(call("test_mod_sum", false), ("the Clanker mod is switched off".into(), true));
        assert_eq!(reply(tools(), &json!({ "method": "tools/call", "params": { "name": "format_disk" } }), &json!(1), true, Some(at(0)))["error"]["code"], -32602);
        let hello = reply(tools(), &json!({ "method": "initialize", "params": { "protocolVersion": "1999-01-01" } }), &json!(1), true, None);
        assert_eq!(hello["result"]["protocolVersion"], VERSIONS[1]);
    }

    #[test]
    fn chunked_bodies_are_read() {
        let raw = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n";
        assert_eq!(read_request(&mut &raw[..], |_| ()).unwrap().unwrap().0.body, b"abcde");
        let large = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n", BODY_LIMIT + 1);
        assert!(read_request(&mut large.as_bytes(), |_| ()).is_err());
    }
}
