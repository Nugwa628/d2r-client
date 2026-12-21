use d2r_ui::frontend::chat::ChatLine;

/// Bit 31 of `SID_CHATEVENT.flags`, set exclusively by the gateway on global chat broadcasts.
pub(crate) const GLOBAL_CHAT_EVENT_FLAG: u32 = 0x8000_0000;

const GLOBAL_PREFIX: &str = "[Global] ";
const COLOR_TAG: &str = "|c00FFA500";
const COLOR_SENDER: &str = "|c00FFCC66";
const COLOR_BODY: &str = "|c00FFE8C0";

fn sanitize_global_text(input: &str) -> String {
    let mut out: Vec<char> = Vec::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_control() {
            continue;
        }
        if out.ends_with(&['\u{00ff}', 'c']) {
            out.truncate(out.len() - 2);
            continue;
        }
        if matches!(ch, 'r' | 'R') && out.last() == Some(&'|') {
            out.pop();
            continue;
        }
        if ch.is_ascii_hexdigit() && out.len() >= 9 {
            let start = out.len() - 9;
            if out[start] == '|'
                && matches!(out[start + 1], 'c' | 'C')
                && out[start + 2..].iter().all(char::is_ascii_hexdigit)
            {
                out.truncate(start);
                continue;
            }
        }
        out.push(ch);
    }
    while out.ends_with(&['\u{00ff}', 'c']) {
        out.truncate(out.len() - 2);
    }
    out.into_iter().collect()
}

pub(crate) fn format_global_chat_line(who: &str, text: &str) -> ChatLine {
    let clean_who = sanitize_global_text(who);
    let clean_who = clean_who.trim();
    let (raw_sender, raw_body) = if let Some(rest) = text.strip_prefix(GLOBAL_PREFIX) {
        if !clean_who.is_empty() {
            let prefix = format!("{clean_who}: ");
            if let Some(body) = rest.strip_prefix(&prefix) {
                (clean_who, body)
            } else if !who.is_empty() && who != clean_who {
                let raw_prefix = format!("{who}: ");
                (clean_who, rest.strip_prefix(&raw_prefix).unwrap_or(rest))
            } else {
                (clean_who, rest)
            }
        } else if let Some((parsed_who, parsed_body)) = rest.split_once(": ") {
            (parsed_who, parsed_body)
        } else {
            ("", rest)
        }
    } else {
        (clean_who, text)
    };
    let sender = sanitize_global_text(raw_sender);
    let sender = sender.trim();
    let body = sanitize_global_text(raw_body);
    if !sender.is_empty() {
        ChatLine::Broadcast(format!(
            "{COLOR_TAG}{GLOBAL_PREFIX}{COLOR_SENDER}{sender}: {COLOR_BODY}{body}"
        ))
    } else {
        ChatLine::Broadcast(format!("{COLOR_TAG}{GLOBAL_PREFIX}{COLOR_BODY}{body}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use d2r_ui::assets::Assets;
    use d2r_ui::frontend::chat;
    use d2r_ui::jsonc::{Profile, parse};

    fn synthetic_assets() -> Assets {
        let profile = Profile::from_value(
            parse(r#"{ "FontColorLightBlue": { "r": 100, "g": 180, "b": 255, "a": 255 } }"#)
                .unwrap(),
        );
        Assets::synthetic(profile, Vec::new(), HashMap::new())
    }

    #[test]
    fn formats_standard_and_punctuated_global_chat_lines() {
        assert_eq!(
            format_global_chat_line("Hero", "[Global] Hero: hello"),
            ChatLine::Broadcast("|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0hello".into())
        );
        assert_eq!(
            format_global_chat_line("Hero", "[Global] Hero: WTB: Shako | offer: Ist"),
            ChatLine::Broadcast(
                "|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0WTB: Shako | offer: Ist".into()
            )
        );
        assert_eq!(
            format_global_chat_line("Hero", "[Global] Hero: 200ed | 15ias"),
            ChatLine::Broadcast(
                "|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0200ed | 15ias".into()
            )
        );
    }

    #[test]
    fn strips_color_escapes_nested_escapes_and_control_chars() {
        assert_eq!(
            format_global_chat_line(
                "|c00FF0000Hero|r\r\n",
                "[Global] Hero: |c00FF0000red|r ÿc1hot ÿc;plum |Cff112233blue|R |c|r00FF0000nested ÿ|rc2x |c00\nFF0000split\t\0\u{1d}okÿc"
            ),
            ChatLine::Broadcast(
                "|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0red hot plum blue nested x splitok"
                    .into()
            )
        );
        assert_eq!(
            format_global_chat_line("|c00FF0000Hero|r", "[Global] |c00FF0000Hero|r: clean"),
            ChatLine::Broadcast("|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0clean".into())
        );
    }

    #[test]
    fn strips_nested_escapes_and_handles_large_input_in_linear_time() {
        for nested in [
            "|c|r00FF0000",
            "ÿ|rc8",
            "|cÿc100FF0000",
            "ÿÿc1c2",
            "|c00FF000ÿc10",
            "ÿc",
            "ÿ|rc",
        ] {
            assert_eq!(sanitize_global_text(nested), "", "{nested:?}");
        }

        let adversarial = format!("{}{}", "|".repeat(32_000), "r".repeat(32_000));
        assert_eq!(sanitize_global_text(&adversarial), "");
        assert_eq!(
            format_global_chat_line("Hero", &format!("[Global] Hero: {adversarial}")),
            ChatLine::Broadcast("|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0".into())
        );
    }

    #[test]
    fn handles_empty_who_and_unprefixed_fallbacks() {
        assert_eq!(
            format_global_chat_line("", "[Global] Hero: hello"),
            ChatLine::Broadcast("|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0hello".into())
        );
        assert_eq!(
            format_global_chat_line("", "[Global] system notice"),
            ChatLine::Broadcast("|c00FFA500[Global] |c00FFE8C0system notice".into())
        );
        assert_eq!(
            format_global_chat_line("", "[Global] |c00FF0000   |r: hello"),
            ChatLine::Broadcast("|c00FFA500[Global] |c00FFE8C0hello".into())
        );
        assert_eq!(
            format_global_chat_line("Hero", "plain without prefix"),
            ChatLine::Broadcast(
                "|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0plain without prefix".into()
            )
        );
    }

    #[test]
    fn renders_exact_global_rgb_runs_and_keeps_unflagged_broadcast_light_blue() {
        let assets = synthetic_assets();
        let line = format_global_chat_line("Hero", "[Global] Hero: WTB: Shako | offer: Ist");
        let runs = chat::runs(&assets, &line, [1.0; 4]);
        assert_eq!(
            runs,
            vec![
                ("[Global] ".to_owned(), [1.0, 165.0 / 255.0, 0.0, 1.0]),
                ("Hero: ".to_owned(), [1.0, 204.0 / 255.0, 102.0 / 255.0, 1.0]),
                (
                    "WTB: Shako | offer: Ist".to_owned(),
                    [1.0, 232.0 / 255.0, 192.0 / 255.0, 1.0],
                ),
            ]
        );

        let spoof = ChatLine::Broadcast("[Global] Hero: spoofed".into());
        assert_eq!(
            chat::runs(&assets, &spoof, [1.0; 4]),
            vec![(
                "[Global] Hero: spoofed".to_owned(),
                [100.0 / 255.0, 180.0 / 255.0, 1.0, 1.0],
            )]
        );
    }

    #[test]
    fn refusals_localize_never_rewrites_broadcast_lines() {
        let assets = synthetic_assets();
        let encoded = crate::realm_ui::refusals::encode("strwrongpassword", &[], "fallback");
        let reply = crate::realm_ui::worker::Reply::Chat(vec![ChatLine::Broadcast(encoded.clone())]);
        match crate::realm_ui::refusals::localize(&assets, reply) {
            crate::realm_ui::worker::Reply::Chat(lines) => {
                assert_eq!(lines, vec![ChatLine::Broadcast(encoded)]);
            }
            other => panic!("unexpected reply: {other:?}"),
        }
    }
}
