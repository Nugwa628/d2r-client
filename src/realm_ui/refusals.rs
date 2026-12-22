//! Realm refusals and connection losses in the installed game text.
//!
//! The worker thread has no game text. It sends a refusal as an encoded notice ([`encode`]): the installed key, its
//! arguments and the English fallback (the former wording, [`super::worker::describe`]). The window thread resolves
//! it ([`localize`]) before the screens and the game see the reply. A key the install lacks gives the fallback.
//!
//! Codes (public protocol documentation, BNETDocs): MCP_JOINGAME S>C 0x04, MCP_CREATEGAME 0x03, MCP_CHARCREATE 0x02,
//! MCP_CHARLOGON 0x07, MCP_CHARDELETE 0x0A, MCP_CHARUPGRADE 0x18, MCP_STARTUP 0x01, SID_LOGONREALMEX 0x3E and the
//! SID_CHATEVENT channel errors 0x0D to 0x0F. Each key's installed English text states the documented meaning of its
//! code (`data/local/lng/strings/ui.json` and `bnet.json`). The exact retail mapping is uncertain.
//! Choose by meaning and keep the fallback for unmatched codes.

use d2_bnet::bncs_server::{chat_event as ev, realm_logon, BncsServer};
use d2_bnet::mcp_server::result as r;
use d2_bnet::session::RealmError;

use d2r_ui::frontend::chat::ChatLine;

use super::worker::{describe, Reply};

/// Starts an encoded notice; ordinary text never starts with it.
const MARK: char = '\u{1d}';
/// Separates the key and each argument.
const SEP: char = '\u{1f}';
/// Starts the English fallback.
const FALLBACK: char = '\u{1e}';

/// A refused command's name and selected character facts for MCP join notices.
#[derive(Debug, Clone, Default)]
pub struct Subject {
    pub name: Option<String>,
    pub expansion: bool,
    /// `None` when the selected character's roster summary is unavailable.
    pub ladder: Option<bool>,
    /// Target class for `CreateCharacter` or the active hero when known.
    pub class: Option<u8>,
}

/// The installed key for a refused step's code. `step` is the session's step name (`RealmError::Refused`).
pub fn key_for(step: &str, code: u32, subject: &Subject) -> Option<&'static str> {
    Some(match (step, code) {
        ("game join", r::JOIN_WRONG_PASSWORD) => "strmpbadpassword",
        ("game join", r::JOIN_NO_SUCH_GAME) => "strmpgameexpired",
        ("game join", r::JOIN_GAME_FULL) => "strmptoomanyplayers",
        ("game join", r::JOIN_LEVEL) => "strmplevellimit",
        ("game join" | "game creation", r::DEAD_HARDCORE) => "strgamefailillegaljoinA",
        // One code covers both directions of the Hardcore/Normal mismatch.
        ("game join", r::JOIN_WRONG_TYPE) => "strmpjoingamewrongtype",
        ("game join", r::JOIN_NIGHTMARE) if subject.expansion => "strgamefailillegaljoinXD",
        ("game join", r::JOIN_NIGHTMARE) => "strgamefailillegaljoinD",
        ("game join", r::JOIN_HELL) if subject.expansion => "strgamefailillegaljoinXE",
        ("game join", r::JOIN_HELL) => "strgamefailillegaljoinE",
        ("game join", r::JOIN_CLASSIC_TO_EXPANSION) => "strgamefailillegaljoinXB",
        ("game join", r::JOIN_EXPANSION_TO_CLASSIC) => "strgamefailillegaljoinXC",
        // One code covers both directions. The roster identifies the entrant's mode.
        ("game join", r::JOIN_LADDER_MISMATCH) => match subject.ladder? {
            true => "strgamefailillegaljoinLadder",
            false => "strgamefailillegaljoinnonLadder",
        },
        ("game creation", r::GAME_INVALID_NAME) => "strBNInvalidGameName",
        ("game creation", r::GAME_EXISTS) => "strBNGameAlreadyExists",
        ("game creation", r::GAME_SERVERS_DOWN) => "strNoServers",
        // 0x14 is also "the account is full" (BNETDocs); the key names only the taken name
        ("character creation", r::CHAR_EXISTS) => "strcharexistbud",
        ("character logon" | "character upgrade", r::CHAR_NOT_FOUND) => "strCharacterDoesNotExist",
        ("character deletion", r::CHAR_DELETE_NOT_FOUND) => "strCharacterDoesNotExist",
        ("character logon" | "character upgrade", r::CHAR_EXPIRED) => "stritsgonesomakeanewone",
        ("character upgrade", r::LOGON_FAILED) => "strConvertCharacterFailed",
        ("realm startup", code) if r::startup_realm_unavailable(code) => "strBnetRealmsdown",
        ("realm startup", r::STARTUP_IP_BANNED) => "strNodeLocked",
        ("realm logon", realm_logon::UNAVAILABLE) => "strBnetRealmsdown",
        ("join channel", ev::CHANNEL_RESTRICTED) => "strbnetchannelrestricted",
        // "Failed to join channel: %s" (D2R's channel text) for a full or unknown channel
        ("join channel", ev::CHANNEL_FULL | ev::CHANNEL_DOES_NOT_EXIST) => "StreamOpenFailureAlert",
        _ => return None,
    })
}

/// A notice for `key` with `args` (in the order of the key's `%s` / `%d` slots) and an English fallback.
pub fn encode(key: &str, args: &[&str], fallback: &str) -> String {
    let mut s = String::new();
    s.push(MARK);
    s.push_str(key);
    for a in args {
        s.push(SEP);
        s.push_str(&a.replace([MARK, SEP, FALLBACK], ""));
    }
    s.push(FALLBACK);
    s.push_str(fallback);
    s
}

/// True when a native 3.4 gateway refusal corresponds to missing `ROTW_DLC` entitlement.
fn is_native_rotw_refusal(
    step: &str,
    code: u32,
    subject: &Subject,
    native_realm: bool,
    rotw_available: bool,
) -> bool {
    if !native_realm || rotw_available {
        return false;
    }
    match (step, code) {
        // Gateway refuses edition-3 CreateGame, TerrorZones::Create and JoinGame with LOGON_FAILED.
        ("game join" | "game creation", r::LOGON_FAILED) => true,
        // Gateway refuses Expansion -> RotW CharUpgrade with CHAR_NOT_FOUND or LOGON_FAILED.
        ("character upgrade", r::LOGON_FAILED) => true,
        ("character upgrade", r::CHAR_NOT_FOUND) => subject.expansion,
        // Gateway refuses Warlock (class 7) CharCreate with CHAR_INVALID_NAME.
        ("character creation", r::CHAR_INVALID_NAME) => subject.class == Some(7),
        _ => false,
    }
}

/// A failed step as a notice for the user. Connection losses and timeouts take the installed Battle.net texts.
pub fn notice(e: &RealmError, subject: &Subject) -> String {
    notice_with_mode(e, subject, crate::ruleset::native_realm(), crate::ruleset::rotw_available())
}

pub(crate) fn notice_with_mode(
    e: &RealmError,
    subject: &Subject,
    native_realm: bool,
    rotw_available: bool,
) -> String {
    let fallback = describe(e);
    match e {
        RealmError::Refused { step, code, info } => {
            if is_native_rotw_refusal(step, *code, subject, native_realm, rotw_available) {
                return crate::ruleset::ROTW_UNAVAILABLE.to_owned();
            }
            match key_for(step, *code, subject) {
                Some(key) => {
                    let arg = info.as_deref().or(subject.name.as_deref());
                    encode(key, &arg.into_iter().collect::<Vec<_>>(), &fallback)
                }
                None => fallback,
            }
        }
        RealmError::Io(_) | RealmError::Closed => encode("strBnetConnectionLost", &[], &fallback),
        RealmError::Timeout { .. } => encode("strBnetNotResponding", &[], &fallback),
        _ => fallback,
    }
}

/// A channel error event (SID_CHATEVENT 0x0D to 0x0F, e.g. after a typed `/join`) as a chat error line; the event's
/// text is the channel name (BNETDocs).
pub fn channel_refused(event_id: u32, channel: &str) -> Option<ChatLine> {
    let what = match event_id {
        ev::CHANNEL_FULL => "is full",
        ev::CHANNEL_DOES_NOT_EXIST => "does not exist",
        ev::CHANNEL_RESTRICTED => "is restricted",
        _ => return None,
    };
    let key = key_for("join channel", event_id, &Subject::default())?;
    Some(ChatLine::Error(encode(key, &[channel], &format!("The channel {channel} {what}."))))
}

/// Unasked Battle.net messages the user should see: SID_MESSAGEBOX as an info line, SID_FLOODDETECTED (sent before
/// the server drops a flooding client, BNETDocs) as an error line. HYPOTHESIS: the 1.14d client shows a message box;
/// D2R's presentation of either is not in a reference capture, so they go to the chat history.
pub fn unasked(m: &BncsServer) -> Option<ChatLine> {
    match m {
        BncsServer::MessageBox(b) if b.caption.is_empty() => Some(ChatLine::Info(b.text.clone())),
        BncsServer::MessageBox(b) => Some(ChatLine::Info(format!("{}: {}", b.caption, b.text))),
        BncsServer::FloodDetected(_) => Some(ChatLine::Error(encode("strdiconfrombnet", &[], "Flood detected: Battle.net drops the connection."))),
        _ => None,
    }
}

/// Resolves an encoded notice with `lookup` (key -> installed text, None when missing); other text is unchanged.
pub fn resolve(text: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let Some(body) = text.strip_prefix(MARK) else { return text.to_string() };
    let (head, fallback) = body.split_once(FALLBACK).unwrap_or((body, ""));
    let mut parts = head.split(SEP);
    let key = parts.next().unwrap_or("");
    let Some(mut out) = lookup(key) else { return fallback.to_string() };
    for arg in parts {
        let slot = [out.find("%s"), out.find("%d")].into_iter().flatten().min();
        match slot {
            Some(at) => out.replace_range(at..at + 2, arg),
            None => break,
        }
    }
    out
}

/// The installed text of `key`, None when the install lacks it (`Assets::text` returns the key itself then).
fn installed(assets: &d2r_ui::assets::Assets, key: &str) -> Option<String> {
    let t = assets.text(&format!("@{key}"));
    (t != key).then_some(t)
}

/// A server S2C 0xB4 code as an encoded notice: the classic game text of its refusal reason
/// (`d2_gs::system_error::system_error_key`; `expansion` selects the Baal variants), `detail` as the fallback.
pub fn system_error(code: u32, expansion: bool, detail: &str) -> String {
    encode(d2_gs::system_error::system_error_key(code, expansion), &[], detail)
}

/// Resolves one encoded notice in the installed text; other text is unchanged.
#[cfg_attr(not(d2r_world_host), allow(dead_code))]
pub fn localize_text(assets: &d2r_ui::assets::Assets, text: &str) -> String {
    resolve(text, |k| installed(assets, k))
}

/// Resolves the notices of one reply (errors, closes and chat error / info lines).
pub fn localize(assets: &d2r_ui::assets::Assets, reply: Reply) -> Reply {
    let res = |s: String| resolve(&s, |k| installed(assets, k));
    match reply {
        Reply::Error(s) => Reply::Error(res(s)),
        Reply::Closed(s, cause) => Reply::Closed(res(s), cause),
        Reply::Chat(lines) => Reply::Chat(
            lines
                .into_iter()
                .map(|l| match l {
                    ChatLine::Error(s) => ChatLine::Error(res(s)),
                    ChatLine::Info(s) => ChatLine::Info(res(s)),
                    other => other,
                })
                .collect(),
        ),
        other => other,
    }
}

/// A typed friends command that changes the list: `/f`, `/friend` or `/friends` with add, remove, promote or demote
/// (the verbs of realmd `friendcmd.zig` and PvPGN `_handle_friends_command`, open-source server code).
pub fn changes_friends(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let root = words.next().unwrap_or_default().to_ascii_lowercase();
    let verb = words.next().unwrap_or_default().to_ascii_lowercase();
    matches!(root.as_str(), "/f" | "/friend" | "/friends")
        && matches!(verb.as_str(), "a" | "add" | "r" | "remove" | "del" | "delete" | "p" | "promote" | "d" | "demote")
        && words.next().is_some()
}

/// Shown when a realm game server ends the session without a player exit or a server reason (D8: the player rejoins).
pub const GAME_SERVER_ENDED_NOTICE: &str = "Game server session ended; your character was saved. You can rejoin or create a new game.";
/// Shown when the node closes a ticketed QUIC join stream after the preface and before its proof challenge.
pub const TICKET_REFUSED_NOTICE: &str = "Join ticket expired or was refused by the game server \u{2014} please try joining again.";

/// The notice of a failed realm QUIC join (a ticket, the proof or the identity refusal), `None` for any other error.
pub(crate) fn quic_logon_notice(error: &std::io::Error) -> Option<String> {
    use crate::realm_proof::TicketJoinError;
    use std::io::ErrorKind;
    match crate::realm_proof::ticket_join_error(error) {
        Some(TicketJoinError::Refused) => Some(TICKET_REFUSED_NOTICE.to_owned()),
        Some(TicketJoinError::Invalid | TicketJoinError::NeedsProof) => Some(error.to_string()),
        // The proof's own rejection text (`format_proof_rejection`) already says what to do.
        // Transport-level QUIC alerts (`"QUIC connection: ..."`, including TLS/certificate
        // verification failures) fall through to `realm_logon_error_notice`.
        None => {
            if matches!(error.kind(), ErrorKind::PermissionDenied | ErrorKind::Unsupported | ErrorKind::WouldBlock) {
                let message = error.to_string();
                (!message.starts_with("QUIC connection:")).then_some(message)
            } else {
                None
            }
        }
    }
}

/// True when `error` is the game connection itself ending (a disconnect, reset, abort or timeout), not a protocol fault.
pub(crate) fn is_transport_loss(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, NotConnected, TimedOut, UnexpectedEof};
    matches!(error.kind(), UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe | NotConnected | TimedOut)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friend_commands_that_change_the_list() {
        assert!(changes_friends("/f p Bob") && changes_friends("/Friends demote bob") && changes_friends("/f a x"));
        assert!(!changes_friends("/f l") && !changes_friends("/f m hello") && !changes_friends("/f p") && !changes_friends("/fp Bob"));
        assert!(!changes_friends("/w Bob hi") && !changes_friends("hello /f p Bob"));
    }

    fn lookup(k: &str) -> Option<String> {
        match k {
            "stritsgonesomakeanewone" => Some("The character '%s' has not been used for over 3 months and has expired.".into()),
            "strmptoomanyplayers" => Some("Game is Full.".into()),
            "StreamOpenFailureAlert" => Some("Failed to join channel: %s".into()),
            _ => None,
        }
    }

    #[test]
    fn codes_take_their_keys() {
        let key = |step, code, expansion| key_for(step, code, &Subject { expansion, ..Subject::default() });
        assert_eq!(key("game join", 0x2b, false), Some("strmptoomanyplayers"));
        assert_eq!(key("game join", 0x73, false), Some("strgamefailillegaljoinD"));
        assert_eq!(key("game join", 0x73, true), Some("strgamefailillegaljoinXD"));
        assert_eq!(key("game join", 0x74, true), Some("strgamefailillegaljoinXE"));
        assert_eq!(key("game creation", 0x6e, false), Some("strgamefailillegaljoinA"));
        assert_eq!(key("character deletion", 0x49, false), Some("strCharacterDoesNotExist"));
        assert_eq!(key("realm startup", 0x0c, false), Some("strBnetRealmsdown"));
        assert_eq!(key("character creation", 0x15, false), None);
        assert_eq!(key("game join", 0x14, false), None);
    }

    #[test]
    fn notices_resolve_with_arguments_or_fall_back() {
        let e = RealmError::Refused { step: "character logon", code: 0x7b, info: None };
        let n = notice(&e, &Subject { name: Some("Oldsorc".into()), expansion: true, ..Subject::default() });
        assert!(n.starts_with(MARK));
        assert_eq!(resolve(&n, lookup), "The character 'Oldsorc' has not been used for over 3 months and has expired.");
        // without the key the former English text stays
        assert_eq!(resolve(&n, |_| None), describe(&e));
        let full = RealmError::Refused { step: "game join", code: 0x2b, info: None };
        assert_eq!(resolve(&notice(&full, &Subject::default()), lookup), "Game is Full.");
        // a code without a key is the plain former text
        let odd = RealmError::Refused { step: "game join", code: 0x99, info: None };
        assert_eq!(notice(&odd, &Subject::default()), describe(&odd));
        assert_eq!(resolve("plain", lookup), "plain");
        let Some(ChatLine::Error(line)) = channel_refused(ev::CHANNEL_FULL, "Op Test") else { panic!() };
        assert_eq!(resolve(&line, lookup), "Failed to join channel: Op Test");
        assert_eq!(resolve(&line, |_| None), "The channel Op Test is full.");
        assert!(channel_refused(ev::TALK, "x").is_none());
    }

    #[test]
    fn native_gateway_rotw_refusals_map_to_rotw_unavailable_only_when_rotw_off() {
        let cases = [
            ("game join", r::LOGON_FAILED, Subject::default()),
            ("game creation", r::LOGON_FAILED, Subject::default()),
            ("character upgrade", r::LOGON_FAILED, Subject { expansion: true, ..Subject::default() }),
            ("character upgrade", r::CHAR_NOT_FOUND, Subject { expansion: true, ..Subject::default() }),
            ("character creation", r::CHAR_INVALID_NAME, Subject { class: Some(7), ..Subject::default() }),
        ];
        for (step, code, subject) in cases {
            let err = RealmError::Refused { step, code, info: None };
            assert_eq!(
                notice_with_mode(&err, &subject, true, false),
                crate::ruleset::ROTW_UNAVAILABLE,
                "native + RotW off must map ({step}, 0x{code:x}) to ROTW_UNAVAILABLE"
            );
            assert_ne!(
                notice_with_mode(&err, &subject, true, true),
                crate::ruleset::ROTW_UNAVAILABLE,
                "native + RotW on must keep standard notice for ({step}, 0x{code:x})"
            );
            assert_ne!(
                notice_with_mode(&err, &subject, false, false),
                crate::ruleset::ROTW_UNAVAILABLE,
                "legacy realm must keep standard notice for ({step}, 0x{code:x})"
            );
        }
        // Classic character creation invalid-name and Classic upgrade not-found keep normal notices.
        let invalid_sorc = RealmError::Refused { step: "character creation", code: r::CHAR_INVALID_NAME, info: None };
        assert_ne!(
            notice_with_mode(&invalid_sorc, &Subject { class: Some(1), ..Subject::default() }, true, false),
            crate::ruleset::ROTW_UNAVAILABLE
        );
        let missing_classic = RealmError::Refused { step: "character upgrade", code: r::CHAR_NOT_FOUND, info: None };
        assert_ne!(
            notice_with_mode(&missing_classic, &Subject { expansion: false, ..Subject::default() }, true, false),
            crate::ruleset::ROTW_UNAVAILABLE
        );
    }

    /// Every key of [`key_for`] and the loss texts exist in the installed string tables, with as many `%s` / `%d`
    /// slots as the notice passes.
    #[test]
    #[ignore = "reads the installed string tables (D2R_GAME_FILES); CPU only"]
    fn installed_keys_exist() {
        let files = d2r_assets::gamefiles::require();
        let mut table = std::collections::HashMap::new();
        for f in ["ui.json", "bnet.json"] {
            let bytes = files.read(&format!("data/local/lng/strings/{f}")).unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            let rows: Vec<serde_json::Value> = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap();
            for row in rows {
                if let (Some(k), Some(v)) = (row["Key"].as_str(), row["enUS"].as_str()) {
                    table.insert(k.to_string(), v.to_string());
                }
            }
        }
        let slots = |k: &str| table.get(k).map(|v| v.matches("%s").count() + v.matches("%d").count());
        let mut keys: Vec<(&str, usize)> = vec![("strBnetConnectionLost", 0), ("strBnetNotResponding", 0), ("strdiconfrombnet", 0)];
        let steps = ["game join", "game creation", "character creation", "character logon", "character deletion", "character upgrade", "realm startup", "realm logon", "join channel"];
        for step in steps {
            for code in (0..0x100).chain([0x8000_0001]) {
                for expansion in [false, true] {
                    for ladder in [Some(false), Some(true)] {
                        if let Some(k) = key_for(step, code, &Subject { expansion, ladder, ..Subject::default() }) {
                            let args = usize::from(k == "stritsgonesomakeanewone" || k == "StreamOpenFailureAlert");
                            keys.push((k, args));
                        }
                    }
                }
            }
        }
        keys.sort();
        keys.dedup();
        for (k, args) in &keys {
            assert_eq!(slots(k), Some(*args), "{k}");
        }
        println!("refusals: {} installed keys checked", keys.len());
    }

    #[test]
    fn quic_join_errors_take_the_ticket_notices_and_other_errors_stay_unclassified() {
        use crate::realm_proof::TicketJoinError;
        use std::io::{Error, ErrorKind};
        let typed = |kind, why| Error::new(kind, why);
        assert_eq!(quic_logon_notice(&typed(ErrorKind::UnexpectedEof, TicketJoinError::Refused)).as_deref(), Some(TICKET_REFUSED_NOTICE));
        let proof = typed(ErrorKind::InvalidInput, TicketJoinError::NeedsProof);
        assert_eq!(quic_logon_notice(&proof).as_deref(), Some("a join ticket needs the realm proof; drop --no-realm-proof"));
        assert!(quic_logon_notice(&typed(ErrorKind::InvalidInput, TicketJoinError::Invalid)).unwrap().contains("1014 bytes"));
        // a proof or identity refusal keeps the server's own reason
        for kind in [ErrorKind::PermissionDenied, ErrorKind::Unsupported, ErrorKind::WouldBlock] {
            assert_eq!(quic_logon_notice(&Error::new(kind, "no entitlement")).as_deref(), Some("no entitlement"));
        }
        // transport faults, QUIC TLS alerts, and 0xB4 refusals are not ticket/proof errors
        for kind in [ErrorKind::TimedOut, ErrorKind::ConnectionRefused, ErrorKind::UnexpectedEof] {
            assert_eq!(quic_logon_notice(&Error::new(kind, "x")), None);
        }
        assert_eq!(
            quic_logon_notice(&Error::new(
                ErrorKind::PermissionDenied,
                "QUIC connection: the cryptographic handshake failed: error 42: invalid peer certificate: ApplicationVerificationFailure",
            )),
            None,
        );
    }

    #[test]
    fn transport_loss_covers_disconnects_and_not_protocol_faults() {
        use std::io::{Error, ErrorKind};
        for kind in [ErrorKind::UnexpectedEof, ErrorKind::ConnectionReset, ErrorKind::ConnectionAborted, ErrorKind::BrokenPipe, ErrorKind::TimedOut] {
            assert!(is_transport_loss(&Error::new(kind, "quinn")), "{kind:?}");
        }
        for kind in [ErrorKind::InvalidData, ErrorKind::PermissionDenied, ErrorKind::ConnectionRefused] {
            assert!(!is_transport_loss(&Error::new(kind, "x")), "{kind:?}");
        }
    }
}
