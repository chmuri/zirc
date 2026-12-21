use irc_store::config::{export_config, import_config};
use irc_store::{AppConfig, CONFIG_SCHEMA_VERSION, SecretStore, SecretString, ServerConfig};

fn sample_config_with_secrets() -> AppConfig {
    let mut config = AppConfig::default();
    config.general.language = "en".to_owned();
    config.appearance.theme = "slate".to_owned();
    config.servers.push(ServerConfig {
        id: "libera".to_owned(),
        name: "Libera.Chat".to_owned(),
        host: "irc.libera.chat".to_owned(),
        port: 6697,
        tls: true,
        nick: "zirc_user".to_owned(),
        sasl_username: Some("alice".to_owned()),
        sasl_password: Some(SecretString::new("super-secret-sasl")),
        server_password: Some(SecretString::new("super-secret-server")),
        secret_store: SecretStore::File,
        auto_join: vec!["#rust".to_owned(), "#debian:chan-secret".to_owned()],
        ..ServerConfig::with_defaults("libera")
    });
    config
}

#[test]
fn export_omits_secrets_by_default() {
    let config = sample_config_with_secrets();
    let exported = export_config(&config, false);

    assert!(exported.contains("# Secrets omitted"));
    assert!(!exported.contains("super-secret-sasl"));
    assert!(!exported.contains("super-secret-server"));
    assert!(!exported.contains("chan-secret"));
    assert!(exported.contains("#debian"));
    assert!(exported.contains("irc.libera.chat"));

    let imported = import_config(&exported).expect("exported config should re-import");
    assert_eq!(imported.schema_version, CONFIG_SCHEMA_VERSION);
    assert_eq!(imported.servers.len(), 1);
    assert_eq!(imported.servers[0].sasl_password, None);
    assert_eq!(imported.servers[0].server_password, None);
    assert_eq!(
        imported.servers[0].auto_join,
        vec!["#rust".to_owned(), "#debian".to_owned()]
    );
}

#[test]
fn export_with_secrets_preserves_values_and_warns() {
    let config = sample_config_with_secrets();
    let exported = export_config(&config, true);

    assert!(exported.contains("# WARNING: this export includes secrets"));
    assert!(exported.contains("super-secret-sasl"));
    assert!(exported.contains("super-secret-server"));
    assert!(exported.contains("#debian:chan-secret"));

    let imported = import_config(&exported).expect("exported config with secrets should import");
    assert_eq!(
        imported.servers[0]
            .sasl_password
            .as_ref()
            .map(SecretString::expose),
        Some("super-secret-sasl")
    );
    assert_eq!(
        imported.servers[0]
            .server_password
            .as_ref()
            .map(SecretString::expose),
        Some("super-secret-server")
    );
}

#[test]
fn import_migrates_legacy_v1_config() {
    let v1 = r#"
[ui]
theme = "light"

[server.libera]
host = "irc.libera.chat"
port = 6697
tls = true
nick = "legacy"
"#;
    let imported = import_config(v1).expect("v1 config should migrate");
    assert_eq!(imported.schema_version, CONFIG_SCHEMA_VERSION);
    assert_eq!(imported.appearance.theme, "light");
    assert_eq!(imported.servers.len(), 1);
}

#[test]
fn import_rejects_invalid_config() {
    assert!(import_config("[general]\nschema_version = 0\n").is_err());
    assert!(import_config("[server.libera]\nport = 99999\n").is_err());
    assert!(import_config("[appearance]\nnot_a_key_value_pair\n").is_err());
}
