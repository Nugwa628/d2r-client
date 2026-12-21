//! Route typed chat lines in this order.
//!
//! 1. `/fps`, `/framerate`, `/nopickup` and `soundchaosdebug` (whole line, any case) are client commands.
//! 2. Classify the prefix.
//!    - a line starting with `/` is a command (type 3);
//!    - `!text` is overhead text: C2S 0x14 type 0 with the text after `!`;
//!    - `@name text` is a whisper: C2S 0x15 type 2 to the name as typed. The name is the first word (under 0x32
//!      bytes) and the text follows one space. Without text after the name the line is sent as said text.
//! 3. `/ignorepersist`, `/ignore `, `/squelch `, `/unignore `, `/unsquelch `, `/filtermsg ` and `/unfiltermsg ` (line
//!    start, any case) are client commands.
//! 4. A command line: `/msg`, `/m`, `/whisper` and `/w` (followed by a space or the end) take a name and a text.
//!    - Fewer than three words trigger a usage hint.
//!    - A name in the game's roster (any case) sends C2S 0x15 type 2 to the name as typed.
//!    - Any other name, `/help`, `/?` and every other command line go to the realm's chat command callback. That
//!      is not a D2GS message.
//! 5. Any other line is said text: C2S 0x15 type 1.
//!
//! Client commands and realm commands are returned for their owners. Their effects are UNRESOLVED here: the ignore
//! list, the frame rate display, the item pickup toggle, and the realm chat command path.

use super::commands::{ChatMessage, ChatName, Refusal, WireCommand};

/// What one typed line does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatLine {
    /// A D2GS chat message.
    Send(WireCommand),
    /// A command the client handles itself (step 1 and 3); the line as typed.
    Client(String),
    /// A line for the realm's chat command callback (step 4); for a whisper the original rebuilds it as
    /// "<command> <name> <text>".
    Realm(String),
    /// The local usage line of a whisper command without a name or a text (step 4).
    Usage(String),
    /// Nothing to send (an empty line).
    Nothing,
}

const CLIENT_LINES: [&str; 4] = ["/fps", "/framerate", "/nopickup", "soundchaosdebug"];
const CLIENT_PREFIXES: [&str; 7] = ["/ignorepersist", "/ignore ", "/squelch ", "/unignore ", "/unsquelch ", "/filtermsg ", "/unfiltermsg "];
const WHISPER_COMMANDS: [&str; 4] = ["/msg", "/m", "/whisper", "/w"];
const SERVER_DEV_COMMANDS: [&str; 9] = [
    "/devhelp", "/debug", "/god", "/godmode", "/gold", "/heal", "/level", "/respec", "/killall",
];

/// Enable interactive client slash commands (`/fps`, `/nopickup`, `/r`, `/help`,
/// in-game whisper usage notices). `D2R_CHAT_COMMANDS=0` disables.
pub fn chat_commands_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CHAT_COMMANDS").map_or(true, |v| v.trim() != "0"))
}

/// Parsed `/players` monster difficulty scaling target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayersScaling {
    /// Automatic scaling matching actual player count (`/players auto`, `/players 0`, `/players reset`).
    Auto,
    /// Custom player-count scaling (`1..=8`).
    Custom(u8),
}

impl PlayersScaling {
    /// Canonical 1.14d chat command text sent over D2GS C2S `0x15` (`WireCommand::Say`).
    pub fn chat_command_text(self) -> &'static str {
        match self {
            Self::Auto => "/players auto",
            Self::Custom(1) => "/players 1",
            Self::Custom(2) => "/players 2",
            Self::Custom(3) => "/players 3",
            Self::Custom(4) => "/players 4",
            Self::Custom(5) => "/players 5",
            Self::Custom(6) => "/players 6",
            Self::Custom(7) => "/players 7",
            Self::Custom(8) => "/players 8",
            Self::Custom(_) => "/players 1",
        }
    }

    /// Encode as a 1.14d D2GS `0x15` chat `Say` command.
    pub fn wire_chat_command(self) -> WireCommand {
        let text = ChatMessage::new(self.chat_command_text())
            .expect("canonical /players command is valid ASCII within chat limit");
        WireCommand::Say { text }
    }

    /// Custom player count (`1..=8`), or `None` when automatic scaling is active.
    pub fn custom_count(self) -> Option<u8> {
        match self {
            Self::Auto => None,
            Self::Custom(n) if (1..=8).contains(&n) => Some(n),
            Self::Custom(_) => None,
        }
    }

    /// Local status notice shown when switching difficulty scaling.
    pub fn notice_text(self) -> String {
        match self {
            Self::Auto => "Difficulty scaling set to automatic (match actual player count).".into(),
            Self::Custom(1) => "Difficulty scaling set to 1 player.".into(),
            Self::Custom(n) => format!("Difficulty scaling set to {n} players."),
        }
    }
}

/// Classification of a typed `/players` slash command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayersCommand {
    Set(PlayersScaling),
    Usage,
    Invalid,
}

pub const PLAYERS_USAGE: &str = "Correct usage: /players <1-8|auto|0|reset>";
pub const PLAYERS_INVALID: &str = "Invalid player scaling. Use /players <1-8|auto|0|reset>.";

/// Parse `/players <1..8>`, `/players1`..`/players8`, `/players auto`, `/players 0`, `/players reset`,
/// and reject missing/out-of-range/malformed arguments cleanly.
pub fn parse_players_command(typed: &str) -> Option<PlayersCommand> {
    let line = typed.trim_start_matches(' ');
    const CMD: &str = "/players";
    if !starts_with_ignore_case(line, CMD) {
        return None;
    }
    let tail = &line[CMD.len()..];
    if tail.is_empty() {
        return Some(PlayersCommand::Usage);
    }
    let first = tail.as_bytes()[0];
    let arg = if first == b' ' || first == b'\t' {
        let trimmed = tail.trim();
        if trimmed.is_empty() {
            return Some(PlayersCommand::Usage);
        }
        trimmed
    } else if tail.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        tail
    } else {
        return None;
    };
    if arg.eq_ignore_ascii_case("auto") || arg.eq_ignore_ascii_case("reset") || arg == "0" {
        return Some(PlayersCommand::Set(PlayersScaling::Auto));
    }
    if let Ok(n) = arg.parse::<u8>() {
        if (1..=8).contains(&n) {
            return Some(PlayersCommand::Set(PlayersScaling::Custom(n)));
        }
    }
    Some(PlayersCommand::Invalid)
}

/// Parsed local client slash commands handled directly by the presentation/HUD layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientCommand {
    ToggleFps,
    ToggleNoPickup,
    Help,
    Reply { text: String },
    ReplyUsage,
    SetPlayers(PlayersScaling),
    PlayersUsage,
    PlayersInvalid,
}

/// Recognize local slash commands (`/fps`, `/framerate`, `/nopickup`, `/help`, `/?`, `/r`, `/reply`, `/players`).
pub fn parse_client_command(typed: &str) -> Option<ClientCommand> {
    let line = typed.trim_start_matches(' ');
    if line.is_empty() {
        return None;
    }
    if line.eq_ignore_ascii_case("/fps") || line.eq_ignore_ascii_case("/framerate") {
        return Some(ClientCommand::ToggleFps);
    }
    if line.eq_ignore_ascii_case("/nopickup") {
        return Some(ClientCommand::ToggleNoPickup);
    }
    if line.eq_ignore_ascii_case("/help") || line == "/?" {
        return Some(ClientCommand::Help);
    }
    if let Some(players) = parse_players_command(line) {
        return Some(match players {
            PlayersCommand::Set(scaling) => ClientCommand::SetPlayers(scaling),
            PlayersCommand::Usage => ClientCommand::PlayersUsage,
            PlayersCommand::Invalid => ClientCommand::PlayersInvalid,
        });
    }
    for cmd in ["/reply", "/r"] {
        if starts_with_ignore_case(line, cmd) && matches!(line.as_bytes().get(cmd.len()), None | Some(b' ')) {
            let body = line[cmd.len()..].trim_start_matches(' ');
            return if body.is_empty() {
                Some(ClientCommand::ReplyUsage)
            } else {
                Some(ClientCommand::Reply { text: body.to_string() })
            };
        }
    }
    None
}
/// An `@` name this long or longer does not qualify as a whisper.
const MAX_AT_NAME: usize = 0x32;

fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn is_server_dev_command(line: &str) -> bool {
    let Some(token) = line.split_ascii_whitespace().next() else {
        return false;
    };
    SERVER_DEV_COMMANDS.iter().any(|cmd| token.eq_ignore_ascii_case(cmd))
}

/// The line typed into the chat box (the caller trims nothing). `in_roster` tells whether a name (any case) is a
/// player of the game's roster.
pub fn parse_line(typed: &str, in_roster: impl Fn(&str) -> bool) -> Result<ChatLine, Refusal> {
    // Skip leading spaces.
    let line = typed.trim_start_matches(' ');
    if line.is_empty() {
        return Ok(ChatLine::Nothing);
    }
    if CLIENT_LINES.iter().any(|c| line.eq_ignore_ascii_case(c)) {
        return Ok(ChatLine::Client(line.to_string()));
    }
    // Classify the prefix.
    if line.starts_with('/') {
        if CLIENT_PREFIXES.iter().any(|c| starts_with_ignore_case(line, c)) {
            return Ok(ChatLine::Client(line.to_string()));
        }
        return command_line(line, in_roster);
    }
    if let Some(text) = line.strip_prefix('!').filter(|t| !t.is_empty()) {
        if CLIENT_PREFIXES.iter().any(|c| starts_with_ignore_case(text, c)) {
            return Ok(ChatLine::Client(text.to_string()));
        }
        return Ok(ChatLine::Send(WireCommand::Overhead { text: ChatMessage::new(text)? }));
    }
    if let Some(rest) = line.strip_prefix('@').filter(|t| !t.is_empty()) {
        if let Some((name, text)) = rest.split_once(' ') {
            if !name.is_empty() && !text.is_empty() && name.len() < MAX_AT_NAME {
                if CLIENT_PREFIXES.iter().any(|c| starts_with_ignore_case(text, c)) {
                    return Ok(ChatLine::Client(text.to_string()));
                }
                return Ok(ChatLine::Send(WireCommand::Whisper { to: ChatName::new(name)?, text: ChatMessage::new(text)? }));
            }
        }
    }
    Ok(ChatLine::Send(WireCommand::Say { text: ChatMessage::new(line)? }))
}

/// Step 4: a line starting with `/`.
fn command_line(line: &str, in_roster: impl Fn(&str) -> bool) -> Result<ChatLine, Refusal> {
    if let Some(players) = parse_players_command(line) {
        return Ok(match players {
            PlayersCommand::Set(scaling) => ChatLine::Send(scaling.wire_chat_command()),
            PlayersCommand::Usage => ChatLine::Usage(PLAYERS_USAGE.into()),
            PlayersCommand::Invalid => ChatLine::Usage(PLAYERS_INVALID.into()),
        });
    }
    if is_server_dev_command(line) {
        return Ok(ChatLine::Send(WireCommand::Say { text: ChatMessage::new(line)? }));
    }
    for command in WHISPER_COMMANDS {
        if !starts_with_ignore_case(line, command) || !matches!(line.as_bytes().get(command.len()), None | Some(b' ')) {
            continue;
        }
        // Consume the target before taking the rest of the line as the message.
        let arguments = line[command.len()..].trim_start_matches(' ');
        let whisper = arguments
            .split_once(' ')
            .map(|(name, text)| (name, text.trim_start_matches(' ')))
            .filter(|(_, text)| !text.is_empty());
        let Some((name, text)) = whisper else {
            return Ok(ChatLine::Usage(format!("<BattleNet>: Correct usage is: {command} (name) (message)")));
        };
        if in_roster(name) {
            return Ok(ChatLine::Send(WireCommand::Whisper { to: ChatName::new(name)?, text: ChatMessage::new(text)? }));
        }
        return Ok(ChatLine::Realm(format!("{command} {name} {text}")));
    }
    Ok(ChatLine::Realm(line.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roster(name: &str) -> bool {
        name.eq_ignore_ascii_case("CapDuoB")
    }

    fn send(line: &str) -> WireCommand {
        match parse_line(line, roster) {
            Ok(ChatLine::Send(c)) => c,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn wire_chat_lines_follow_the_classic_parser() {
        let say = |t: &str| WireCommand::Say { text: ChatMessage::new(t).unwrap() };
        let whisper = |n: &str, t: &str| WireCommand::Whisper { to: ChatName::new(n).unwrap(), text: ChatMessage::new(t).unwrap() };
        assert_eq!(send("hello there"), say("hello there"));
        assert_eq!(send("   hello"), say("hello"));
        assert_eq!(send("!look up"), WireCommand::Overhead { text: ChatMessage::new("look up").unwrap() });
        assert_eq!(send("!"), say("!"));
        assert_eq!(send("@anyone hi you"), whisper("anyone", "hi you"));
        assert_eq!(send("@anyone"), say("@anyone"));
        assert_eq!(send("@anyone "), say("@anyone "));
        // `/w` to a roster player: the name as typed.
        assert_eq!(send("/w capduob  hi  there"), whisper("capduob", "hi  there"));
        assert_eq!(send("/MSG CapDuoB yo"), whisper("CapDuoB", "yo"));
        assert_eq!(parse_line("/w Stranger hi", roster), Ok(ChatLine::Realm("/w Stranger hi".into())));
        assert_eq!(parse_line("/whisper CapDuoB", roster), Ok(ChatLine::Usage("<BattleNet>: Correct usage is: /whisper (name) (message)".into())));
        assert_eq!(parse_line("/wx CapDuoB hi", roster), Ok(ChatLine::Realm("/wx CapDuoB hi".into())));
        assert_eq!(parse_line("/help", roster), Ok(ChatLine::Realm("/help".into())));
        assert_eq!(parse_line("/FPS", roster), Ok(ChatLine::Client("/FPS".into())));
        assert_eq!(parse_line("/ignore CapDuoB", roster), Ok(ChatLine::Client("/ignore CapDuoB".into())));
        assert_eq!(parse_line("", roster), Ok(ChatLine::Nothing));
        assert_eq!(parse_line("   ", roster), Ok(ChatLine::Nothing));
        assert_eq!(parse_line(&"x".repeat(256), roster), Err(Refusal::TextTooLong(256)));
    }

    #[test]
    fn whisper_body_follows_explicit_target_token() {
        let cases = [
            ("/whisper hi hello", "hi", "hello"),
            ("   /WHISPER   HI   hello  hi  ", "HI", "hello  hi  "),
            ("/msg msg first   second ", "msg", "first   second "),
            ("/m M \t hi  ", "M", "\t hi  "),
            ("/W W  hi", "W", "hi"),
        ];
        for (line, target, body) in cases {
            assert_eq!(
                parse_line(line, |name| name.eq_ignore_ascii_case(target)),
                Ok(ChatLine::Send(WireCommand::Whisper {
                    to: ChatName::new(target).unwrap(),
                    text: ChatMessage::new(body).unwrap(),
                })),
                "{line:?}"
            );
        }
    }

    #[test]
    fn whisper_routing_and_usage_follow_consumed_tokens() {
        assert_eq!(
            parse_line("/Whisper   hi   hello  hi  ", |_| false),
            Ok(ChatLine::Realm("/whisper hi hello  hi  ".into()))
        );
        assert_eq!(
            parse_line("/m Stranger   one  two ", roster),
            Ok(ChatLine::Realm("/m Stranger one  two ".into()))
        );
        for (line, alias) in [("/whisper hi  ", "/whisper"), ("/w  ", "/w"), ("/M", "/m")] {
            assert_eq!(
                parse_line(line, |_| panic!("incomplete whisper must not query the roster")),
                Ok(ChatLine::Usage(format!("<BattleNet>: Correct usage is: {alias} (name) (message)"))),
                "{line:?}"
            );
        }
        let other = "/w\thi hello";
        assert_eq!(parse_line(other, roster), Ok(ChatLine::Realm(other.into())));
    }

    #[test]
    fn client_slash_commands_parse_fps_nopickup_help_and_reply() {
        assert_eq!(parse_client_command("/fps"), Some(ClientCommand::ToggleFps));
        assert_eq!(parse_client_command("  /FrameRate"), Some(ClientCommand::ToggleFps));
        assert_eq!(parse_client_command("/nopickup"), Some(ClientCommand::ToggleNoPickup));
        assert_eq!(parse_client_command("/help"), Some(ClientCommand::Help));
        assert_eq!(parse_client_command("/?"), Some(ClientCommand::Help));
        assert_eq!(parse_client_command("/r hello there"), Some(ClientCommand::Reply { text: "hello there".into() }));
        assert_eq!(parse_client_command("/reply   on my way"), Some(ClientCommand::Reply { text: "on my way".into() }));
        assert_eq!(parse_client_command("/r"), Some(ClientCommand::ReplyUsage));
        assert_eq!(parse_client_command("/r   "), Some(ClientCommand::ReplyUsage));
        assert_eq!(parse_client_command("/ring hello"), None);
        assert_eq!(parse_client_command("hello"), None);
    }

    #[test]
    fn players_command_parses_custom_auto_reset_zero_and_invalid_inputs() {
        for n in 1u8..=8 {
            let spaced = format!("/players {n}");
            let compact = format!("/players{n}");
            let upper = format!("  /PLAYERS   {n}  ");
            for input in [&spaced, &compact, &upper] {
                assert_eq!(
                    parse_players_command(input),
                    Some(PlayersCommand::Set(PlayersScaling::Custom(n))),
                    "{input:?}"
                );
                assert_eq!(
                    parse_client_command(input),
                    Some(ClientCommand::SetPlayers(PlayersScaling::Custom(n))),
                    "{input:?}"
                );
                assert_eq!(
                    parse_line(input, roster),
                    Ok(ChatLine::Send(WireCommand::Say {
                        text: ChatMessage::new(&format!("/players {n}")).unwrap(),
                    })),
                    "{input:?}"
                );
            }
            assert_eq!(PlayersScaling::Custom(n).custom_count(), Some(n));
        }

        for auto_input in ["/players auto", "/players AUTO", "/players 0", "/players0", "/players reset", "  /PLAYERS   ReSeT  "] {
            assert_eq!(
                parse_players_command(auto_input),
                Some(PlayersCommand::Set(PlayersScaling::Auto)),
                "{auto_input:?}"
            );
            assert_eq!(
                parse_client_command(auto_input),
                Some(ClientCommand::SetPlayers(PlayersScaling::Auto)),
                "{auto_input:?}"
            );
            assert_eq!(
                parse_line(auto_input, roster),
                Ok(ChatLine::Send(WireCommand::Say {
                    text: ChatMessage::new("/players auto").unwrap(),
                })),
                "{auto_input:?}"
            );
        }
        assert_eq!(PlayersScaling::Auto.custom_count(), None);

        for usage_input in ["/players", "/PLAYERS", "  /players   "] {
            assert_eq!(parse_players_command(usage_input), Some(PlayersCommand::Usage), "{usage_input:?}");
            assert_eq!(parse_client_command(usage_input), Some(ClientCommand::PlayersUsage), "{usage_input:?}");
            assert_eq!(parse_line(usage_input, roster), Ok(ChatLine::Usage(PLAYERS_USAGE.into())), "{usage_input:?}");
        }

        for bad_input in ["/players 9", "/players9", "/players 10", "/players -1", "/players abc", "/players 4 5"] {
            assert_eq!(parse_players_command(bad_input), Some(PlayersCommand::Invalid), "{bad_input:?}");
            assert_eq!(parse_client_command(bad_input), Some(ClientCommand::PlayersInvalid), "{bad_input:?}");
            assert_eq!(parse_line(bad_input, roster), Ok(ChatLine::Usage(PLAYERS_INVALID.into())), "{bad_input:?}");
        }

        assert_eq!(parse_players_command("/playerslist"), None);
        assert_eq!(parse_client_command("/playerslist"), None);
        assert_eq!(parse_line("/playerslist", roster), Ok(ChatLine::Realm("/playerslist".into())));
    }

    #[test]
    fn server_dev_slash_commands_route_to_game_server_say() {
        let say = |t: &str| Ok(ChatLine::Send(WireCommand::Say { text: ChatMessage::new(t).unwrap() }));
        for input in [
            "/devhelp",
            "/debug",
            "/god",
            "/god on",
            "/godmode",
            "/gold",
            "/gold 50000",
            "/heal",
            "/level 50",
            "/respec",
            "/killall",
            "/DEVHELP",
            "/DeBuG",
            "/GoD",
            "/GODMODE",
            "/GoLd 50000",
            "/HEAL",
            "/LEVEL 50",
            "/ReSpEc",
            "/KiLlAlL",
            "/gold\t50000",
            "/god   ",
        ] {
            assert_eq!(parse_client_command(input), None, "{input:?}");
            assert_eq!(parse_line(input, roster), say(input), "{input:?}");
        }
        assert_eq!(parse_line("  /gold 50000", roster), say("/gold 50000"));
        assert_eq!(
            parse_line(&format!("/gold {}", "9".repeat(256)), roster),
            Err(Refusal::TextTooLong(262))
        );

        for realm_cmd in [
            "/whois foo",
            "/f l",
            "/join op",
            "/foo",
            "/devhelper",
            "/debugger",
            "/gods",
            "/godmode2",
            "/golden 100",
            "/healer",
            "/levels 50",
            "/respecs",
            "/killallnow",
            "/w Stranger hi",
        ] {
            assert_eq!(parse_line(realm_cmd, roster), Ok(ChatLine::Realm(realm_cmd.into())), "{realm_cmd:?}");
        }

        assert_eq!(parse_line("/players 8", roster), say("/players 8"));
        assert_eq!(
            parse_line("/w CapDuoB hi", roster),
            Ok(ChatLine::Send(WireCommand::Whisper {
                to: ChatName::new("CapDuoB").unwrap(),
                text: ChatMessage::new("hi").unwrap(),
            }))
        );
        assert_eq!(parse_line("/fps", roster), Ok(ChatLine::Client("/fps".into())));
        assert_eq!(parse_line("/nopickup", roster), Ok(ChatLine::Client("/nopickup".into())));
    }

    #[test]
    fn global_chat_commands_route_to_realm_without_breaking_existing_commands() {
        for (input, expected) in [
            ("/g hello", "/g hello"),
            ("/global hello", "/global hello"),
            ("/all hello", "/all hello"),
            ("/global off", "/global off"),
            ("/global on", "/global on"),
            ("/g", "/g"),
            ("/g   ", "/g   "),
            ("  /G hi there", "/G hi there"),
            ("/GLOBAL OFF", "/GLOBAL OFF"),
            ("/ALL trade", "/ALL trade"),
        ] {
            assert_eq!(parse_client_command(input), None, "{input:?}");
            assert_eq!(parse_line(input, roster), Ok(ChatLine::Realm(expected.into())), "{input:?}");
        }

        assert_eq!(
            parse_line("/w CapDuoB hi", roster),
            Ok(ChatLine::Send(WireCommand::Whisper {
                to: ChatName::new("CapDuoB").unwrap(),
                text: ChatMessage::new("hi").unwrap(),
            }))
        );
        assert_eq!(parse_line("/w Stranger hi", roster), Ok(ChatLine::Realm("/w Stranger hi".into())));
        for cmd in ["/f l", "/whois foo", "/whoami", "/help", "/o igw"] {
            assert_eq!(parse_line(cmd, roster), Ok(ChatLine::Realm(cmd.into())), "{cmd:?}");
        }
        assert_eq!(parse_client_command("/help"), Some(ClientCommand::Help));
        assert_eq!(parse_line("/squelch CapDuoB", roster), Ok(ChatLine::Client("/squelch CapDuoB".into())));
        assert_eq!(parse_client_command("/fps"), Some(ClientCommand::ToggleFps));
        assert_eq!(parse_line("/fps", roster), Ok(ChatLine::Client("/fps".into())));
        assert_eq!(parse_client_command("/nopickup"), Some(ClientCommand::ToggleNoPickup));
        assert_eq!(parse_line("/nopickup", roster), Ok(ChatLine::Client("/nopickup".into())));
        assert_eq!(
            parse_client_command("/players 5"),
            Some(ClientCommand::SetPlayers(PlayersScaling::Custom(5)))
        );
        assert_eq!(
            parse_line("/players 5", roster),
            Ok(ChatLine::Send(WireCommand::Say {
                text: ChatMessage::new("/players 5").unwrap(),
            }))
        );
        assert_eq!(
            parse_client_command("/r on my way"),
            Some(ClientCommand::Reply { text: "on my way".into() })
        );
        assert_eq!(
            parse_line("/gold 100", roster),
            Ok(ChatLine::Send(WireCommand::Say {
                text: ChatMessage::new("/gold 100").unwrap(),
            }))
        );
    }
}
