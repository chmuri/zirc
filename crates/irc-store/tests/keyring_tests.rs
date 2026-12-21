#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use irc_store::keyring::{
    ArgvSecretTool, KeyringError, clear_args, lookup_args, sasl_account, server_password_account,
    store_args,
};
use irc_store::{
    AppConfig, KEYRING_SERVICE, KeyringBackend, SecretStore, SecretString, ServerConfig,
    load_config_with_backend, save_config_with_backend,
};

struct MockBackend {
    available: bool,
    entries: Mutex<BTreeMap<(String, String), String>>,
    store_fails: AtomicBool,
    lookup_fails: AtomicBool,
    store_calls: AtomicUsize,
    lookup_calls: AtomicUsize,
}

impl MockBackend {
    fn new(available: bool) -> Self {
        Self {
            available,
            entries: Mutex::new(BTreeMap::new()),
            store_fails: AtomicBool::new(false),
            lookup_fails: AtomicBool::new(false),
            store_calls: AtomicUsize::new(0),
            lookup_calls: AtomicUsize::new(0),
        }
    }

    fn lock_entries(&self) -> std::sync::MutexGuard<'_, BTreeMap<(String, String), String>> {
        match self.entries.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn entry(&self, service: &str, account: &str) -> Option<String> {
        self.lock_entries()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
    }

    fn store_calls(&self) -> usize {
        self.store_calls.load(Ordering::SeqCst)
    }

    fn lookup_calls(&self) -> usize {
        self.lookup_calls.load(Ordering::SeqCst)
    }
}

impl KeyringBackend for MockBackend {
    fn available(&self) -> bool {
        self.available
    }

    fn store(&self, service: &str, account: &str, secret: &str) -> Result<(), KeyringError> {
        self.store_calls.fetch_add(1, Ordering::SeqCst);
        if self.store_fails.load(Ordering::SeqCst) {
            return Err(KeyringError::CommandFailed {
                operation: "store",
                code: Some(1),
            });
        }
        self.lock_entries()
            .insert((service.to_owned(), account.to_owned()), secret.to_owned());
        Ok(())
    }

    fn lookup(&self, service: &str, account: &str) -> Result<Option<String>, KeyringError> {
        self.lookup_calls.fetch_add(1, Ordering::SeqCst);
        if self.lookup_fails.load(Ordering::SeqCst) {
            return Err(KeyringError::CommandFailed {
                operation: "lookup",
                code: Some(1),
            });
        }
        Ok(self
            .lock_entries()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned())
    }

    fn clear(&self, service: &str, account: &str) -> Result<(), KeyringError> {
        self.lock_entries()
            .remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }
}

fn temp_config_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "zirc_keyring_test_{tag}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    if let Err(err) = fs::create_dir_all(&dir) {
        panic!("create temp dir failed: {err}");
    }
    dir.join("config.conf")
}

fn config_with_secrets(use_keyring: bool) -> AppConfig {
    let mut config = AppConfig::default();
    config.privacy.use_keyring = use_keyring;
    let mut server = ServerConfig::with_defaults("libera");
    server.name = "Libera.Chat".to_owned();
    server.host = "irc.libera.chat".to_owned();
    server.nick = "alice".to_owned();
    server.sasl_username = Some("alice".to_owned());
    server.sasl_password = Some(SecretString::new("sasl-super-secret"));
    server.server_password = Some(SecretString::new("server-super-secret"));
    config.servers.push(server);
    config
}

#[test]
fn save_and_load_round_trip_through_keyring() {
    let path = temp_config_path("roundtrip");
    let backend = MockBackend::new(true);
    let config = config_with_secrets(true);

    save_config_with_backend(&path, &config, &backend).expect("save with keyring");

    let text = fs::read_to_string(&path).expect("read saved config");
    assert!(!text.contains("sasl-super-secret"));
    assert!(!text.contains("server-super-secret"));
    assert!(text.contains("secret_store = \"keyring\""));
    assert!(text.contains("sasl_password = \"\""));
    assert!(text.contains("server_password = \"\""));
    assert_eq!(
        backend.entry(KEYRING_SERVICE, &sasl_account("libera")),
        Some("sasl-super-secret".to_owned())
    );
    assert_eq!(
        backend.entry(KEYRING_SERVICE, &server_password_account("libera")),
        Some("server-super-secret".to_owned())
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path)
            .expect("config metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let parsed = load_config_with_backend(&path, &backend).expect("load with keyring");
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    assert!(
        parsed.keyring_warnings.is_empty(),
        "{:?}",
        parsed.keyring_warnings
    );
    let server = &parsed.config.servers[0];
    assert_eq!(server.secret_store, SecretStore::Keyring);
    assert_eq!(
        server.sasl_password.as_ref().map(SecretString::expose),
        Some("sasl-super-secret")
    );
    assert_eq!(
        server.server_password.as_ref().map(SecretString::expose),
        Some("server-super-secret")
    );

    let debug = format!("{:?}", parsed.config);
    assert!(!debug.contains("sasl-super-secret"));
    assert!(!debug.contains("server-super-secret"));
    assert!(debug.contains("[REDACTED]"));

    let _ = fs::remove_dir_all(path.parent().expect("temp parent"));
}

#[test]
fn unavailable_backend_falls_back_to_0600_file() {
    let path = temp_config_path("unavailable");
    let backend = MockBackend::new(false);
    let config = config_with_secrets(true);

    save_config_with_backend(&path, &config, &backend).expect("save fallback");
    assert_eq!(backend.store_calls(), 0);

    let text = fs::read_to_string(&path).expect("read saved config");
    assert!(text.contains("sasl_password = \"sasl-super-secret\""));
    assert!(text.contains("server_password = \"server-super-secret\""));
    assert!(text.contains("secret_store = \"file\""));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path)
            .expect("config metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let parsed = load_config_with_backend(&path, &backend).expect("load file fallback");
    assert!(parsed.keyring_warnings.is_empty());
    assert_eq!(
        parsed.config.servers[0]
            .sasl_password
            .as_ref()
            .map(SecretString::expose),
        Some("sasl-super-secret")
    );
    assert_eq!(backend.lookup_calls(), 0);

    let _ = fs::remove_dir_all(path.parent().expect("temp parent"));
}

#[test]
fn store_failure_falls_back_to_file_without_panic() {
    let path = temp_config_path("store_fail");
    let backend = MockBackend::new(true);
    backend.store_fails.store(true, Ordering::SeqCst);
    let config = config_with_secrets(true);

    save_config_with_backend(&path, &config, &backend).expect("save fallback");
    assert!(backend.store_calls() >= 1);

    let text = fs::read_to_string(&path).expect("read saved config");
    assert!(text.contains("sasl_password = \"sasl-super-secret\""));
    assert!(text.contains("secret_store = \"file\""));

    let parsed = load_config_with_backend(&path, &backend).expect("load");
    assert_eq!(
        parsed.config.servers[0]
            .sasl_password
            .as_ref()
            .map(SecretString::expose),
        Some("sasl-super-secret")
    );

    let _ = fs::remove_dir_all(path.parent().expect("temp parent"));
}

#[test]
fn lookup_error_or_missing_entry_warns_and_falls_back() {
    let path = temp_config_path("lookup_fallback");
    let good = MockBackend::new(true);
    let config = config_with_secrets(true);
    save_config_with_backend(&path, &config, &good).expect("save to keyring");

    // Lookup error (e.g. locked keyring / failed command).
    let failing = MockBackend::new(true);
    failing.lookup_fails.store(true, Ordering::SeqCst);
    let parsed = load_config_with_backend(&path, &failing).expect("load with failing lookup");
    assert!(!parsed.keyring_warnings.is_empty());
    assert!(
        parsed
            .keyring_warnings
            .iter()
            .all(|w| !w.contains("super-secret"))
    );
    assert!(parsed.config.servers[0].sasl_password.is_none());
    assert!(parsed.config.servers[0].server_password.is_none());

    // Missing entry.
    let empty = MockBackend::new(true);
    let parsed = load_config_with_backend(&path, &empty).expect("load with missing entry");
    assert!(!parsed.keyring_warnings.is_empty());
    assert!(parsed.config.servers[0].sasl_password.is_none());

    // Unavailable backend during load.
    let unavailable = MockBackend::new(false);
    let parsed = load_config_with_backend(&path, &unavailable).expect("load unavailable");
    assert!(!parsed.keyring_warnings.is_empty());
    assert_eq!(unavailable.lookup_calls(), 0);

    // Config file fallback value is kept when present alongside secret_store = "keyring".
    let fallback_path = temp_config_path("file_fallback");
    fs::write(
        &fallback_path,
        "[server.libera]\nname = \"Libera\"\nhost = \"irc.libera.chat\"\nnick = \"alice\"\nsecret_store = \"keyring\"\nsasl_password = \"file-fallback-secret\"\n",
    )
    .expect("write fallback config");
    let parsed =
        load_config_with_backend(&fallback_path, &failing).expect("load file fallback value");
    assert!(!parsed.keyring_warnings.is_empty());
    assert_eq!(
        parsed.config.servers[0]
            .sasl_password
            .as_ref()
            .map(SecretString::expose),
        Some("file-fallback-secret")
    );
    let debug = format!("{:?}", parsed.config);
    assert!(!debug.contains("file-fallback-secret"));

    let _ = fs::remove_dir_all(path.parent().expect("temp parent"));
    let _ = fs::remove_dir_all(fallback_path.parent().expect("temp parent"));
}

#[test]
fn legacy_plaintext_password_migrates_to_keyring_on_first_save() {
    let path = temp_config_path("migration");
    let legacy = r##"
[server.libera]
name = "Libera.Chat"
host = "irc.libera.chat"
port = 6697
tls = true
nick = "alice"
sasl_username = "alice"
sasl_password = "legacy-secret"
auto_join = ["#rust"]
"##;
    fs::write(&path, legacy).expect("write legacy config");

    let backend = MockBackend::new(true);
    let loaded = load_config_with_backend(&path, &backend).expect("load legacy");
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert!(loaded.keyring_warnings.is_empty());
    assert!(loaded.config.privacy.use_keyring);
    assert_eq!(loaded.config.servers[0].secret_store, SecretStore::File);
    assert_eq!(
        loaded.config.servers[0]
            .sasl_password
            .as_ref()
            .map(SecretString::expose),
        Some("legacy-secret")
    );

    save_config_with_backend(&path, &loaded.config, &backend).expect("save migrated");
    let text = fs::read_to_string(&path).expect("read migrated config");
    assert!(!text.contains("legacy-secret"));
    assert!(text.contains("secret_store = \"keyring\""));
    assert!(text.contains("sasl_password = \"\""));
    assert_eq!(
        backend.entry(KEYRING_SERVICE, &sasl_account("libera")),
        Some("legacy-secret".to_owned())
    );

    let reloaded = load_config_with_backend(&path, &backend).expect("reload migrated");
    assert_eq!(
        reloaded.config.servers[0]
            .sasl_password
            .as_ref()
            .map(SecretString::expose),
        Some("legacy-secret")
    );

    let _ = fs::remove_dir_all(path.parent().expect("temp parent"));
}

#[test]
fn use_keyring_disabled_always_writes_file() {
    let path = temp_config_path("disabled");
    let backend = MockBackend::new(true);
    let config = config_with_secrets(false);

    save_config_with_backend(&path, &config, &backend).expect("save file mode");
    assert_eq!(backend.store_calls(), 0);
    let text = fs::read_to_string(&path).expect("read saved config");
    assert!(text.contains("use_keyring = false"));
    assert!(text.contains("sasl_password = \"sasl-super-secret\""));
    assert!(text.contains("secret_store = \"file\""));

    let parsed = load_config_with_backend(&path, &backend).expect("load");
    assert!(!parsed.config.privacy.use_keyring);
    assert_eq!(
        parsed.config.servers[0]
            .server_password
            .as_ref()
            .map(SecretString::expose),
        Some("server-super-secret")
    );

    let _ = fs::remove_dir_all(path.parent().expect("temp parent"));
}

#[test]
fn argv_builders_never_include_secret_and_missing_tool_is_unavailable() {
    let secret = "argv-never-contains-this-secret";
    let store = store_args("zirc", "libera:sasl", "zirc:libera:sasl");
    assert_eq!(
        store,
        vec![
            "store".to_owned(),
            "--label=zirc:libera:sasl".to_owned(),
            "service".to_owned(),
            "zirc".to_owned(),
            "account".to_owned(),
            "libera:sasl".to_owned(),
        ]
    );
    assert!(store.iter().all(|arg| !arg.contains(secret)));

    assert_eq!(
        lookup_args("zirc", "libera:sasl"),
        vec![
            "lookup".to_owned(),
            "service".to_owned(),
            "zirc".to_owned(),
            "account".to_owned(),
            "libera:sasl".to_owned(),
        ]
    );
    assert_eq!(
        clear_args("zirc", "libera:server_password"),
        vec![
            "clear".to_owned(),
            "service".to_owned(),
            "zirc".to_owned(),
            "account".to_owned(),
            "libera:server_password".to_owned(),
        ]
    );
    assert_eq!(sasl_account("libera"), "libera:sasl");
    assert_eq!(server_password_account("libera"), "libera:server_password");

    let missing = ArgvSecretTool::new("zirc-secret-tool-that-does-not-exist");
    assert!(!missing.available());
    let err = missing
        .store("zirc", "libera:sasl", secret)
        .expect_err("missing tool must fail");
    assert!(!format!("{err}").contains(secret));
    assert!(!format!("{err:?}").contains(secret));
    assert!(missing.lookup("zirc", "libera:sasl").is_err());
    assert!(missing.clear("zirc", "libera:sasl").is_err());
}
