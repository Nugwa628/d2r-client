//! d2r-realm: the Rust realm client driver.
//!
//! ```text
//! d2r-realm probe  [--server HOST] [--report FILE] [--no-game]
//! d2r-realm launch (default: the client window's sign-in, character select and lobby)
//! d2r-realm launch --d2r [--shared-stash] [--tcpip]   (3.4 offline TCP/IP with existing v105 copies in d2r-saves)
//! d2r-realm launch --rust-gateway [--d2r [--realm-terror-zones] [--shared-stash]] --server HOST [--in-window] [--check] [--dry-run]
//! d2r-realm launch --tcpip   (the window's TCP/IP game: local characters, the packaged d2-server.exe, no realm)
//! d2r-realm launch [--server HOST] [--id ACCOUNT --charslot N]   (automation reads D2R_REALM_PASSWORD)
//!                  [--create NAME | --join NAME] [--new-profile] [--console] [--quiet]
//!                  [--check] [--help]
//!                  [--client PATH] [--dry-run (stops before the game)]
//! d2r-realm chat   [--server HOST] --id ACCOUNT [--channel NAME]
//! d2r-realm chars  [--server HOST] --id ACCOUNT [--out FILE]   (chars.rs; password from D2R_REALM_PASSWORD)
//! d2r-realm classic [--server HOST:PORT] [--file PATH ...] [--key KEY ...]   (classic.rs)
//! d2r-realm checkrevision --archive NAME --formula TEXT --file PATH [--file PATH ...]
//! d2r-realm versioncheck --server HOST   (SID_AUTH_INFO and SID_AUTH_CHECK only; no logon, account or CD key)
//! d2r-realm gaps   [--realmd HOST] [--pvpgn HOST:PORT] [--no-realmd] [--no-pvpgn] [--report FILE]   (gaps.rs)
//! d2r-realm ephemeral-cert --cert PATH --key PATH [--name HOST]   (tls_cert.rs)
//! ```
//!
//! `probe` runs every BNCS, MCP and BNFTP case against a realm with a fresh disposable
//! account, enters and leaves one game on D2GS so the game slot is free again, and prints
//! one line per case plus the message ids seen. `launch` (launch.rs) is the package launcher
//! behind Play.cmd and replaces the former C# launcher. `chat` is a console chat client.
//! No password is ever printed or logged.

mod chars; // The live MCP character list (frontend-stage --characters)
mod classic;
use d2_tables::classic114; // Shared classic itemstatcost.txt discovery (D2R_CLASSIC_ITEMSTATCOST)
mod console;
mod gaps; // The BNCS/MCP matrix gaps, realmd and PvPGN in one launch
mod launch;
mod runlog;
mod sha256;
mod tls_cert;

use std::collections::BTreeSet;
use std::io::{self, BufRead};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use d2_bnet::bncs_client as bc;
use d2_bnet::bncs_server as bs;
use d2_bnet::mcp_client as mc;
use d2_bnet::mcp_server as ms;
use d2_bnet::session::{
    random_u32, BncsSession, Character, Config, Direction, GameTicket, McpSession, NewGame, Protocol, RealmError,
    RealmResult, TraceEntry,
};
use d2_bnet::statstring;
use d2_gs::d2gs;

const DEFAULT_SERVER: &str = "localhost";
const PASSWORD_ENV: &str = "D2R_REALM_PASSWORD";
const GAME_PASSWORD_ENV: &str = "D2R_REALM_GAME_PASSWORD";
/// The launcher's secrets, which no started client inherits.
const LAUNCHER_ENV: [&str; 2] = [PASSWORD_ENV, GAME_PASSWORD_ENV];
const LIST_CAPACITY: u32 = 16;
const CLASSES: [&str; 8] = ["Amazon", "Sorceress", "Necromancer", "Paladin", "Barbarian", "Druid", "Assassin", "Warlock"];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("probe") => probe(&args[1..]),
        Some("launch") => return ExitCode::from(launch::run(&args[1..])),
        Some("chat") => chat(&args[1..]),
        Some("chars") => chars::run(&args[1..]),
        Some("checkrevision") => checkrevision(&args[1..]),
        Some("versioncheck") => versioncheck(&args[1..]),
        Some("classic") => classic::run(&args[1..]),
        Some("gaps") => gaps::run(&args[1..]),
        Some("ephemeral-cert") => tls_cert::run(&args[1..]),
        _ => {
            eprintln!("usage: d2r-realm probe|launch|chat|chars|checkrevision|versioncheck|classic|gaps|ephemeral-cert [options]   (see the source header for the options)");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("d2r-realm: {message}");
            ExitCode::from(1)
        }
    }
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Removes the launcher's variables ([`LAUNCHER_ENV`]) from a started client's environment.
fn without_launcher_env(command: &mut std::process::Command) -> &mut std::process::Command {
    for name in LAUNCHER_ENV {
        command.env_remove(name);
    }
    command
}

/// Letters from the session's random source; `upper` mixes in capitals.
fn random_letters(count: usize, upper: bool) -> String {
    (0..count)
        .map(|_| {
            let r = random_u32();
            let c = (b'a' + (r % 26) as u8) as char;
            if upper && r & 0x100 != 0 { c.to_ascii_uppercase() } else { c }
        })
        .collect()
}

struct Args<'a> {
    rest: std::slice::Iter<'a, String>,
}

impl<'a> Args<'a> {
    fn value(&mut self, option: &str) -> Result<&'a str, String> {
        self.rest.next().map(String::as_str).ok_or_else(|| format!("{option} needs a value"))
    }
}

fn text(value: &str, label: &str, min: usize, max: usize) -> Result<(), String> {
    if value.len() < min || value.len() > max || !value.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err(format!("{label} must use {min}-{max} printable ASCII characters"));
    }
    Ok(())
}

fn err(e: RealmError) -> String {
    describe(&e)
}

/// Session logs and probe reports keep statuses, never the peer's free-form
/// refusal text, protocol payloads or addresses embedded in I/O errors.
fn session_error(e: RealmError) -> String {
    match e {
        RealmError::Refused { step: "version check", code, .. } => version_check_text(code, None),
        RealmError::Refused { step, code, .. } => format!("{step} refused ({code:#x})"),
        RealmError::Protocol(m) if unsupported_check(&m) => {
            "Unsupported version check. Use a realm with the Lord of Destruction 1.14d check.".into()
        }
        RealmError::Protocol(_) => "Unexpected realm protocol response".into(),
        RealmError::Io(e) => format!("I/O error: {}", e.kind()),
        other => other.to_string(),
    }
}

/// A realm error in the user's words: a refused version check names the version or the CD key.
fn describe(e: &RealmError) -> String {
    match e {
        RealmError::Refused { step: "version check", code, info } => version_check_text(*code, info.as_deref()),
        RealmError::Refused { step, code, .. } => format!("{step} refused ({code:#x})"),
        RealmError::Protocol(m) if unsupported_check(m) => unsupported_check_text(m),
        other => other.to_string(),
    }
}

/// d2-bnet's refusal to answer a version check it does not know (another archive or equation, lockdown, an unknown
/// challenge): only PvPGN's default Lord of Destruction 1.14 check is answered, with no game files.
fn unsupported_check(m: &str) -> bool {
    ["the realm asks for the classic version check", "the realm asks for the lockdown check", "the version challenge for"].iter().any(|p| m.starts_with(p))
}

fn unsupported_check_text(m: &str) -> String {
    format!("This realm's version check is not supported: the client answers only the Diablo II: Lord of Destruction 1.14d check of PvPGN realms. Details: {m}")
}

/// A refused SID_AUTH_CHECK (BNETDocs result codes: 0x100-0x102 and 0x0NN the version, 0x200-0x203 the classic CD
/// key, 0x210-0x213 the expansion key); the same texts as the client's `realm_ui::worker::version_check_text`.
fn version_check_text(code: u32, info: Option<&str>) -> String {
    let info = info.map(str::trim).filter(|i| !i.is_empty());
    let text = match code {
        0x100 => "The realm asks for a newer game version than Diablo II 1.14d.".to_string(),
        0x102 => "The realm asks for an older game version than Diablo II 1.14d.".to_string(),
        0x200..=0x2ff => {
            let key = if code & 0x10 != 0 { "expansion CD key" } else { "classic CD key" };
            let why = match code & 0xf {
                0 => "a valid",
                1 => "an unused",
                2 => "an unbanned",
                3 => "a matching",
                _ => "a",
            };
            format!("The realm asks for {why} {key}. This client does not send CD keys.")
        }
        _ => "The realm did not accept this client's Diablo II 1.14d version answer.".to_string(),
    };
    match info {
        Some(i) => format!("{text} (code 0x{code:03x}: {i})"),
        None => format!("{text} (code 0x{code:03x})"),
    }
}

// ---------------------------------------------------------------------------------------
// versioncheck

/// Connects, answers SID_AUTH_INFO with SID_AUTH_CHECK exactly as the client does (no game files, no CD keys) and
/// closes: no logon, no account, nothing else is sent. Prints the realm's challenge and the result.
fn versioncheck(args: &[String]) -> Result<u8, String> {
    let mut server = None;
    let mut it = Args { rest: args.iter() };
    while let Some(arg) = it.rest.next() {
        match arg.as_str() {
            "--server" => server = Some(it.value(arg)?),
            _ => return Err("unknown versioncheck option. Use --server HOST.".into()),
        }
    }
    let server = server.ok_or("versioncheck needs --server HOST")?;
    let config = Config::resolve(server).map_err(err)?;
    println!("server {server} ({})", config.server);
    match BncsSession::connect(config) {
        Ok(bncs) => {
            let i = bncs.server_info();
            println!("logon type {} archive {} (filetime {:#018x})", i.logon_type, i.mpq_filename, i.mpq_filetime);
            let ids: Vec<String> = bncs.trace().iter().map(|t| format!("{}{:#04x}", if t.direction == Direction::Sent { ">" } else { "<" }, t.id)).collect();
            println!("frames {}", ids.join(" "));
            println!("SID_AUTH_CHECK result 0x000: passed");
            Ok(0)
        }
        Err(e) => {
            println!("version check failed: {}", describe(&e));
            Ok(1)
        }
    }
}

// ---------------------------------------------------------------------------------------
// probe

struct Probe {
    lines: Vec<String>,
    failed: usize,
}

impl Probe {
    fn record(&mut self, line: String) {
        self.publish(runlog::redacted(&line).to_owned());
    }

    // Keep diagnostic labels (including "password change") separate from response data.
    // Print and persist exactly the same line.
    fn publish(&mut self, line: String) {
        println!("{line}");
        self.lines.push(line);
    }

    /// Runs one case; `Ok` prints its summary, `Err` counts as a failure.
    fn case<T>(&mut self, name: &str, run: impl FnOnce() -> RealmResult<T>, describe: impl FnOnce(&T) -> String) -> Option<T> {
        match run() {
            Ok(value) => {
                let detail = describe(&value);
                self.publish(format!("ok   {name}: {}", runlog::redacted(&detail)));
                Some(value)
            }
            Err(e) => {
                self.failed += 1;
                self.publish(format!("FAIL {name}: {}", session_error(e)));
                None
            }
        }
    }

    /// A case that must be refused with `code` (or any code when `None`).
    fn refused<T>(&mut self, name: &str, expected: Option<u32>, run: impl FnOnce() -> RealmResult<T>) {
        match run() {
            Err(RealmError::Refused { code, .. }) if expected.is_none_or(|e| e == code) => {
                self.publish(format!("ok   {name}: refused with {code:#x}"));
            }
            other => {
                self.failed += 1;
                let actual = match other {
                    Ok(_) => "success".into(),
                    Err(e) => session_error(e),
                };
                let expected = expected.map(|c| format!(" {c:#x}")).unwrap_or_default();
                self.publish(format!("FAIL {name}: expected a refusal{expected}, got {actual}"));
            }
        }
    }

    fn note(&mut self, line: String) {
        self.record(format!("note {line}"));
    }
}

fn describe_chars(list: &[Character]) -> String {
    let summaries: Vec<String> = list
        .iter()
        .map(|c| match &c.summary {
            Some(s) => format!(
                "{} {}{}{}",
                CLASSES.get(usize::from(s.class)).unwrap_or(&"?"),
                s.level,
                if s.expansion() { " expansion" } else { " classic" },
                if s.hardcore() { " hardcore" } else { "" }
            ),
            None => format!("statstring {} bytes", c.statstring.len()),
        })
        .collect();
    format!("{} characters [{}]", list.len(), summaries.join(", "))
}

fn trace_ids(entries: &[TraceEntry], seen: &mut BTreeSet<(String, String, u8)>) {
    for t in entries {
        let protocol = match t.protocol {
            Protocol::Bncs => "bncs",
            Protocol::Mcp => "mcp",
            Protocol::Bnftp => "bnftp",
        };
        let direction = match t.direction {
            Direction::Sent => "c2s",
            Direction::Received => "s2c",
        };
        seen.insert((protocol.into(), direction.into(), t.id));
    }
}

fn probe(args: &[String]) -> Result<u8, String> {
    let mut server = DEFAULT_SERVER.to_string();
    let mut report: Option<PathBuf> = None;
    let mut game = true;
    let mut a = Args { rest: args.iter() };
    while let Some(option) = a.rest.next() {
        match option.as_str() {
            "--server" => server = a.value(option)?.into(),
            "--report" => report = Some(a.value(option)?.into()),
            "--no-game" => game = false,
            _ => return Err("unknown probe option. Use --server HOST, --report FILE or --no-game.".into()),
        }
    }
    let mut config = Config::resolve(&server).map_err(|e| format!("Cannot resolve --server: {}", session_error(e)))?;
    config.timeout = Duration::from_secs(8);
    let mut p = Probe { lines: Vec::new(), failed: 0 };
    let mut seen = BTreeSet::new();
    let account = format!("rp{}", random_letters(10, false));
    let password = random_letters(16, true);
    let new_password = random_letters(16, true);
    p.note("using random disposable credentials".into());

    // realmd closes the connection after a refused logon, so every refusal gets its own.
    let connect = |p: &mut Probe, name: &str| p.case(name, || BncsSession::connect(config.clone()), |s| {
        format!("logon type {}", s.server_info().logon_type)
    });
    let Some(mut bncs) = connect(&mut p, "BNCS connect and version check (0x50, 0x51)") else {
        return finish(&mut p, &seen, report);
    };
    p.case("NLS logon step (0x53)", || bncs.auth_account_logon(&account), |status| format!("status {status:#x} (realmd is OLS only)"));
    p.refused("logon with an unknown account (0x3a)", Some(1), || bncs.logon(&account, &password));
    trace_ids(bncs.trace(), &mut seen);
    let Some(mut bncs) = connect(&mut p, "BNCS reconnect") else {
        return finish(&mut p, &seen, report);
    };
    if p.case("account creation (0x3d)", || bncs.create_account(&account, &password), |_| "created".into()).is_none() {
        trace_ids(bncs.trace(), &mut seen);
        return finish(&mut p, &seen, report);
    }
    p.refused("duplicate account creation (0x3d)", None, || bncs.create_account(&account, &password));
    p.refused("logon with a wrong password (0x3a)", Some(2), || bncs.logon(&account, &new_password));
    trace_ids(bncs.trace(), &mut seen);
    let Some(mut bncs) = connect(&mut p, "BNCS reconnect") else {
        return finish(&mut p, &seen, report);
    };
    p.case("account logon (0x3a)", || bncs.logon(&account, &password), |_| "logged on".into());
    let changed = p.case("password change (0x31)", || bncs.change_password(&account, &password, &new_password), |_| "changed".into()).is_some();
    trace_ids(bncs.trace(), &mut seen);
    let current = if changed { &new_password } else { &password };
    if changed {
        let Some(mut bncs) = connect(&mut p, "BNCS reconnect") else {
            return finish(&mut p, &seen, report);
        };
        p.refused("logon with the old password after the change (0x3a)", Some(2), || bncs.logon(&account, &password));
        trace_ids(bncs.trace(), &mut seen);
    }
    let Some(mut bncs) = connect(&mut p, "BNCS reconnect") else {
        return finish(&mut p, &seen, report);
    };
    if p.case("logon with the current password (0x3a)", || bncs.logon(&account, current), |_| "logged on".into()).is_none() {
        trace_ids(bncs.trace(), &mut seen);
        return finish(&mut p, &seen, report);
    }
    let realms = p.case("realm list (0x40)", || bncs.query_realms(), |r| format!("{} realms", r.len()));
    let realm = realms.and_then(|r| r.first().map(|r| r.title.clone())).unwrap_or_else(|| "Local D2".into());
    p.case("ping round trip (0x25)", || bncs.ping(), |rtt| format!("echo after {} ms", rtt.as_millis()));
    p.case("news (0x46)", || bncs.news(0), |n| format!("{} entries", n.entries.len()));
    p.case("friends list (0x65)", || bncs.friends(), |f| format!("{} friends", f.len()));
    p.case("save own profile Location (0x27 + 0x26)", || bncs.save_profile_location(8, "probe"), |_| "readback matched".into());
    p.case(
        "read profile (0x26)",
        || bncs.read_user_data(7, &[account.as_str()], &["profile\\location", "System\\Account Created"]),
        |r| format!("request {} returned {} values", r.request_id, r.values.len()),
    );
    p.case("file time (0x33)", || bncs.file_time(0x8000_0004, "bnserver-D2DV.ini"), |f| format!("request {:#x} filetime {:#x}", f.request_id, f.filetime));
    p.case("client id (0x1e -> 0x05)", || bncs.client_id(), |c| format!("registration version {}", c.registration_version));
    p.case("open game list (0x09)", || bncs.adv_list(), |l| format!("{} games", l.num_games));
    p.case("ad check (0x15)", || bncs.check_ad(0, 0, Duration::from_secs(2)), |a| match a {
        Some(ad) => format!("ad {}", ad.ad_id),
        None => "no ad configured (no reply in 2 s)".into(),
    });
    p.case("ad URL (0x41)", || bncs.query_ad_url(0), |u| format!("ad {} URL length {}", u.ad_id, u.url.len()));
    p.case(
        "messages without a reply (0x00, 0x16, 0x21, 0x45, 0x59, 0x5b) keep the connection",
        || {
            bncs.send(bc::KeepAlive {}.into())?;
            bncs.send(bc::NetGamePort { port: 6112 }.into())?;
            bncs.send(bc::DisplayAd { platform: bc::PLATFORM_IX86, product: bc::PRODUCT_D2XP, ad_id: 0, filename: String::new(), url: String::new() }.into())?;
            bncs.send(bc::ClickAd { ad_id: 0, request_type: 0 }.into())?;
            bncs.set_email("probe@example.invalid")?;
            bncs.send(bc::ChangeEmail { account: account.clone(), old_email: "probe@example.invalid".into(), new_email: "probe2@example.invalid".into() }.into())?;
            bncs.news(0)
        },
        |_| "news answered after them".into(),
    );
    p.case("open game advert (0x1c)", || bncs.start_adv("", ""), |status| format!("status {status:#x}"));
    let Some(ticket) = p.case("realm logon (0x3e)", || bncs.logon_realm(&realm), |_| "MCP handoff received".into()) else {
        trace_ids(bncs.trace(), &mut seen);
        return finish(&mut p, &seen, report);
    };

    // Realm character server.
    let Some(mut mcp) = p.case("MCP startup (0x01)", || McpSession::connect(&ticket, &config), |_| "accepted".into()) else {
        trace_ids(bncs.trace(), &mut seen);
        return finish(&mut p, &seen, report);
    };
    p.case("realm message of the day (0x12)", || mcp.motd(), |m| format!("{} bytes", m.len()));
    p.case("character list on a new account (0x19)", || mcp.char_list2(LIST_CAPACITY), |l| describe_chars(l));
    let hero = random_letters(12, false);
    let classic = random_letters(12, false);
    let created = p
        .case("character creation (0x02)", || mcp.char_create(mc::class::SORCERESS, mc::char_flags::EXPANSION, &hero), |_| "Sorceress expansion".into())
        .is_some();
    p.refused("duplicate character name (0x02)", Some(ms::result::CHAR_EXISTS), || mcp.char_create(mc::class::SORCERESS, mc::char_flags::EXPANSION, &hero));
    p.case("classic character creation (0x02)", || mcp.char_create(mc::class::AMAZON, mc::char_flags::CLASSIC, &classic), |_| "Amazon classic".into());
    p.case("character list (0x19)", || mcp.char_list2(LIST_CAPACITY), |l| describe_chars(l));
    p.case("character upgrade to expansion (0x18)", || mcp.char_upgrade(&classic), |_| "upgraded".into());
    p.case("character list after the upgrade (0x19)", || mcp.char_list2(LIST_CAPACITY), |l| describe_chars(l));
    p.case("character deletion (0x0a)", || mcp.char_delete(&classic), |_| "deleted".into());
    p.case("character list after the deletion (0x19)", || mcp.char_list2(LIST_CAPACITY), |l| describe_chars(l));
    // realmd checks only the character's engine version on MCP_CHARLOGON, not that it exists.
    let deleted_logon = mcp.char_logon(&classic);
    p.note(format!("logon of the deleted character answered {:?} (realmd does not check existence)", deleted_logon.map_err(session_error)));
    let chosen = created && p.case("character logon (0x07)", || mcp.char_logon(&hero), |_| "chosen".into()).is_some();
    p.case("ladder (0x11)", || mcp.ladder(0, 0), |(kind, lists)| format!("type {kind:#x}, {} list(s), {} entries", lists.len(), lists.iter().map(|l| l.entries.len()).sum::<usize>()));
    p.case("character rank (0x16, no reply)", || mcp.char_rank(&hero, false, true), |_| "sent".into());
    p.case("cancel game creation (0x13, no reply)", || mcp.cancel_create(), |_| "sent".into());
    match mcp.request("character list (0x17)", mc::CharList { requested: 8 }.into(), 0x17) {
        Err(RealmError::Timeout { .. }) => p.note("MCP_CHARLIST 0x17 has no answer from realmd (timed out); the client uses 0x19".into()),
        other => p.note(format!("MCP_CHARLIST 0x17 answered {:?}", other.map(|m| m.id()).map_err(session_error))),
    }
    p.case("game info of a missing game (0x06)", || mcp.game_info("noSuchGame"), |g| format!("status {:#x}", g.status));

    if chosen {
        let games = p.case("game list (0x05)", || mcp.game_list(""), |g| format!("{} games", g.len()));
        let busy = games.as_ref().is_none_or(|g| !g.is_empty());
        if !game {
            p.note("game steps skipped (--no-game)".into());
        } else if busy {
            p.note("game steps skipped: the realm lists a game (D2GS serves one game at a time) or the list failed".into());
        } else {
            run_game(&mut p, &mut bncs, &mut mcp, &hero);
        }
    }

    // Chat after the game, as the classic client returns to the lobby.
    let chat_statstring = format!("{realm},{hero}");
    if p.case("enter chat (0x0a)", || bncs.enter_chat(&hero, chat_statstring.as_bytes()), |e| {
        let parsed = statstring::parse_chat(&e.statstring.0);
        format!(
            "statstring {} bytes, {}",
            e.statstring.0.len(),
            match parsed {
                Some(s) => format!("parsed, level {:?}", s.summary.map(|x| x.level)),
                None => "not parsed".into(),
            }
        )
    })
    .is_some()
    {
        let channels = p.case("channel list (0x0b)", || bncs.channel_list(), |c| format!("{} channels", c.len()));
        let channel = channels.and_then(|c| c.first().cloned()).unwrap_or_else(|| "Diablo II".into());
        p.case("join channel (0x0c)", || bncs.join_channel(2, &channel), |events| {
            format!("{} events, first id {:?}", events.len(), events.first().map(|e| e.event_id))
        });
        let me = bncs.unique_name().unwrap_or(&hero).to_string();
        p.case("chat line and whisper (0x0e)", || {
            bncs.send_chat("realm probe")?;
            bncs.whisper(&me, "probe whisper")?;
            let mut events = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline && events.len() < 2 {
                events.extend(bncs.poll_events(Duration::from_millis(200))?.into_iter().filter(|e| {
                    matches!(e.event_id, bs::chat_event::TALK | bs::chat_event::WHISPER | bs::chat_event::WHISPER_SENT)
                }));
            }
            Ok(events)
        }, |events| format!("event ids {:?}", events.iter().map(|e| e.event_id).collect::<Vec<_>>()));
        p.case("leave chat (0x10, no reply)", || bncs.leave_chat(), |_| "sent".into());
    }
    let mpq = bncs.server_info().mpq_filename.clone();
    p.case("BNFTP download of the version file", || bncs.bnftp_fetch(&mpq), |(h, data)| format!("{} bytes, filetime {:#x}", data.len(), h.filetime));
    // Last, on a connection of its own before logon: realmd accepts the reset silently.
    if let Some(mut reset) = p.case("BNCS reconnect", || BncsSession::connect(config.clone()), |_| "version check passed".into()) {
        p.case(
            "password reset request (0x5a, no reply) keeps the connection",
            || {
                reset.send(bc::ResetPassword { account: account.clone(), email: "probe@example.invalid".into() }.into())?;
                reset.news(0)
            },
            |_| "news answered after it".into(),
        );
        trace_ids(reset.trace(), &mut seen);
    }
    if created {
        p.case("deletion of the logged-on character (0x0a)", || mcp.char_delete(&hero), |_| "deleted".into());
    }
    trace_ids(bncs.trace(), &mut seen);
    trace_ids(mcp.trace(), &mut seen);
    let unsolicited: Vec<String> = bncs.take_unsolicited().iter().map(|m| format!("bncs {:#04x}", m.id())).chain(mcp.take_unsolicited().iter().map(|m| format!("mcp {:#04x}", m.id()))).collect();
    if !unsolicited.is_empty() {
        p.note(format!("unsolicited messages {unsolicited:?}"));
    }
    drop(mcp);
    drop(bncs);
    finish(&mut p, &seen, report)
}

fn created_summary(reply: &ms::CreateGame) -> String {
    format!("accepted, result {:#x}", reply.result)
}

fn game_info_summary(reply: &ms::GameInfo) -> String {
    match &reply.details {
        Some(d) => format!("status {:#x} level {} players {} uptime {}", reply.status, d.level, d.players.len(), d.uptime),
        None => format!("status {:#x}", reply.status),
    }
}

fn joined_summary(ticket: &GameTicket) -> String {
    format!("D2GS handoff received, character selected: {}", ticket.character.is_some())
}

/// Creates a game, joins it on D2GS, leaves with 0x69 and tells Battle.net.
fn run_game(p: &mut Probe, bncs: &mut BncsSession, mcp: &mut McpSession, hero: &str) {
    let name = format!("rp{}", random_letters(8, false));
    let password = random_letters(8, false);
    let new_game = NewGame::normal(&name, &password);
    if p.case("game creation (0x03)", || mcp.create_game(&new_game), created_summary).is_none() {
        return;
    }
    p.note(format!("creation queue position {:?}", mcp.queue_position()));
    p.case("game info (0x06)", || mcp.game_info(&name), game_info_summary);
    p.case("game list with the new game (0x05)", || mcp.game_list(""), |g| format!("{} games", g.len()));
    let Some(ticket) = p.case("game join (0x04)", || mcp.join_game(&name, &password), joined_summary) else {
        return;
    };
    p.case("notify join (0x22, no reply)", || bncs.notify_join(&name, &password), |_| "sent".into());
    p.case("D2GS logon, world stream and leave (0x68, 0x6b, 0x69)", || d2gs_visit(&ticket, hero), |events| format!("{events} world events before leaving"));
    mcp.left_game();
    p.case("leave game (0x1f, no reply)", || bncs.leave_game(), |_| "sent".into());
    thread::sleep(Duration::from_millis(500));
    p.case("game list after leaving (0x05)", || mcp.game_list(""), |g| format!("{} games", g.len()));
}

/// Enters the game, reads the world stream for two seconds and leaves.
fn d2gs_visit(ticket: &GameTicket, hero: &str) -> RealmResult<usize> {
    let (name, class) = ticket.character.clone().unwrap_or_else(|| (hero.to_string(), 1));
    let logon = d2gs::GameLogon { game_hash: ticket.game_hash, game_token: ticket.game_token, character_class: class, locale: 0, character_name: &name };
    let mut session = d2gs::Session::connect((ticket.address, ticket.port).into(), &logon, Duration::from_secs(8))?;
    session.set_read_timeout(Duration::from_millis(200))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut events = 0;
    while Instant::now() < deadline {
        match session.next_world_event() {
            Ok(Some(_)) => events += 1,
            Ok(None) => break,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
    }
    session.send(d2gs::Command::Leave)?;
    // Let the server see 0x69 before the socket closes.
    let leave_deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < leave_deadline {
        match session.next_world_event() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    Ok(events)
}

fn finish(p: &mut Probe, seen: &BTreeSet<(String, String, u8)>, report: Option<PathBuf>) -> Result<u8, String> {
    let mut groups: Vec<String> = Vec::new();
    for key in ["bncs c2s", "bncs s2c", "mcp c2s", "mcp s2c", "bnftp c2s", "bnftp s2c"] {
        let ids: Vec<String> = seen.iter().filter(|(pr, d, _)| format!("{pr} {d}") == key).map(|(_, _, id)| format!("{id:#04x}")).collect();
        if !ids.is_empty() {
            groups.push(format!("seen {key}: {}", ids.join(" ")));
        }
    }
    for g in groups {
        p.record(g);
    }
    p.record(format!("result {} failed", p.failed));
    if let Some(path) = report {
        std::fs::write(&path, p.lines.join("\n") + "\n").map_err(|e| format!("cannot write --report file: {e}"))?;
    }
    Ok(if p.failed == 0 { 0 } else { 1 })
}

// ---------------------------------------------------------------------------------------
// chat

fn chat(args: &[String]) -> Result<u8, String> {
    let mut server = DEFAULT_SERVER.to_string();
    let mut account = None;
    let mut channel = None;
    let mut password = None;
    let mut a = Args { rest: args.iter() };
    while let Some(option) = a.rest.next() {
        match option.as_str() {
            "--server" => server = a.value(option)?.into(),
            "--id" => account = Some(a.value(option)?.to_string()),
            "--pwd" => password = Some(a.value(option)?.to_string()),
            "--channel" => channel = Some(a.value(option)?.to_string()),
            _ => return Err("unknown chat option. Check --server, --id and --channel.".into()),
        }
    }
    let account = match account {
        Some(a) => a,
        None => console::prompt("Account name: ")?,
    };
    let password = match password.or_else(|| env_value(PASSWORD_ENV)) {
        Some(p) => p,
        None => console::secret("Account password: ")?,
    };
    text(&password, "Account password", 1, 64)?;
    let config = Config::resolve(&server).map_err(err)?;
    let mut bncs = BncsSession::connect(config).map_err(err)?;
    bncs.logon(&account, &password).map_err(err)?;
    drop(password);
    // Without a realm character the D2 client enters chat with the product tag only.
    let entered = bncs.enter_chat(&account, b"PX2D").map_err(err)?;
    println!("Entered chat as {}.", entered.unique_name);
    let channel = match channel {
        Some(c) => c,
        None => bncs.channel_list().map_err(err)?.into_iter().next().unwrap_or_else(|| "Diablo II".into()),
    };
    for e in bncs.join_channel(2, &channel).map_err(err)? {
        print_event(&e);
    }
    println!("Type a line to chat, /w NAME TEXT to whisper, any /command, or /quit.");
    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        for e in bncs.poll_events(Duration::from_millis(200)).map_err(err)? {
            print_event(&e);
        }
        match rx.try_recv() {
            Ok(line) if line.trim() == "/quit" => break,
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => bncs.send_chat(&line).map_err(err)?,
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => break,
        }
    }
    let _ = bncs.leave_chat();
    Ok(0)
}

fn print_event(e: &bs::ChatEvent) {
    use bs::chat_event::*;
    let text = e.text();
    match e.event_id {
        SHOW_USER => println!("  [here] {}", e.username),
        JOIN => println!("  [join] {}", e.username),
        LEAVE => println!("  [left] {}", e.username),
        WHISPER => println!("<from {}> {text}", e.username),
        TALK => println!("<{}> {text}", e.username),
        BROADCAST => println!("[broadcast] {text}"),
        CHANNEL => println!("[channel] {text}"),
        WHISPER_SENT => println!("<to {}> {text}", e.username),
        INFO => println!("[info] {text}"),
        ERROR => println!("[error] {text}"),
        EMOTE => println!("* {} {text}", e.username),
        other => println!("[event {other:#x}] {} {text}", e.username),
    }
}

// ---------------------------------------------------------------------------------------
// checkrevision

/// Prints the classic A/B/C checksum, the exe version and the exe information of local
/// files, as SID_AUTH_CHECK would send them. The files stay local.
fn checkrevision(args: &[String]) -> Result<u8, String> {
    use d2_bnet::auth::revision;
    let (mut archive, mut formula, mut files) = (None, None, Vec::new());
    let mut it = Args { rest: args.iter() };
    while let Some(arg) = it.rest.next() {
        match arg.as_str() {
            "--archive" => archive = Some(it.value(arg)?),
            "--formula" => formula = Some(it.value(arg)?),
            "--file" => files.push(PathBuf::from(it.value(arg)?)),
            _ => return Err("unknown checkrevision option. Check --archive, --formula and --file.".into()),
        }
    }
    let (Some(archive), Some(formula), Some(first)) = (archive, formula, files.first()) else {
        return Err("checkrevision needs --archive, --formula and at least one --file".into());
    };
    let refs: Vec<&std::path::Path> = files.iter().map(PathBuf::as_path).collect();
    let sum = revision::check_revision(archive, formula, &refs)?;
    let exe = std::fs::read(first).map_err(|e| format!("{}: {e}", first.display()))?;
    println!("checksum {sum:#010x}");
    match revision::exe_version(&exe) {
        Some(v) => println!("exe version {v:#010x} ({}.{}.{}.{})", v >> 24, v >> 16 & 0xFF, v >> 8 & 0xFF, v & 0xFF),
        None => println!("exe version: no VS_FIXEDFILEINFO"),
    }
    println!("exe info \"{}\"", revision::exe_info_of(first)?);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_gateway_diagnostics_require_a_verified_bundle() {
        use std::fs;

        let dir = std::env::temp_dir().join(format!("realm34-preflight-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let client = dir.join("client fixture");
        let server = dir.join(launch::server_exe());
        let manifest = dir.join(launch::MANIFEST);
        fs::write(&client, b"synthetic client").unwrap();
        fs::write(&server, b"synthetic server").unwrap();
        let header = format!("revision abcdef12\nclient-sha256 {}\n", sha256::file(&client).unwrap());
        let hash = format!("server-sha256 {}\n", sha256::file(&server).unwrap());
        let sources = format!("source d2-gateway {}\nsource d2-server {}\n", "a".repeat(40), "b".repeat(40));
        let check = |expected| {
            for mode in ["--check", "--dry-run"] {
                let mut args = [
                    mode, "--server", "127.0.0.1", "--in-window", "--rust-gateway", "--d2r",
                    "--client", client.to_str().unwrap(),
                ].into_iter().map(String::from).collect::<Vec<_>>();
                assert_eq!(launch::run_with_log(&args, &runlog::RunLog::disabled()), expected, "{mode}");
                args.push("--realm-terror-zones".into());
                assert_eq!(launch::run_with_log(&args, &runlog::RunLog::disabled()), expected, "{mode} with zones");
                args.push("--shared-stash".into());
                assert_eq!(launch::run_with_log(&args, &runlog::RunLog::disabled()), expected, "{mode} with stash");
            }
        };
        check(1);
        for invalid in [
            format!("{header}{hash}"),
            format!("{header}{sources}"),
            format!("{header}{hash}{}", sources.replace(&"b".repeat(40), "bbbbbbb")),
            format!("{header}{hash}{}", sources.replace("d2-gateway", "other")),
        ] {
            fs::write(&manifest, invalid).unwrap();
            check(1);
        }
        fs::write(&manifest, format!("{header}{hash}{sources}")).unwrap();
        check(0);
        fs::write(&server, b"changed").unwrap();
        check(1);
        fs::write(&server, b"synthetic server").unwrap();
        fs::write(&client, b"changed").unwrap();
        check(1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn probe_ticket_and_failure_summaries_are_safe_on_disk() {
        let mut p = Probe { lines: Vec::new(), failed: 0 };
        let ticket = GameTicket {
            address: [192, 0, 2, 19].into(),
            port: 43210,
            game_hash: 0xdecafbad,
            game_token: 0xcafe,
            game_name: "fixture-game".into(),
            character: Some(("fixture-hero".into(), 1)),
        };
        let created = ms::CreateGame { game_token: ticket.game_token, ..Default::default() };
        p.case("game creation (0x03)", || Ok(created), created_summary).unwrap();
        let info = ms::GameInfo {
            details: Some(ms::GameDetails {
                level: 12,
                max_players: 8,
                players: vec!["fixture-alice".into(), "fixture-bob".into()],
                description: "fixture-description".into(),
                uptime: 42,
                ..Default::default()
            }),
            ..Default::default()
        };
        p.case("game info (0x06)", || Ok(info), game_info_summary).unwrap();
        let joined = p.case("game join (0x04)", || Ok(ticket.clone()), joined_summary).unwrap();
        assert_eq!(joined, ticket, "the D2GS session still gets the original ticket");
        p.refused("unexpected join", Some(3), || Ok(joined));
        p.refused::<()>("wrong password (0x3a)", Some(2), || {
            Err(RealmError::Refused { step: "account logon", code: 4, info: Some("fixture-secret".into()) })
        });
        p.case::<()>("realm startup", || Err(RealmError::Protocol("fixture-secret".into())), |_| unreachable!());
        p.case::<()>("D2GS connect", || Err(io::Error::other("fixture-secret").into()), |_| unreachable!());
        p.case::<()>("password change (0x31)", || {
            Err(RealmError::Refused { step: "password change", code: 2, info: Some("fixture-secret".into()) })
        }, |_| unreachable!());
        p.record("note game_token=fixture-secret".into());
        let path = std::env::temp_dir().join(format!("d2r-realm-probe-{}-{}.txt", std::process::id(), runlog::utc(false)));
        let seen = BTreeSet::from([("mcp".into(), "s2c".into(), 4)]);
        assert_eq!(finish(&mut p, &seen, Some(path.clone())).unwrap(), 1);
        let report = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(report, p.lines.join("\n") + "\n");
        for marker in ["192.0.2.19", "43210", "decafbad", "cafe", "fixture-", &ticket.game_hash.to_string(), &ticket.game_token.to_string()] {
            assert!(!report.contains(marker), "{report}");
        }
        assert!(report.contains("game creation (0x03): accepted, result 0x0"));
        assert!(report.contains("game info (0x06): status 0x0 level 12 players 2 uptime 42"));
        assert!(report.contains("game join (0x04): D2GS handoff received, character selected: true"));
        assert!(report.contains("expected a refusal 0x3, got success"));
        assert!(report.contains("wrong password (0x3a): expected a refusal 0x2, got account logon refused (0x4)"));
        assert!(report.contains("FAIL password change (0x31): password change refused (0x2)"));
        assert!(report.contains(runlog::OMITTED) && report.contains("seen mcp s2c: 0x04"));
        assert!(report.ends_with("result 5 failed\n"));
    }

    #[test]
    fn version_check_refusals_read_as_version_or_cd_key() {
        let v = |code, info: Option<&str>| err(RealmError::Refused { step: "version check", code, info: info.map(Into::into) });
        assert_eq!(v(0x101, Some("")), "The realm did not accept this client's Diablo II 1.14d version answer. (code 0x101)");
        assert_eq!(v(0x100, Some("ver-IX86-1.mpq")), "The realm asks for a newer game version than Diablo II 1.14d. (code 0x100: ver-IX86-1.mpq)");
        assert_eq!(v(0x203, None), "The realm asks for a matching classic CD key. This client does not send CD keys. (code 0x203)");
        assert_eq!(v(0x212, None), "The realm asks for an unbanned expansion CD key. This client does not send CD keys. (code 0x212)");
        assert_eq!(err(RealmError::Closed), RealmError::Closed.to_string());
        let unknown = RealmError::Protocol("the version challenge for x.mpq is neither the realmd challenge nor an A/B/C formula".into());
        assert!(err(unknown).starts_with("This realm's version check is not supported: "));
    }

    #[test]
    fn versioncheck_needs_a_server() {
        assert!(versioncheck(&[]).is_err());
        assert!(versioncheck(&["--file".into(), "Game.exe".into()]).is_err());
    }
}
