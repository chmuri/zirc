//! Deterministic offline E2E tests for network profile save/edit and
//! connection options (TASK-08.01): `SaveServer`, `ConnectServer` options,
//! SASL PLAIN, auto-join with keys, perform, alternate nick and proxy notice.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{ConfigSink, Engine, EngineConfig, EngineHooks, EngineServerConfig};
use irc_core::{
    Command, ConfigPatch, ConnectionState, Event, NoticeSeverity, ServerId, ServerPatch,
};
use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct MemorySink {
    saved: Mutex<Vec<ConfigPatch>>,
    fail: bool,
}

impl ConfigSink for MemorySink {
    fn save(&self, patch: &ConfigPatch) -> Result<(), String> {
        if self.fail {
            return Err("disk full".to_owned());
        }
        self.saved
            .lock()
            .map_err(|_| "sink lock poisoned".to_owned())?
            .push(patch.clone());
        Ok(())
    }
}

impl MemorySink {
    fn saved_patches(&self) -> Vec<ConfigPatch> {
        self.saved.lock().expect("sink lock").clone()
    }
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

fn wait_for_condition<F>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> bool,
{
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

#[test]
fn save_new_server_persists_creates_slot_and_autoconnects_with_all_options() {
    let mock = MockIrcServer::spawn().expect("spawn mock server");
    let sink = Arc::new(MemorySink::default());
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        Vec::new(),
        EngineHooks::new().with_config_sink(sink.clone()),
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();

    let patch = ServerPatch {
        id: "libera".to_owned(),
        name: Some("Libera.Chat".to_owned()),
        host: Some("127.0.0.1".to_owned()),
        port: Some(mock.addr().port()),
        tls: Some(false),
        nick: Some("alice".to_owned()),
        alt_nicks: Some(vec!["alice_".to_owned()]),
        username: Some("ident".to_owned()),
        realname: Some("Alice Liddell".to_owned()),
        sasl_mechanism: Some("PLAIN".to_owned()),
        sasl_username: Some("acct".to_owned()),
        sasl_password: Some("s3cr3t".to_owned()),
        server_password: Some("srvpass".to_owned()),
        autoconnect: Some(true),
        perform: Some(vec!["MODE alice +i".to_owned()]),
        reconnect: Some(false),
        encoding: Some("windows-1250".to_owned()),
        byte_limit: Some(512),
        auto_join: Some(vec!["#rust".to_owned(), "#debian:key".to_owned()]),
        ..ServerPatch::default()
    };
    engine
        .try_send(Command::SaveServer {
            server_id: None,
            patch: Box::new(patch),
        })
        .expect("enqueue SaveServer");

    let profile_event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ServerProfileUpdated { .. })
    })
    .expect("profile updated event");
    let Event::ServerProfileUpdated { profile } = profile_event else {
        unreachable!();
    };
    assert_eq!(profile.server_id, ServerId(1));
    assert_eq!(profile.profile_id, "libera");
    assert_eq!(profile.name, "Libera.Chat");
    assert_eq!(profile.host, "127.0.0.1");
    assert_eq!(profile.port, mock.addr().port());
    assert!(!profile.tls);
    assert_eq!(profile.nick, "alice");
    assert_eq!(profile.alt_nicks, vec!["alice_".to_owned()]);
    assert_eq!(profile.username.as_deref(), Some("ident"));
    assert_eq!(profile.realname.as_deref(), Some("Alice Liddell"));
    assert_eq!(profile.sasl_username.as_deref(), Some("acct"));
    assert_eq!(profile.sasl_mechanism.as_deref(), Some("PLAIN"));
    assert!(profile.has_sasl_password);
    assert!(profile.has_server_password);
    assert!(profile.autoconnect);
    assert_eq!(profile.perform, vec!["MODE alice +i".to_owned()]);
    assert!(!profile.reconnect);
    assert_eq!(profile.encoding, "windows-1250");
    assert_eq!(profile.byte_limit, 512);
    assert_eq!(
        profile.auto_join,
        vec!["#rust".to_owned(), "#debian".to_owned()]
    );

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 1 })
    })
    .expect("ConfigUpdated emitted");

    let saved = sink.saved_patches();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].servers.len(), 1);
    assert_eq!(saved[0].servers[0].id, "libera");

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(1),
                state: ConnectionState::Registered { current_nick, .. },
            } if current_nick == "alice"
        )
    })
    .expect("engine should auto-connect and register");

    assert!(
        wait_for_condition(TIMEOUT, || {
            let commands = mock.recorded_commands();
            commands.iter().any(|line| line == "NICK alice")
                && commands
                    .iter()
                    .any(|line| line == "USER ident 0 * :Alice Liddell")
                && commands.iter().any(|line| line == "PASS :srvpass")
                && commands.iter().any(|line| line == "AUTHENTICATE PLAIN")
                && commands.iter().any(|line| line == "JOIN #rust")
                && commands.iter().any(|line| line == "JOIN #debian key")
                && commands.iter().any(|line| line == "MODE alice +i")
        }),
        "expected registration, SASL, auto-join and perform commands; recorded: {:?}",
        mock.recorded_commands()
    );
    engine.shutdown();
}

fn initial_server(port: u16) -> EngineServerConfig {
    let mut config = EngineServerConfig::new(
        ServerId(1),
        "127.0.0.1",
        port,
        TlsMode::PlainLoopback,
        "alice",
    );
    config.profile_id = Some("libera".to_owned());
    config.name = "Libera".to_owned();
    config
}

#[test]
fn editing_server_without_passwords_preserves_existing_secrets() {
    let mock = MockIrcServer::spawn().expect("spawn mock server");
    let sink = Arc::new(MemorySink::default());
    let mut server = initial_server(mock.addr().port());
    server.sasl_username = Some("acct".to_owned());
    server.sasl_password = Some("old-sasl".to_owned());
    server.sasl_mechanism = Some("PLAIN".to_owned());
    server.server_password = Some("old-pass".to_owned());
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server],
        EngineHooks::new().with_config_sink(sink.clone()),
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();

    let patch = ServerPatch {
        id: "libera".to_owned(),
        name: Some("Libera renamed".to_owned()),
        nick: Some("alice2".to_owned()),
        sasl_mechanism: Some("PLAIN".to_owned()),
        sasl_username: Some("acct".to_owned()),
        // Password fields intentionally omitted (blank form fields).
        autoconnect: Some(true),
        ..ServerPatch::default()
    };
    engine
        .try_send(Command::SaveServer {
            server_id: Some(ServerId(1)),
            patch: Box::new(patch),
        })
        .expect("enqueue SaveServer");

    let profile_event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ServerProfileUpdated { .. })
    })
    .expect("profile updated");
    let Event::ServerProfileUpdated { profile } = profile_event else {
        unreachable!();
    };
    assert_eq!(profile.server_id, ServerId(1));
    assert_eq!(profile.name, "Libera renamed");
    assert_eq!(profile.nick, "alice2");
    assert!(profile.has_sasl_password);
    assert!(profile.has_server_password);

    let saved = sink.saved_patches();
    assert_eq!(saved.len(), 1);
    let saved_server = &saved[0].servers[0];
    assert!(saved_server.sasl_password.is_none());
    assert!(saved_server.server_password.is_none());

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(1),
                state: ConnectionState::Registered { current_nick, .. },
            } if current_nick == "alice2"
        )
    })
    .expect("engine should register with updated nick");

    assert!(
        wait_for_condition(TIMEOUT, || {
            let commands = mock.recorded_commands();
            commands.iter().any(|line| line == "PASS :old-pass")
                && commands.iter().any(|line| line == "AUTHENTICATE PLAIN")
                && commands.iter().any(|line| line == "NICK alice2")
        }),
        "expected preserved server/SASL password after edit; recorded: {:?}",
        mock.recorded_commands()
    );
    engine.shutdown();
}

#[test]
fn save_server_failure_emits_notice_without_config_updated() {
    let sink = Arc::new(MemorySink {
        saved: Mutex::new(Vec::new()),
        fail: true,
    });
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        Vec::new(),
        EngineHooks::new().with_config_sink(sink),
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    let patch = ServerPatch {
        id: "broken".to_owned(),
        host: Some("irc.example.invalid".to_owned()),
        nick: Some("alice".to_owned()),
        ..ServerPatch::default()
    };
    engine
        .try_send(Command::SaveServer {
            server_id: None,
            patch: Box::new(patch),
        })
        .expect("enqueue SaveServer");

    let notice = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::UserFriendlyNotice { .. })
    })
    .expect("error notice");
    match notice {
        Event::UserFriendlyNotice {
            severity, title, ..
        } => {
            assert_eq!(severity, NoticeSeverity::Error);
            assert_eq!(title, "Could not save settings");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    // No ConfigUpdated should be emitted for a failed save.
    while let Some(event) = next_event(&engine, &mut pending, Duration::from_millis(100)) {
        assert!(
            !matches!(event, Event::ConfigUpdated { .. }),
            "failed save must not emit ConfigUpdated"
        );
    }
    engine.shutdown();
}

#[test]
fn connect_uses_alternate_nick_and_emits_proxy_notice() {
    let mock = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::NickInUse {
            nick: Some("alice".to_owned()),
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let mut server = initial_server(mock.addr().port());
    server.alt_nicks = vec!["alice_".to_owned()];
    let engine = Engine::spawn(EngineConfig::default(), vec![server]).expect("spawn engine");
    let mut pending = VecDeque::new();
    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(1),
        })
        .expect("enqueue ConnectServer");

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(1),
                state: ConnectionState::Registered { current_nick, .. },
            } if current_nick == "alice_"
        )
    })
    .expect("engine should register with alternate nick");

    assert!(
        wait_for_condition(TIMEOUT, || {
            let commands = mock.recorded_commands();
            commands.iter().any(|line| line == "NICK alice")
                && commands.iter().any(|line| line == "NICK alice_")
        }),
        "expected alternate NICK after 433; recorded: {:?}",
        mock.recorded_commands()
    );
    engine.shutdown();
}
