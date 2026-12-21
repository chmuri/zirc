//! Offline validation of channel export output against the UI JSON frame validator.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use irc_core::Command;
use irc_core::export::{
    ExportFormat, escape_json_string, export_json, export_markdown, export_txt,
};
use irc_core::{CaseMapping, ChatMessageView, MessageKind, MsgId, NickKey};
use irc_core::{ChannelId, ServerId};
use irc_format::{SpanKind, TextSpan, TextStyle};
use irc_ui::json_codec::{decode_command_frame, validate_json_frame};

fn sample_messages() -> Vec<ChatMessageView> {
    let first = ChatMessageView {
        id: MsgId(1),
        server_msgid: Some("srv-1".to_owned()),
        timestamp_ms: 1_709_164_800_000,
        sender: "Alice".to_owned(),
        sender_key: NickKey::normalize("Alice", CaseMapping::Rfc1459),
        sender_prefix: None,
        coalesced: false,
        kind: MessageKind::Chat,
        system_event: None,
        system_detail: None,
        spans: vec![TextSpan {
            kind: SpanKind::Text,
            text: "quote \" slash \\ line\nbreak\t\u{0001}\u{2028}\u{2029} 😀 مرحبا".to_owned(),
            style: TextStyle {
                bold: true,
                ..TextStyle::default()
            },
        }],
        reply_to: Some("parent-1".to_owned()),
        avatar_data_uri: None,
        nick_color_hex: None,
        delivery: None,
    };
    let second = ChatMessageView {
        id: MsgId(2),
        server_msgid: None,
        timestamp_ms: 1_709_164_860_000,
        sender: "Bob *_[x]".to_owned(),
        sender_key: NickKey::normalize("Bob", CaseMapping::Rfc1459),
        sender_prefix: None,
        coalesced: false,
        kind: MessageKind::Action,
        system_event: None,
        system_detail: None,
        spans: vec![TextSpan {
            kind: SpanKind::Text,
            text: "waves `<tag>`".to_owned(),
            style: TextStyle {
                italic: true,
                ..TextStyle::default()
            },
        }],
        reply_to: None,
        avatar_data_uri: None,
        nick_color_hex: None,
        delivery: None,
    };
    vec![first, second]
}

#[test]
fn export_json_is_valid_within_frame_limits_and_prefixes() {
    let json = export_json(&sample_messages());
    assert!(
        validate_json_frame(&json).is_ok(),
        "export_json must be valid JSON: {json}"
    );
    assert!(json.len() <= 65_536);
    assert!(!json.contains('\u{2028}'));
    assert!(!json.contains('\u{2029}'));
    assert!(json.contains("\\u0001"));
    assert!(json.contains("quote \\\" slash"));
    assert!(json.contains("😀 مرحبا"));
    assert!(json.contains("\"message_count\":2"));
}

#[test]
fn escape_json_string_matches_expected_escapes() {
    assert_eq!(escape_json_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    assert_eq!(escape_json_string("\u{2028}\u{2029}"), "\"\\u2028\\u2029\"");
}

#[test]
fn export_txt_and_markdown_are_plain_utf8_without_secrets() {
    let messages = sample_messages();
    let txt = export_txt(&messages);
    assert!(txt.contains("<Alice> quote \" slash \\ line break"));
    assert!(txt.contains("2024-02-29T00:01:00Z * Bob *_[x] waves `<tag>`"));
    let md = export_markdown(&messages, Some("#rust_[pl]"));
    assert!(md.starts_with("# \\#rust\\_\\[pl\\]\n\n"));
    assert!(md.contains("**Alice** 00:00:"));
    assert!(md.contains("**Bob \\*\\_\\[x\\]** 00:01: *"));
    assert!(md.contains("\\<tag\\>"));
    assert_eq!(ExportFormat::parse("md"), Some(ExportFormat::Markdown));
}

#[test]
fn export_channel_command_decodes_and_validates() {
    let command = decode_command_frame(
        r#"{"type":"export_channel","payload":{"server_id":1,"channel_id":42,"format":"markdown"}}"#,
    )
    .expect("export_channel should decode");
    assert_eq!(
        command,
        Command::ExportChannel {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            format: ExportFormat::Markdown,
        }
    );
    assert!(
        decode_command_frame(
            r#"{"type":"export_channel","payload":{"server_id":1,"channel_id":42,"format":"pdf"}}"#
        )
        .is_err()
    );
}
