//! Offline unit tests for the frontend-to-engine JSON command decoder.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use irc_core::{
    ChannelId, Command, ConfigPatch, Event, EventBatch, MsgId, PrivacyPatch, QuickSwitchItem,
    QuickSwitchKind, SearchScope, ServerId, TypingState, UiStatePatch, UiStateSnapshot,
    UiWindowGeometry,
};
use irc_store::AppConfig;
use irc_ui::config_adapter::{SettingsMeta, to_ui_settings};
use irc_ui::json_codec::{
    DEFAULT_HISTORY_LIMIT, DEFAULT_QUICK_SWITCH_LIMIT, DEFAULT_SEARCH_LIMIT, JsonCodecError,
    MAX_JSON_BYTES, MAX_JSON_DEPTH, UiStateCommand, decode_command_frame, decode_ui_state_command,
    encode_event_batch_chunked, validate_json_frame,
};

#[allow(clippy::expect_used)]
fn decode(frame: &str) -> Command {
    decode_command_frame(frame).expect("frame should decode")
}

#[test]
fn decodes_send_message_and_reply() {
    let command = decode(
        r#"{"type":"send_message","payload":{"text":"hello world","reply_to":"msg-7","server_id":1,"channel_id":42}}"#,
    );
    assert_eq!(
        command,
        Command::SendMessage {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            text: "hello world".to_owned(),
            reply_to: Some("msg-7".to_owned()),
        }
    );

    let flat = decode(
        r#"{"type":"send_message","text":"hi","reply_to":null,"server_id":"2","channel_id":"9"}"#,
    );
    assert_eq!(
        flat,
        Command::SendMessage {
            server_id: ServerId(2),
            channel_id: ChannelId(9),
            text: "hi".to_owned(),
            reply_to: None,
        }
    );
}

#[test]
fn routes_slash_input_to_execute_slash_command() {
    let command = decode(
        r#"{"type":"send_message","payload":{"text":"/join #rust","reply_to":null,"server_id":1,"channel_id":3}}"#,
    );
    assert_eq!(
        command,
        Command::ExecuteSlashCommand {
            server_id: ServerId(1),
            channel_id: Some(ChannelId(3)),
            raw_input: "/join #rust".to_owned(),
        }
    );

    let global =
        decode(r#"{"type":"send_message","payload":{"text":"/nick alice2","server_id":1}}"#);
    assert_eq!(
        global,
        Command::ExecuteSlashCommand {
            server_id: ServerId(1),
            channel_id: None,
            raw_input: "/nick alice2".to_owned(),
        }
    );
}

#[test]
fn decodes_channel_and_server_selection() {
    assert_eq!(
        decode(r#"{"type":"select_channel","payload":{"server_id":1,"channel_id":42}}"#),
        Command::SetActiveChannel {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
        }
    );
    assert_eq!(
        decode(r#"{"type":"select_server","payload":{"server_id":"2"}}"#),
        Command::ConnectServer {
            server_id: ServerId(2),
        }
    );
    assert_eq!(
        decode(r#"{"type":"connect_server","payload":{"server_id":3}}"#),
        Command::ConnectServer {
            server_id: ServerId(3),
        }
    );
    assert_eq!(
        decode(r#"{"type":"disconnect_server","payload":{"server_id":3,"reason":"bye"}}"#),
        Command::DisconnectServer {
            server_id: ServerId(3),
            reason: Some("bye".to_owned()),
        }
    );
    assert_eq!(
        decode(r#"{"type":"disconnect_server","payload":{"server_id":3,"reason":null}}"#),
        Command::DisconnectServer {
            server_id: ServerId(3),
            reason: None,
        }
    );
}

#[test]
fn decodes_open_dm_and_part_channel() {
    assert_eq!(
        decode(r#"{"type":"open_dm","payload":{"server_id":1,"nick":"alice"}}"#),
        Command::JoinChannel {
            server_id: ServerId(1),
            name: "alice".to_owned(),
            key: None,
        }
    );
    assert_eq!(
        decode(
            r#"{"type":"part_channel","payload":{"server_id":1,"channel_id":42,"reason":null}}"#
        ),
        Command::PartChannel {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            reason: None,
        }
    );
}

#[test]
fn decodes_join_channel_link_commands() {
    assert_eq!(
        decode(r##"{"type":"join_channel","payload":{"name":"#rust","server_id":1}}"##),
        Command::JoinChannel {
            server_id: ServerId(1),
            name: "#rust".to_owned(),
            key: None,
        }
    );
    assert_eq!(
        decode(
            r##"{"type":"join_channel","payload":{"name":"#debian","server_id":2,"key":"secret"}}"##
        ),
        Command::JoinChannel {
            server_id: ServerId(2),
            name: "#debian".to_owned(),
            key: Some("secret".to_owned()),
        }
    );
    // `channel` is accepted as an alias for `name`; `name` wins when both exist.
    assert_eq!(
        decode(r##"{"type":"join_channel","payload":{"channel":"&local","server_id":"3"}}"##),
        Command::JoinChannel {
            server_id: ServerId(3),
            name: "&local".to_owned(),
            key: None,
        }
    );
    assert_eq!(
        decode(
            r##"{"type":"join_channel","name":"#flat","channel":"#alias","server_id":4,"key":null}"##
        ),
        Command::JoinChannel {
            server_id: ServerId(4),
            name: "#flat".to_owned(),
            key: None,
        }
    );
    assert_eq!(
        decode(
            r##"{"type":"join_channel","payload":{"name":"#emptykey","server_id":1,"key":""}}"##
        ),
        Command::JoinChannel {
            server_id: ServerId(1),
            name: "#emptykey".to_owned(),
            key: None,
        }
    );
}

#[test]
fn rejects_malformed_join_channel_frames() {
    for frame in [
        r##"{"type":"join_channel","payload":{"server_id":1}}"##,
        r##"{"type":"join_channel","payload":{"name":""}}"##,
        r##"{"type":"join_channel","payload":{"name":"   ","server_id":1}}"##,
        r##"{"type":"join_channel","payload":{"name":"#bad name","server_id":1}}"##,
        r##"{"type":"join_channel","payload":{"name":"#bad\r\nname","server_id":1}}"##,
        r##"{"type":"join_channel","payload":{"name":"#bad\u0000name","server_id":1}}"##,
        r##"{"type":"join_channel","payload":{"name":42,"server_id":1}}"##,
        r##"{"type":"join_channel","payload":{"channel":42,"server_id":1}}"##,
        r##"{"type":"join_channel","payload":{"name":"#rust"}}"##,
        r##"{"type":"join_channel","payload":{"name":"#rust","server_id":"abc"}}"##,
        r##"{"type":"join_channel","payload":{"name":"#rust","server_id":1,"key":7}}"##,
        r##"{"type":"join_channel","payload":{"name":"#rust","server_id":1,"key":"has space"}}"##,
    ] {
        match decode_command_frame(frame) {
            Err(JsonCodecError::InvalidField(_)) => {}
            other => panic!("expected InvalidField for {frame}, got {other:?}"),
        }
    }
}

#[test]
fn decodes_channel_search_with_request_id_and_defaults() {
    let command = decode(
        r#"{"type":"channel_search","payload":{"server_id":1,"channel_id":42,"query":"rust","request_id":7}}"#,
    );
    assert_eq!(
        command,
        Command::SearchChannel {
            request_id: 7,
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            scope: SearchScope::Channel,
            query: "rust".to_owned(),
            limit: DEFAULT_SEARCH_LIMIT,
        }
    );

    let with_limit = decode(
        r#"{"type":"channel_search","payload":{"server_id":1,"channel_id":42,"query":"","limit":25}}"#,
    );
    assert_eq!(
        with_limit,
        Command::SearchChannel {
            request_id: 0,
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            scope: SearchScope::Channel,
            query: String::new(),
            limit: 25,
        }
    );

    let server_scope = decode(
        r#"{"type":"channel_search","payload":{"server_id":1,"channel_id":42,"scope":"server","query":"from:alice rust","request_id":9}}"#,
    );
    assert_eq!(
        server_scope,
        Command::SearchChannel {
            request_id: 9,
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            scope: SearchScope::Server,
            query: "from:alice rust".to_owned(),
            limit: DEFAULT_SEARCH_LIMIT,
        }
    );

    let all_scope = decode(
        r#"{"type":"channel_search","payload":{"server_id":1,"scope":"all","query":"rust"}}"#,
    );
    assert_eq!(
        all_scope,
        Command::SearchChannel {
            request_id: 0,
            server_id: ServerId(1),
            channel_id: ChannelId(0),
            scope: SearchScope::All,
            query: "rust".to_owned(),
            limit: DEFAULT_SEARCH_LIMIT,
        }
    );

    assert!(matches!(
        decode_command_frame(
            r#"{"type":"channel_search","payload":{"server_id":1,"scope":"bogus","query":"rust"}}"#
        ),
        Err(JsonCodecError::InvalidField(_))
    ));
}

#[test]
fn decodes_typing_state() {
    assert_eq!(
        decode(r#"{"type":"typing","payload":{"active":true,"server_id":1,"channel_id":42}}"#),
        Command::SendTyping {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            state: TypingState::Active,
        }
    );
    assert_eq!(
        decode(r#"{"type":"typing","payload":{"active":false,"server_id":1,"channel_id":42}}"#),
        Command::SendTyping {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            state: TypingState::Done,
        }
    );
}

#[test]
fn decodes_jump_to_message_and_quick_switch() {
    let anchored = decode(
        r#"{"type":"jump_to_message","payload":{"message_id":"123","server_id":1,"channel_id":42}}"#,
    );
    assert_eq!(
        anchored,
        Command::RequestHistoryWindow {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            anchor: Some(MsgId(123)),
            limit: DEFAULT_HISTORY_LIMIT,
        }
    );
    let latest = decode(
        r#"{"type":"jump_to_message","payload":{"message_id":null,"server_id":1,"channel_id":42,"limit":10}}"#,
    );
    assert_eq!(
        latest,
        Command::RequestHistoryWindow {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            anchor: None,
            limit: 10,
        }
    );

    assert_eq!(DEFAULT_QUICK_SWITCH_LIMIT, 20);
    assert_eq!(
        decode(r#"{"type":"quick_switch_query","payload":{"query":"rust"}}"#),
        Command::QuickSwitchQuery {
            query: "rust".to_owned(),
            limit: DEFAULT_QUICK_SWITCH_LIMIT,
        }
    );
    assert_eq!(
        decode(r#"{"type":"quick_switch_query","payload":{"query":"","limit":5}}"#),
        Command::QuickSwitchQuery {
            query: String::new(),
            limit: 5,
        }
    );
}

#[test]
fn encodes_quick_switch_results_with_kind_and_server_context() {
    let frames = encode_event_batch_chunked(&EventBatch {
        events: vec![Event::QuickSwitchResults {
            items: vec![
                QuickSwitchItem {
                    server_id: ServerId(1),
                    channel_id: ChannelId(42),
                    kind: QuickSwitchKind::Channel,
                    label: "#rust-pl".to_owned(),
                    server_name: "Libera".to_owned(),
                    score: 77,
                },
                QuickSwitchItem {
                    server_id: ServerId(1),
                    channel_id: ChannelId(0),
                    kind: QuickSwitchKind::Network,
                    label: "Libera".to_owned(),
                    server_name: "Libera".to_owned(),
                    score: 2,
                },
            ],
        }],
    });
    assert_eq!(frames.len(), 1);
    let frame = &frames[0];
    assert!(frame.contains("\"type\":\"quick_switch_results\""));
    assert!(frame.contains("\"kind\":\"channel\""));
    assert!(frame.contains("\"kind\":\"network\""));
    assert!(frame.contains("\"server_name\":\"Libera\""));
    assert!(frame.contains("\"channel_id\":0"));
    validate_json_frame(frame).expect("quick switch results frame must validate");
}

#[test]
fn decodes_mark_read_and_ignored_commands() {
    assert_eq!(
        decode(r#"{"type":"mark_read","payload":{"server_id":1,"channel_id":42,"up_to":"99"}}"#),
        Command::MarkRead {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            up_to: MsgId(99),
        }
    );
    assert_eq!(
        decode_command_frame(r#"{"type":"cancel_reply","payload":{}}"#),
        Err(JsonCodecError::IgnoredCommand("cancel_reply".to_owned()))
    );
    assert_eq!(
        decode_command_frame(r#"{"type":"layout_changed","payload":{"sidebar_width":260}}"#),
        Err(JsonCodecError::IgnoredCommand("layout_changed".to_owned()))
    );
}

#[test]
fn decodes_toggle_favorite_and_mute() {
    assert_eq!(
        decode(
            r#"{"type":"toggle_favorite","payload":{"server_id":1,"channel_id":42,"favorite":true}}"#
        ),
        Command::ToggleFavorite {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            favorite: Some(true),
        }
    );
    assert_eq!(
        decode(r#"{"type":"toggle_favorite","payload":{"server_id":"2","channel_id":"9"}}"#),
        Command::ToggleFavorite {
            server_id: ServerId(2),
            channel_id: ChannelId(9),
            favorite: None,
        }
    );
    assert_eq!(
        decode(
            r#"{"type":"toggle_favorite","payload":{"server_id":1,"channel_id":42,"favorite":null}}"#
        ),
        Command::ToggleFavorite {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            favorite: None,
        }
    );
    assert_eq!(
        decode(r#"{"type":"toggle_mute","payload":{"server_id":1,"channel_id":42,"muted":true}}"#),
        Command::ToggleMute {
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            muted: Some(true),
        }
    );
    assert_eq!(
        decode(r#"{"type":"toggle_mute","payload":{"server_id":3,"channel_id":7}}"#),
        Command::ToggleMute {
            server_id: ServerId(3),
            channel_id: ChannelId(7),
            muted: None,
        }
    );
    assert_eq!(
        decode(r#"{"type":"toggle_mute","payload":{"server_id":3,"channel_id":7,"muted":false}}"#),
        Command::ToggleMute {
            server_id: ServerId(3),
            channel_id: ChannelId(7),
            muted: Some(false),
        }
    );
}

#[test]
fn decodes_export_channel_formats() {
    use irc_core::ExportFormat;

    for (format, expected) in [
        ("txt", ExportFormat::Txt),
        ("json", ExportFormat::Json),
        ("markdown", ExportFormat::Markdown),
        ("md", ExportFormat::Markdown),
    ] {
        let frame = format!(
            r#"{{"type":"export_channel","payload":{{"server_id":1,"channel_id":42,"format":"{format}"}}}}"#
        );
        assert_eq!(
            decode(&frame),
            Command::ExportChannel {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                format: expected,
            }
        );
    }
    assert_eq!(
        decode(r#"{"type":"export_channel","payload":{"server_id":"2","channel_id":"9"}}"#),
        Command::ExportChannel {
            server_id: ServerId(2),
            channel_id: ChannelId(9),
            format: ExportFormat::Txt,
        }
    );
    assert!(matches!(
        decode_command_frame(
            r#"{"type":"export_channel","payload":{"server_id":1,"channel_id":42,"format":"pdf"}}"#
        ),
        Err(JsonCodecError::InvalidField(_))
    ));
    assert!(matches!(
        decode_command_frame(r#"{"type":"export_channel","payload":{"server_id":1}}"#),
        Err(JsonCodecError::InvalidField(_))
    ));
}

#[test]
fn decodes_quit_variants_to_shutdown() {
    for frame in [
        r#"{"type":"Quit"}"#,
        r#"{"type":"Quit","payload":{}}"#,
        r#"{"type":"CloseWindow"}"#,
        r#"{"type":"quit","payload":{}}"#,
        r#"{"type":"close_window","payload":{}}"#,
    ] {
        assert_eq!(decode(frame), Command::Shutdown, "frame: {frame}");
    }
}

#[test]
fn rejects_oversized_and_deeply_nested_frames() {
    let oversized = format!(
        "{{\"type\":\"quick_switch_query\",\"payload\":{{\"query\":\"{}\"}}}}",
        "a".repeat(MAX_JSON_BYTES)
    );
    assert!(matches!(
        decode_command_frame(&oversized),
        Err(JsonCodecError::InputTooLarge { .. })
    ));

    let mut deep = String::from("{\"type\":\"quick_switch_query\",\"payload\":{\"query\":");
    for _ in 0..(MAX_JSON_DEPTH + 2) {
        deep.push('[');
    }
    for _ in 0..(MAX_JSON_DEPTH + 2) {
        deep.push(']');
    }
    deep.push_str("}}");
    assert!(matches!(
        decode_command_frame(&deep),
        Err(JsonCodecError::DepthExceeded { .. })
    ));
}

#[test]
fn rejects_malformed_or_unsupported_frames() {
    assert!(matches!(
        decode_command_frame("not json"),
        Err(JsonCodecError::InvalidSyntax(_))
    ));
    assert!(matches!(
        decode_command_frame("[]"),
        Err(JsonCodecError::InvalidSyntax(_))
    ));
    assert!(matches!(
        decode_command_frame(r#"{"payload":{}}"#),
        Err(JsonCodecError::InvalidField(_))
    ));
    assert!(matches!(
        decode_command_frame(r#"{"type":123,"payload":{}}"#),
        Err(JsonCodecError::InvalidField(_))
    ));
    assert!(matches!(
        decode_command_frame(r#"{"type":"send_message","payload":[]}"#),
        Err(JsonCodecError::InvalidField(_))
    ));
    assert_eq!(
        decode_command_frame(r#"{"type":"open_settings","payload":{}}"#),
        Err(JsonCodecError::UnsupportedCommand(
            "open_settings".to_owned()
        ))
    );
    assert_eq!(
        decode_command_frame(r#"{"type":"save_server","payload":{}}"#),
        Err(JsonCodecError::InvalidField(
            "server patch requires a string 'id'".to_owned()
        ))
    );
}

#[test]
fn decodes_save_server_with_full_config_and_edit_id() {
    let frame = r##"{
        "type": "save_server",
        "payload": {
            "server_id": 4,
            "config": {
                "id": "libera",
                "name": "Libera.Chat",
                "host": "irc.libera.chat",
                "port": 6697,
                "tls": true,
                "nick": "alice",
                "alt_nicks": ["alice_", "alice__"],
                "username": "alice",
                "realname": "Alice Liddell",
                "sasl_mechanism": "PLAIN",
                "sasl_username": "alice",
                "sasl_password": "s3cr3t",
                "autoconnect": true,
                "perform": ["MODE alice +i"],
                "reconnect": false,
                "proxy_enabled": true,
                "proxy_kind": "socks5",
                "proxy_host": "127.0.0.1",
                "proxy_port": 1080,
                "encoding": "windows-1250",
                "byte_limit": 512,
                "auto_join": ["#rust", "#debian:key"]
            }
        }
    }"##;
    let command = decode(frame);
    let Command::SaveServer { server_id, patch } = command else {
        panic!("expected SaveServer");
    };
    assert_eq!(server_id, Some(ServerId(4)));
    assert_eq!(patch.id, "libera");
    assert_eq!(patch.name.as_deref(), Some("Libera.Chat"));
    assert_eq!(patch.host.as_deref(), Some("irc.libera.chat"));
    assert_eq!(patch.port, Some(6697));
    assert_eq!(patch.tls, Some(true));
    assert_eq!(patch.nick.as_deref(), Some("alice"));
    assert_eq!(
        patch.alt_nicks,
        Some(vec!["alice_".to_owned(), "alice__".to_owned()])
    );
    assert_eq!(patch.username.as_deref(), Some("alice"));
    assert_eq!(patch.realname.as_deref(), Some("Alice Liddell"));
    assert_eq!(patch.sasl_mechanism.as_deref(), Some("PLAIN"));
    assert_eq!(patch.sasl_username.as_deref(), Some("alice"));
    assert_eq!(patch.sasl_password.as_deref(), Some("s3cr3t"));
    assert_eq!(patch.autoconnect, Some(true));
    assert_eq!(patch.perform, Some(vec!["MODE alice +i".to_owned()]));
    assert_eq!(patch.reconnect, Some(false));
    assert_eq!(patch.proxy_enabled, Some(true));
    assert_eq!(patch.proxy_kind.as_deref(), Some("socks5"));
    assert_eq!(patch.proxy_host.as_deref(), Some("127.0.0.1"));
    assert_eq!(patch.proxy_port, Some(1080));
    assert_eq!(patch.encoding.as_deref(), Some("windows-1250"));
    assert_eq!(patch.byte_limit, Some(512));
    assert_eq!(
        patch.auto_join,
        Some(vec!["#rust".to_owned(), "#debian:key".to_owned()])
    );
}

#[test]
fn decodes_save_server_profile_id_alias_and_flat_payload() {
    let command = decode(
        r#"{"type":"save_server","payload":{"profile_id":"oftc","host":"irc.oftc.net","port":6697,"tls":true,"nick":"bob","sasl_mechanism":"","sasl_password":""}}"#,
    );
    let Command::SaveServer { server_id, patch } = command else {
        panic!("expected SaveServer");
    };
    assert_eq!(server_id, None);
    assert_eq!(patch.id, "oftc");
    assert_eq!(patch.host.as_deref(), Some("irc.oftc.net"));
    assert_eq!(patch.sasl_mechanism.as_deref(), Some(""));
    assert_eq!(patch.sasl_password.as_deref(), Some(""));
}

#[test]
fn rejects_malformed_save_server_frames() {
    for frame in [
        r#"{"type":"save_server","payload":{"config":[]}}"#,
        r#"{"type":"save_server","payload":{"config":{"id":"x","port":0}}}"#,
        r#"{"type":"save_server","payload":{"config":{"id":"x","port":70000}}}"#,
        r#"{"type":"save_server","payload":{"config":{"id":"x","sasl_mechanism":"SCRAM"}}}"#,
        r#"{"type":"save_server","payload":{"config":{"id":"x","alt_nicks":"alice"}}}"#,
        r#"{"type":"save_server","payload":{"config":{"id":"x","sasl_password":42}}}"#,
        r#"{"type":"save_server","payload":{"config":{"id":"x","proxy_kind":"bogus"}}}"#,
        r#"{"type":"save_server","payload":{"config":{"id":"x","byte_limit":0}}}"#,
        r#"{"type":"save_server","payload":{"server_id":"abc","config":{"id":"x"}}}"#,
        r#"{"type":"save_server","payload":{"config":{"id":5}}}"#,
    ] {
        match decode_command_frame(frame) {
            Err(JsonCodecError::InvalidField(_)) => {}
            other => panic!("expected InvalidField for {frame}, got {other:?}"),
        }
    }
}

#[test]
fn rejects_missing_fields_and_wrong_types() {
    let cases = [
        r#"{"type":"send_message","payload":{"text":"hi","server_id":1}}"#,
        r#"{"type":"send_message","payload":{"text":"","server_id":1,"channel_id":2}}"#,
        r#"{"type":"send_message","payload":{"text":5,"server_id":1,"channel_id":2}}"#,
        r#"{"type":"send_message","payload":{"text":"hi","reply_to":5,"server_id":1,"channel_id":2}}"#,
        r#"{"type":"send_message","payload":{"text":"hi","server_id":-1,"channel_id":2}}"#,
        r#"{"type":"select_channel","payload":{"server_id":1}}"#,
        r#"{"type":"select_server","payload":{}}"#,
        r#"{"type":"open_dm","payload":{"server_id":1,"nick":""}}"#,
        r#"{"type":"channel_search","payload":{"server_id":1,"channel_id":2}}"#,
        r#"{"type":"typing","payload":{"active":"yes","server_id":1,"channel_id":2}}"#,
        r#"{"type":"typing","payload":{"active":true}}"#,
        r#"{"type":"jump_to_message","payload":{"server_id":1,"channel_id":2,"message_id":"abc"}}"#,
        r#"{"type":"quick_switch_query","payload":{}}"#,
        r#"{"type":"mark_read","payload":{"server_id":1,"channel_id":2}}"#,
        r#"{"type":"toggle_favorite","payload":{"server_id":1,"channel_id":2,"favorite":"yes"}}"#,
        r#"{"type":"toggle_favorite","payload":{"server_id":1}}"#,
        r#"{"type":"toggle_mute","payload":{"server_id":1,"channel_id":2,"muted":1}}"#,
        r#"{"type":"toggle_mute","payload":{"channel_id":2}}"#,
        r#"{"type":"part_channel","payload":{"server_id":1}}"#,
    ];
    for frame in cases {
        match decode_command_frame(frame) {
            Err(JsonCodecError::InvalidField(_)) => {}
            other => panic!("expected InvalidField for {frame}, got {other:?}"),
        }
    }
}

#[test]
fn decodes_list_channels_command() {
    assert_eq!(
        decode(r#"{"type":"list_channels","payload":{"server_id":1}}"#),
        Command::ListChannels {
            server_id: ServerId(1),
            filter: None,
        }
    );
    assert_eq!(
        decode(r##"{"type":"list_channels","payload":{"server_id":2,"filter":"#rust"}}"##),
        Command::ListChannels {
            server_id: ServerId(2),
            filter: Some("#rust".to_owned()),
        }
    );
    assert_eq!(
        decode(r#"{"type":"list_channels","payload":{"server_id":"3","filter":"   "}}"#),
        Command::ListChannels {
            server_id: ServerId(3),
            filter: None,
        }
    );
    assert_eq!(
        decode(r#"{"type":"list_channels","payload":{"server_id":4,"filter":null}}"#),
        Command::ListChannels {
            server_id: ServerId(4),
            filter: None,
        }
    );
    for frame in [
        r#"{"type":"list_channels","payload":{}}"#,
        r#"{"type":"list_channels","payload":{"server_id":"abc"}}"#,
        r#"{"type":"list_channels","payload":{"server_id":1,"filter":7}}"#,
        r##"{"type":"list_channels","payload":{"server_id":1,"filter":"#bad mask"}}"##,
    ] {
        assert!(
            matches!(
                decode_command_frame(frame),
                Err(JsonCodecError::InvalidField(_))
            ),
            "expected InvalidField for {frame}"
        );
    }
}

#[test]
fn ignores_ui_only_open_join_dialog_command() {
    assert!(matches!(
        decode_command_frame(r#"{"type":"open_join_dialog","payload":{"server_id":1}}"#),
        Err(JsonCodecError::IgnoredCommand(_))
    ));
}

#[test]
fn decodes_open_thread_command() {
    assert_eq!(
        decode(
            r#"{"type":"open_thread","payload":{"request_id":11,"server_id":1,"channel_id":42,"msg_id":0}}"#
        ),
        Command::OpenThread {
            request_id: 11,
            server_id: ServerId(1),
            channel_id: ChannelId(42),
            msg_id: MsgId(0),
        }
    );
    assert_eq!(
        decode(
            r#"{"type":"open_thread","payload":{"server_id":"2","channel_id":"9","msg_id":"77"}}"#
        ),
        Command::OpenThread {
            request_id: 0,
            server_id: ServerId(2),
            channel_id: ChannelId(9),
            msg_id: MsgId(77),
        }
    );
    for frame in [
        r#"{"type":"open_thread","payload":{"server_id":1,"channel_id":42}}"#,
        r#"{"type":"open_thread","payload":{"server_id":1,"channel_id":42,"msg_id":"abc"}}"#,
        r#"{"type":"open_thread","payload":{"server_id":1,"msg_id":3}}"#,
        r#"{"type":"open_thread","payload":{"channel_id":42,"msg_id":3}}"#,
        r#"{"type":"open_thread","payload":{"server_id":1,"channel_id":42,"msg_id":-1}}"#,
    ] {
        assert!(
            matches!(
                decode_command_frame(frame),
                Err(JsonCodecError::InvalidField(_))
            ),
            "expected InvalidField for {frame}"
        );
    }
}

#[test]
fn decodes_clear_history_and_reset_ui_state_frames() {
    assert_eq!(
        decode(r#"{"type":"clear_history","payload":{}}"#),
        Command::ClearHistory
    );
    assert_eq!(
        decode_ui_state_command(r#"{"type":"reset_ui_state","payload":{}}"#)
            .expect("reset_ui_state decodes"),
        UiStateCommand::ResetUiState
    );
}

#[test]
fn decodes_privacy_use_keyring_patch() {
    let command = decode(r#"{"type":"update_config","patch":{"privacy":{"use_keyring":false}}}"#);
    let Command::UpdateConfig { patch } = command else {
        panic!("expected UpdateConfig");
    };
    assert_eq!(
        *patch,
        ConfigPatch {
            privacy: Some(PrivacyPatch {
                use_keyring: Some(false),
                ..PrivacyPatch::default()
            }),
            ..ConfigPatch::default()
        }
    );
}

#[test]
fn encodes_settings_snapshot_without_secrets() {
    let mut config = AppConfig::default();
    config.general.language = "en".to_owned();
    config.messages.ignored = vec!["troll".to_owned()];
    config.privacy.proxy = Some(irc_store::ProxyConfig {
        kind: irc_store::ProxyKind::Http,
        host: "127.0.0.1".to_owned(),
        port: 8080,
    });
    let mut server = irc_store::ServerConfig::with_defaults("libera");
    server.name = "Libera".to_owned();
    server.host = "irc.libera.chat".to_owned();
    server.nick = "alice".to_owned();
    server.sasl_password = Some(irc_store::SecretString::new("top-secret-sasl"));
    server.server_password = Some(irc_store::SecretString::new("top-secret-server"));
    server.auto_join = vec!["#rust:secret-channel-key".to_owned()];
    server.byte_limit = 600;
    config.servers.push(server);
    let meta = SettingsMeta {
        config_dir: "/home/alice/.config/zirc".to_owned(),
        data_dir: "/home/alice/.local/share/zirc".to_owned(),
        logs_dir: "/home/alice/.local/share/zirc/logs".to_owned(),
        exports_dir: "/home/alice/.local/share/zirc/exports".to_owned(),
        keyring_available: true,
        keyring_warnings: Vec::new(),
    };
    let frames = encode_event_batch_chunked(&EventBatch {
        events: vec![Event::SettingsSnapshot {
            settings: Box::new(to_ui_settings(&config, &meta)),
        }],
    });
    assert_eq!(frames.len(), 1);
    validate_json_frame(&frames[0]).expect("settings snapshot must validate");
    let json = &frames[0];
    for needle in [
        "\"type\":\"settings_snapshot\"",
        "\"language\":\"en\"",
        "\"ignored\":[\"troll\"]",
        "\"proxy\":{\"kind\":\"http\",\"host\":\"127.0.0.1\",\"port\":8080}",
        "\"use_keyring\":true",
        "\"profile_id\":\"libera\"",
        "\"byte_limit\":600",
        "\"logs_dir\":\"/home/alice/.local/share/zirc/logs\"",
        "\"keyring_available\":true",
    ] {
        assert!(
            json.contains(needle),
            "settings snapshot missing {needle}: {json}"
        );
    }
    for secret in ["top-secret-sasl", "top-secret-server", "secret-channel-key"] {
        assert!(
            !json.contains(secret),
            "settings snapshot leaked {secret}: {json}"
        );
    }
}

#[test]
fn decodes_ui_state_patch_and_draft_changed_frames() {
    let frame = r#"{
        "type": "save_ui_state",
        "payload": {
            "sidebar_width": 260,
            "context_width": 300,
            "sidebar_collapsed": true,
            "context_collapsed": false,
            "collapsed_sections": ["channels", "dms"],
            "rail_order": ["libera", "oftc"],
            "last_channel": {"server_id": 1, "channel_id": 42}
        }
    }"#;
    assert_eq!(
        decode_ui_state_command(frame).expect("save_ui_state decodes"),
        UiStateCommand::SaveUiState(UiStatePatch {
            sidebar_width: Some(260),
            context_width: Some(300),
            sidebar_collapsed: Some(true),
            context_collapsed: Some(false),
            collapsed_sections: Some(vec!["channels".to_owned(), "dms".to_owned()]),
            rail_order: Some(vec!["libera".to_owned(), "oftc".to_owned()]),
            last_channel: Some(Some((ServerId(1), ChannelId(42)))),
            emoji_recent: None,
            emoji_favorites: None,
        })
    );

    let cleared = decode_ui_state_command(
        r#"{"type":"save_ui_state","payload":{"last_channel":null,"collapsed_sections":[]}}"#,
    )
    .expect("null last channel decodes");
    assert_eq!(
        cleared,
        UiStateCommand::SaveUiState(UiStatePatch {
            collapsed_sections: Some(Vec::new()),
            last_channel: Some(None),
            emoji_recent: None,
            emoji_favorites: None,
            ..UiStatePatch::default()
        })
    );

    assert_eq!(
        decode_ui_state_command(
            r#"{"type":"draft_changed","payload":{"conversation":"1:42","text":"hello\ndraft"}}"#
        )
        .expect("draft_changed decodes"),
        UiStateCommand::SaveDraft {
            conversation: "1:42".to_owned(),
            text: "hello\ndraft".to_owned(),
        }
    );
    assert_eq!(
        decode_ui_state_command(
            r#"{"type":"draft_changed","payload":{"conversation":"2:9","text":""}}"#
        )
        .expect("empty draft clears"),
        UiStateCommand::SaveDraft {
            conversation: "2:9".to_owned(),
            text: String::new(),
        }
    );
}

#[test]
fn rejects_malformed_ui_state_frames() {
    for frame in [
        r#"{"type":"save_ui_state","payload":{"sidebar_width":"wide"}}"#,
        r#"{"type":"save_ui_state","payload":{"sidebar_collapsed":"yes"}}"#,
        r#"{"type":"save_ui_state","payload":{"collapsed_sections":"channels"}}"#,
        r#"{"type":"save_ui_state","payload":{"last_channel":{"server_id":1}}}"#,
        r#"{"type":"save_ui_state","payload":{"last_channel":[]}}"#,
        r#"{"type":"draft_changed","payload":{"conversation":"bad key","text":"x"}}"#,
        r#"{"type":"draft_changed","payload":{"conversation":"1","text":"x"}}"#,
        r#"{"type":"draft_changed","payload":{"conversation":"1:2","text":5}}"#,
        r#"{"type":"draft_changed","payload":{}}"#,
        r#"{"type":"save_server","payload":{}}"#,
        r#"{"type":"ui_state_snapshot","payload":{}}"#,
    ] {
        assert!(
            decode_ui_state_command(frame).is_err(),
            "expected error for {frame}"
        );
    }
    let too_many = vec!["\"x\""; 33].join(",");
    let frame =
        format!(r#"{{"type":"save_ui_state","payload":{{"collapsed_sections":[{too_many}]}}}}"#);
    assert!(matches!(
        decode_ui_state_command(&frame),
        Err(JsonCodecError::InvalidField(_))
    ));
}

#[test]
fn encodes_ui_state_snapshot_within_limits_and_round_trips_fields() {
    let mut drafts = BTreeMap::new();
    drafts.insert("1:42".to_owned(), "hello \"world\"\nline 2".to_owned());
    let snapshot = UiStateSnapshot {
        window: UiWindowGeometry {
            width: 1366,
            height: 768,
            x: Some(-120),
            y: Some(48),
            maximized: Some(false),
        },
        sidebar_width: Some(260),
        context_width: Some(300),
        sidebar_collapsed: Some(true),
        context_collapsed: Some(false),
        collapsed_sections: vec!["channels".to_owned()],
        rail_order: vec!["libera".to_owned()],
        last_channel: Some((ServerId(1), ChannelId(42))),
        drafts,
        density: Some("compact".to_owned()),
        theme: Some("slate".to_owned()),
        emoji_recent: Vec::new(),
        emoji_favorites: Vec::new(),
    };
    let frames = encode_event_batch_chunked(&EventBatch {
        events: vec![Event::UiStateSnapshot {
            state: snapshot.clone(),
        }],
    });
    assert_eq!(frames.len(), 1);
    for frame in &frames {
        assert!(frame.len() <= MAX_JSON_BYTES);
        validate_json_frame(frame).expect("encoded snapshot must be valid JSON");
    }
    let json = &frames[0];
    for needle in [
        "\"type\":\"ui_state_snapshot\"",
        "\"width\":1366",
        "\"x\":-120",
        "\"maximized\":false",
        "\"sidebar_width\":260",
        "\"context_width\":300",
        "\"sidebar_collapsed\":true",
        "\"context_collapsed\":false",
        "\"collapsed_sections\":[\"channels\"]",
        "\"rail_order\":[\"libera\"]",
        "\"last_channel\":{\"server_id\":1,\"channel_id\":42}",
        "\"drafts\":{\"1:42\":\"hello \\\"world\\\"\\nline 2\"}",
        "\"density\":\"compact\"",
        "\"theme\":\"slate\"",
    ] {
        assert!(json.contains(needle), "snapshot missing {needle}: {json}");
    }

    // Maximum store-capped drafts must still fit into a single valid frame.
    let mut many = BTreeMap::new();
    for index in 0..64u64 {
        many.insert(format!("1:{}", index + 1), "\"".repeat(400));
    }
    let big = encode_event_batch_chunked(&EventBatch {
        events: vec![Event::UiStateSnapshot {
            state: UiStateSnapshot {
                drafts: many,
                ..snapshot
            },
        }],
    });
    assert_eq!(big.len(), 1);
    assert!(
        big[0].len() < MAX_JSON_BYTES,
        "frame was {} bytes",
        big[0].len()
    );
    validate_json_frame(&big[0]).expect("large snapshot frame must validate");
}
