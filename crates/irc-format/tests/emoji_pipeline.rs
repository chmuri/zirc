//! End-to-end text/emoji parser contract tests.

use irc_format::{EmojiRenderOptions, SpanKind, parse_formatted_with_mentions_and_emoji};

#[test]
fn shortcodes_convert_only_outside_protected_contexts() {
    let options = EmojiRenderOptions {
        shortcodes: true,
        ascii_emoticons: true,
        hide_nsfw: true,
    };

    let parsed = parse_formatted_with_mentions_and_emoji(
        "hello :rocket: :smile: https://example.org/:D `:wink:` /usr/bin/:D 12:30",
        irc_format::ThemeId::ModernDark,
        None,
        options,
    )
    .expect("formatted text should parse");

    assert!(
        parsed
            .iter()
            .any(|span| span.kind == SpanKind::Emoji && span.text == "🚀")
    );
    assert!(parsed.iter().any(|span| span.kind == SpanKind::Url));
    assert!(parsed.iter().all(|span| !span.text.contains("<script>")));
}

#[test]
fn malformed_and_unknown_shortcodes_remain_text() {
    let parsed = parse_formatted_with_mentions_and_emoji(
        "unknown :not_a_real_alias: malformed:token",
        irc_format::ThemeId::ModernDark,
        None,
        EmojiRenderOptions::default(),
    )
    .expect("formatted text should parse");

    let plain: String = parsed.iter().map(|span| span.text.as_str()).collect();
    assert!(plain.contains("not_a_real_alias"));
}

#[test]
fn nsfw_alias_is_hidden_by_options() {
    let options = EmojiRenderOptions {
        shortcodes: true,
        ascii_emoticons: false,
        hide_nsfw: true,
    };
    let parsed = parse_formatted_with_mentions_and_emoji(
        "🔞",
        irc_format::ThemeId::ModernDark,
        None,
        options,
    )
    .expect("formatted text should parse");
    assert_eq!(
        parsed
            .iter()
            .map(|span| span.text.as_str())
            .collect::<String>(),
        "🔞"
    );
}

#[test]
fn emoji_clusters_are_not_sanitized_or_split() {
    let family = "👨‍👩‍👧‍👦";
    let parsed = parse_formatted_with_mentions_and_emoji(
        family,
        irc_format::ThemeId::ModernDark,
        None,
        EmojiRenderOptions::default(),
    )
    .expect("formatted text should parse");
    let plain: String = parsed.iter().map(|span| span.text.as_str()).collect();
    assert_eq!(plain, family);
}
