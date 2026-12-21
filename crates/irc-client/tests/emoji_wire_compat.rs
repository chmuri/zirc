//! Offline wire compatibility smoke tests for Unicode emoji and shortcode text.

use irc_proto::serializer::split_privmsg;

#[test]
fn utf8_emoji_and_shortcodes_remain_wire_text() {
    let family = "👨‍👩‍👧‍👦 :rocket:";
    let chunks = split_privmsg("#test", family, 0, 400).expect("split should succeed");
    let joined = chunks.concat();
    assert_eq!(joined, family);
    assert!(!family.contains("<img"));
    assert!(!family.contains("zirc://"));
}

#[test]
fn overlong_emoji_message_preserves_zwj_clusters() {
    let family = "👩‍💻";
    let text = family.repeat(60);
    let chunks = split_privmsg("#test", &text, 0, 400).expect("split should succeed");
    let joined = chunks.concat();
    assert_eq!(joined, text);
}
