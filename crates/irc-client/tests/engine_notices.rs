//! Deterministic offline tests for away-status confirmation notices emitted
//! by the engine coordinator (`305 RPL_UNAWAY` / `306 RPL_NOWAWAY`).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{Command, ConnectionState, Event, NoticeSeverity, ServerId};
use irc_testkit::{MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(5);

fn server_config(id: u32, port: u16, nick: &str) -> EngineServerConfig {
    EngineServerConfig::new(
        ServerId(id),
        "127.0.0.1",
        port,
        TlsMode::PlainLoopback,
        nick,
    )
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

#[test]
fn away_confirmations_emit_info_notices() {
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: vec![
            ":mock.zirc.local 306 alice :You have been marked as being away".to_owned(),
            ":mock.zirc.local 305 alice :You are no longer marked as being away".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server with away numerics");

    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(21, server.addr().port(), "alice")],
    )
    .expect("spawn engine coordinator");
    let mut pending = VecDeque::new();
    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(21),
        })
        .expect("enqueue ConnectServer");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(21),
                state: ConnectionState::Registered { .. },
            }
        )
    })
    .expect("engine should reach Registered");

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(21),
            name: "#away-test".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let set = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(21)),
                severity: NoticeSeverity::Info,
                title,
                body,
                action: None,
                notice_code: _,
            } if title == "Away status set" && body.contains("marked as away")
        )
    })
    .expect("306 should emit an info away notice");
    match set {
        Event::UserFriendlyNotice { body, .. } => {
            assert!(
                body.contains("marked as being away"),
                "unexpected body: {body}"
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(21)),
                severity: NoticeSeverity::Info,
                title,
                action: None,
                ..
            } if title == "Away status cleared"
        )
    })
    .expect("305 should emit an info away-cleared notice");

    engine.shutdown();
    server.shutdown();
}
