//! Offline tests for engine chat logging hooks and channel export commands.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{
    Engine, EngineConfig, EngineHooks, EngineLogRecord, EngineServerConfig, ExportSink, LogSink,
};
use irc_core::export::ExportFormat;
use irc_core::{ChannelId, Command, ConnectionState, Event, NoticeSeverity, ServerId};
use irc_testkit::{MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(5);

fn server_config(id: u32, port: u16, profile_id: &str) -> EngineServerConfig {
    EngineServerConfig::new(
        ServerId(id),
        "127.0.0.1",
        port,
        TlsMode::PlainLoopback,
        "alice",
    )
    .with_profile_id(profile_id)
}

fn next_event(engine: &Engine, pending: &mut VecDeque<Event>, timeout: Duration) -> Option<Event> {
    if let Some(event) = pending.pop_front() {
        return Some(event);
    }
    let batch = engine.events().recv_timeout(timeout).ok()?;
    pending.extend(batch.events);
    pending.pop_front()
}

fn wait_for<F>(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    timeout: Duration,
    mut predicate: F,
) -> Option<Event>
where
    F: FnMut(&Event) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        match next_event(engine, pending, remaining) {
            Some(event) if predicate(&event) => return Some(event),
            Some(_) => {}
            None => return None,
        }
    }
}

fn wait_condition(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_registered_and_join(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    channel: &str,
) -> ChannelId {
    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(1),
        })
        .expect("enqueue ConnectServer");
    wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(1),
                state: ConnectionState::Registered { .. },
            }
        )
    })
    .expect("engine should register");
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(1),
            name: channel.to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let mut channel_id = None;
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("deadline");
        match next_event(engine, pending, remaining) {
            Some(Event::ChannelListUpdated {
                server_id: ServerId(1),
                channels,
            }) => {
                if let Some(found) = channels.iter().find(|summary| summary.name == channel) {
                    channel_id = Some(found.id);
                    break;
                }
            }
            Some(_) => {}
            None => break,
        }
    }
    channel_id.expect("channel should appear in ChannelListUpdated")
}

#[derive(Default)]
struct RecordingLogSink {
    records: Mutex<Vec<EngineLogRecord>>,
    enabled: AtomicBool,
}

impl RecordingLogSink {
    fn enabled() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            enabled: AtomicBool::new(true),
        }
    }

    fn disabled() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            enabled: AtomicBool::new(false),
        }
    }

    fn snapshot(&self) -> Vec<EngineLogRecord> {
        self.records.lock().expect("sink lock").clone()
    }
}

impl LogSink for RecordingLogSink {
    fn is_enabled(&self, _network: &str, _target: &str) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    fn log(&self, record: &EngineLogRecord) {
        self.records.lock().expect("sink lock").push(record.clone());
    }
}

#[derive(Default)]
struct RecordingExportSink {
    last: Mutex<Option<(ExportFormat, String, String, String)>>,
    fail: bool,
}

impl ExportSink for RecordingExportSink {
    fn export(
        &self,
        format: ExportFormat,
        network: &str,
        target: &str,
        content: &str,
    ) -> Result<String, String> {
        if self.fail {
            return Err("disk full".to_owned());
        }
        *self.last.lock().expect("export lock") = Some((
            format,
            network.to_owned(),
            target.to_owned(),
            content.to_owned(),
        ));
        Ok(format!(
            "/tmp/zirc-exports/{network}-{target}.{}",
            format.extension()
        ))
    }
}

#[test]
fn log_sink_receives_incoming_action_notice_and_own_messages() {
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: vec![
            ":alice!a@mock PRIVMSG #logtest :hello log".to_owned(),
            ":bob!b@mock PRIVMSG #logtest :\u{0001}ACTION waves\u{0001}".to_owned(),
            ":carol!c@mock NOTICE #logtest :notice text".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let log_sink = Arc::new(RecordingLogSink::enabled());
    let hooks = EngineHooks::default().with_log_sink(log_sink.clone() as Arc<dyn LogSink>);
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "libera")],
        hooks,
    )
    .expect("engine should spawn");
    let mut pending = VecDeque::new();
    let channel_id = wait_registered_and_join(&engine, &mut pending, "#logtest");

    assert!(
        wait_condition(TIMEOUT, || log_sink.snapshot().len() >= 3),
        "expected three chat log records, got {:?}",
        log_sink.snapshot()
    );
    let records = log_sink.snapshot();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].network, "libera");
    assert_eq!(records[0].target, "#logtest");
    assert!(records[0].timestamp_secs >= 1_709_164_800);
    assert!(
        records[0].line.contains("<alice> hello log"),
        "unexpected line: {}",
        records[0].line
    );
    assert!(
        records[1].line.contains("* bob waves"),
        "unexpected line: {}",
        records[1].line
    );
    assert!(
        records[2].line.contains("-carol- notice text"),
        "unexpected line: {}",
        records[2].line
    );

    // Own outbound message is recorded as well.
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(1),
            channel_id,
            text: "own outbound".to_owned(),
            reply_to: None,
        })
        .expect("enqueue SendMessage");
    assert!(
        wait_condition(TIMEOUT, || {
            log_sink
                .snapshot()
                .iter()
                .any(|record| record.line.contains("<alice> own outbound"))
        }),
        "expected own outbound message to be logged: {:?}",
        log_sink.snapshot()
    );
    assert!(
        log_sink
            .snapshot()
            .iter()
            .all(|record| !record.line.contains("PASS") && !record.line.contains("server-1")),
        "log records must not contain secrets or internal fallbacks"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn disabled_log_sink_receives_nothing() {
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: vec![":alice!a@mock PRIVMSG #quiet :do not log".to_owned()],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let log_sink = Arc::new(RecordingLogSink::disabled());
    let hooks = EngineHooks::default().with_log_sink(log_sink.clone() as Arc<dyn LogSink>);
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "libera")],
        hooks,
    )
    .expect("engine should spawn");
    let mut pending = VecDeque::new();
    wait_registered_and_join(&engine, &mut pending, "#quiet");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|message| message.sender == "alice")
        )
    })
    .expect("message should still be delivered to scrollback/UI");
    thread::sleep(Duration::from_millis(50));
    assert!(
        log_sink.snapshot().is_empty(),
        "disabled sink must not receive records"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn export_channel_writes_formatted_content_and_reports_notices() {
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: vec![":alice!a@mock PRIVMSG #export :hello export".to_owned()],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let export_sink = Arc::new(RecordingExportSink::default());
    let hooks = EngineHooks::default().with_export_sink(export_sink.clone() as Arc<dyn ExportSink>);
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "libera")],
        hooks,
    )
    .expect("engine should spawn");
    let mut pending = VecDeque::new();
    let channel_id = wait_registered_and_join(&engine, &mut pending, "#export");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|message| message.sender == "alice")
        )
    })
    .expect("message should arrive before export");

    for (format, expected_needle) in [
        (ExportFormat::Txt, "<alice> hello export"),
        (ExportFormat::Json, "\"text\":\"hello export\""),
        (ExportFormat::Markdown, "**alice** "),
    ] {
        engine
            .try_send(Command::ExportChannel {
                server_id: ServerId(1),
                channel_id,
                format,
            })
            .expect("enqueue ExportChannel");
        wait_for(&engine, &mut pending, TIMEOUT, |event| {
            matches!(
                event,
                Event::UserFriendlyNotice {
                    severity: NoticeSeverity::Info,
                    title,
                    body,
                    ..
                } if title == "Channel exported" && body.contains("/tmp/zirc-exports/libera-#export.")
            )
        })
        .expect("export should emit a notice with the saved path");
        let stored = export_sink
            .last
            .lock()
            .expect("export lock")
            .clone()
            .expect("export sink should have been called");
        assert_eq!(stored.0, format);
        assert_eq!(stored.1, "libera");
        assert_eq!(stored.2, "#export");
        assert!(
            stored.3.contains(expected_needle),
            "format {format:?} output missing {expected_needle:?}: {}",
            stored.3
        );
        assert!(!stored.3.contains("password"));
    }

    // Unknown channel -> warning notice.
    engine
        .try_send(Command::ExportChannel {
            server_id: ServerId(1),
            channel_id: ChannelId(999_999),
            format: ExportFormat::Txt,
        })
        .expect("enqueue ExportChannel");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                severity: NoticeSeverity::Warning,
                title,
                ..
            } if title == "Unknown channel"
        )
    })
    .expect("unknown channel should emit warning");

    // Failing sink -> error notice.
    let failing_sink = Arc::new(RecordingExportSink {
        last: Mutex::new(None),
        fail: true,
    });
    let failing_engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "libera")],
        EngineHooks::default().with_export_sink(failing_sink as Arc<dyn ExportSink>),
    )
    .expect("engine should spawn");
    let mut failing_pending = VecDeque::new();
    let failing_channel = wait_registered_and_join(&failing_engine, &mut failing_pending, "#fail");
    failing_engine
        .try_send(Command::ExportChannel {
            server_id: ServerId(1),
            channel_id: failing_channel,
            format: ExportFormat::Txt,
        })
        .expect("enqueue ExportChannel");
    wait_for(&failing_engine, &mut failing_pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                severity: NoticeSeverity::Error,
                title,
                body,
                ..
            } if title == "Could not export channel" && body.contains("disk full")
        )
    })
    .expect("failing export sink should emit an error notice");

    // No export sink configured -> warning notice.
    let plain_engine =
        Engine::spawn(EngineConfig::default(), Vec::new()).expect("engine should spawn");
    let mut plain_pending = VecDeque::new();
    plain_engine
        .try_send(Command::ExportChannel {
            server_id: ServerId(1),
            channel_id: ChannelId(1),
            format: ExportFormat::Json,
        })
        .expect("enqueue ExportChannel");
    wait_for(&plain_engine, &mut plain_pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                severity: NoticeSeverity::Warning,
                title,
                ..
            } if title == "Unknown server"
        )
    })
    .expect("unknown server should emit warning");

    engine.shutdown();
    failing_engine.shutdown();
    plain_engine.shutdown();
    server.shutdown();
}
