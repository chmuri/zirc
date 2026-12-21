//! Custom zero-dependency UTF-8 configuration parser and deterministic serializer.
//!
//! Format (schema v2):
//! ```text
//! # Comment line
//! [general]
//! schema_version = 2
//! language = "pl"
//!
//! [appearance]
//! theme = "dark"
//! font_scale = 1
//!
//! [messages]
//! highlights = ["nick", "keyword"]
//! ignored = ["troll"]
//!
//! [shortcuts]
//! open_settings = "Ctrl+,"
//!
//! [history.network.libera]
//! logging = true
//!
//! [privacy]
//! proxy_kind = "socks5"
//! proxy_host = "127.0.0.1"
//! proxy_port = 1080
//!
//! [server.libera]
//! name = "Libera.Chat"
//! host = "irc.libera.chat"
//! port = 6697
//! tls = true
//! nick = "zirc_user"
//! sasl_username = "alice"
//! sasl_password = "secret"
//! auto_join = ["#rust:key", "#debian"]
//! ```
//!
//! Legacy v1 files (`[ui] theme = ...` plus the original 9 server fields) are
//! upgraded transparently by `parse_config` via [`migrate_config`].

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::atomic::write_atomic;
use crate::keyring::{
    ArgvSecretTool, KEYRING_SERVICE, KeyringBackend, sasl_account, server_password_account,
};
use crate::{
    AppConfig, CONFIG_SCHEMA_VERSION, ProxyConfig, ProxyKind, SecretStore, SecretString,
    ServerConfig, StoreError, SystemEventsMode,
};

/// Non-fatal validation warning emitted for unknown sections or keys (forward compatibility).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWarning {
    /// 1-based line number where the unknown entry appeared.
    pub line: usize,
    /// Human-readable warning description.
    pub message: String,
}

/// Result of parsing a configuration file.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedConfig {
    /// Parsed application configuration.
    pub config: AppConfig,
    /// Non-fatal warnings for unknown keys or sections.
    pub warnings: Vec<ConfigWarning>,
    /// Non-fatal keyring resolution warnings (unavailable backend, missing entries, lookup errors).
    pub keyring_warnings: Vec<String>,
}

/// Loads and parses a configuration file from disk, resolving keyring-backed secrets
/// with the default `secret-tool` backend.
///
/// # Errors
///
/// Returns a [`StoreError`] when the file cannot be read or contains invalid syntax.
pub fn load_config(path: &Path) -> Result<ParsedConfig, StoreError> {
    load_config_with_backend(path, &ArgvSecretTool::default())
}

/// Loads and parses a configuration file, resolving keyring-backed secrets via `backend`.
///
/// Servers marked `secret_store = "keyring"` have their secrets looked up in the keyring.
/// On lookup failure or a missing entry the value from the config file is kept (if any)
/// and a non-secret warning is appended to [`ParsedConfig::keyring_warnings`].
///
/// # Errors
///
/// Returns a [`StoreError`] when the file cannot be read or contains invalid syntax.
pub fn load_config_with_backend(
    path: &Path,
    backend: &dyn KeyringBackend,
) -> Result<ParsedConfig, StoreError> {
    let text = fs::read_to_string(path)?;
    let mut parsed = parse_config(&text)?;
    resolve_keyring_secrets(&mut parsed, backend);
    Ok(parsed)
}

/// Serializes and atomically saves `config` to disk with restrictive `0600` permissions on Unix.
///
/// Uses the default `secret-tool` backend to move server secrets to the system keyring
/// when `[privacy] use_keyring = true` and the backend is available.
///
/// # Errors
///
/// Returns a [`StoreError`] when the atomic write fails.
pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), StoreError> {
    save_config_with_backend(path, config, &ArgvSecretTool::default())
}

/// Serializes and atomically saves `config` using `backend` for keyring-backed secrets.
///
/// When `[privacy] use_keyring = true` and `backend.available()` is true, each non-empty
/// server secret is stored in the keyring and the file records `secret_store = "keyring"`
/// with an empty placeholder (`sasl_password = ""` / `server_password = ""`). Otherwise,
/// or on any keyring store failure, secrets fall back to the `0600` config file with
/// `secret_store = "file"`.
///
/// # Errors
///
/// Returns a [`StoreError`] when the atomic write fails.
pub fn save_config_with_backend(
    path: &Path,
    config: &AppConfig,
    backend: &dyn KeyringBackend,
) -> Result<(), StoreError> {
    let prepared = prepare_config_for_save(config, backend);
    let serialized = serialize_config(&prepared);
    write_atomic(path, serialized.as_bytes(), true)
}

fn prepare_config_for_save(config: &AppConfig, backend: &dyn KeyringBackend) -> AppConfig {
    let mut out = config.clone();
    let keyring_enabled = out.privacy.use_keyring;
    let has_any_secret = out.servers.iter().any(|server| {
        server
            .sasl_password
            .as_ref()
            .is_some_and(|value| !value.is_empty())
            || server
                .server_password
                .as_ref()
                .is_some_and(|value| !value.is_empty())
    });
    let backend_available = keyring_enabled && has_any_secret && backend.available();

    for server in &mut out.servers {
        let has_secret = server
            .sasl_password
            .as_ref()
            .is_some_and(|value| !value.is_empty())
            || server
                .server_password
                .as_ref()
                .is_some_and(|value| !value.is_empty());
        if !has_secret || !keyring_enabled || !backend_available {
            server.secret_store = SecretStore::File;
            continue;
        }

        let mut all_stored = true;
        if let Some(pass) = &server.sasl_password {
            if !pass.is_empty() {
                let account = sasl_account(&server.id);
                if backend
                    .store(KEYRING_SERVICE, &account, pass.expose())
                    .is_err()
                {
                    all_stored = false;
                }
            }
        }
        if let Some(pass) = &server.server_password {
            if !pass.is_empty() {
                let account = server_password_account(&server.id);
                if backend
                    .store(KEYRING_SERVICE, &account, pass.expose())
                    .is_err()
                {
                    all_stored = false;
                }
            }
        }
        server.secret_store = if all_stored {
            SecretStore::Keyring
        } else {
            SecretStore::File
        };
    }

    out
}

fn resolve_keyring_secrets(parsed: &mut ParsedConfig, backend: &dyn KeyringBackend) {
    let needs_lookup = parsed.config.servers.iter().any(|server| {
        server.secret_store == SecretStore::Keyring
            && (server.sasl_password.is_some() || server.server_password.is_some())
    });
    if !needs_lookup {
        return;
    }

    let available = backend.available();
    for server in &mut parsed.config.servers {
        if server.secret_store != SecretStore::Keyring {
            continue;
        }
        let server_id = server.id.clone();

        if server.sasl_password.is_some() {
            if !available {
                fallback_secret(&mut server.sasl_password);
                parsed.keyring_warnings.push(format!(
                    "system keyring unavailable; server '{server_id}' sasl_password falls back to config file"
                ));
            } else {
                let account = sasl_account(&server_id);
                match backend.lookup(KEYRING_SERVICE, &account) {
                    Ok(Some(secret)) if !secret.is_empty() => {
                        server.sasl_password = Some(SecretString::new(secret));
                    }
                    Ok(Some(_)) => {
                        fallback_secret(&mut server.sasl_password);
                        parsed.keyring_warnings.push(format!(
                            "empty keyring entry for server '{server_id}' sasl_password; using config file fallback"
                        ));
                    }
                    Ok(None) => {
                        fallback_secret(&mut server.sasl_password);
                        parsed.keyring_warnings.push(format!(
                            "keyring entry missing for server '{server_id}' sasl_password; using config file fallback"
                        ));
                    }
                    Err(err) => {
                        fallback_secret(&mut server.sasl_password);
                        parsed.keyring_warnings.push(format!(
                            "keyring lookup failed for server '{server_id}' sasl_password ({err}); using config file fallback"
                        ));
                    }
                }
            }
        }

        if server.server_password.is_some() {
            if !available {
                fallback_secret(&mut server.server_password);
                parsed.keyring_warnings.push(format!(
                    "system keyring unavailable; server '{server_id}' server_password falls back to config file"
                ));
            } else {
                let account = server_password_account(&server_id);
                match backend.lookup(KEYRING_SERVICE, &account) {
                    Ok(Some(secret)) if !secret.is_empty() => {
                        server.server_password = Some(SecretString::new(secret));
                    }
                    Ok(Some(_)) => {
                        fallback_secret(&mut server.server_password);
                        parsed.keyring_warnings.push(format!(
                            "empty keyring entry for server '{server_id}' server_password; using config file fallback"
                        ));
                    }
                    Ok(None) => {
                        fallback_secret(&mut server.server_password);
                        parsed.keyring_warnings.push(format!(
                            "keyring entry missing for server '{server_id}' server_password; using config file fallback"
                        ));
                    }
                    Err(err) => {
                        fallback_secret(&mut server.server_password);
                        parsed.keyring_warnings.push(format!(
                            "keyring lookup failed for server '{server_id}' server_password ({err}); using config file fallback"
                        ));
                    }
                }
            }
        }
    }
}

fn fallback_secret(slot: &mut Option<SecretString>) {
    let keep_file_value = slot
        .as_ref()
        .is_some_and(|value| !value.expose().is_empty());
    if !keep_file_value {
        *slot = None;
    }
}

/// Upgrades a parsed configuration to the current schema version while preserving
/// existing networks, secrets, and explicitly configured values.
///
/// All new sections are already initialized with their defaults while parsing,
/// so v1→v2 migration only needs to bump the version marker. A configuration
/// claiming a newer version is left untouched (forward compatibility).
#[must_use]
pub fn migrate_config(config: AppConfig) -> AppConfig {
    if config.schema_version < CONFIG_SCHEMA_VERSION {
        AppConfig {
            schema_version: CONFIG_SCHEMA_VERSION,
            ..config
        }
    } else {
        config
    }
}

/// Maximum accepted size for an imported configuration payload (256 KiB).
const MAX_IMPORT_BYTES: usize = 256 * 1024;

/// Exports `config` as deterministic UTF-8 configuration text.
///
/// When `include_secrets` is `false` (the default for safe backups and sharing),
/// `sasl_password`, `server_password`, and channel keys in `auto_join` (`#chan:key`)
/// are omitted and a comment documenting the omission is prepended.
/// When `include_secrets` is `true`, secrets are preserved with a warning header.
#[must_use]
pub fn export_config(config: &AppConfig, include_secrets: bool) -> String {
    if include_secrets {
        let mut out = String::from(
            "# WARNING: this export includes secrets; store it securely (chmod 0600)\n",
        );
        out.push_str(&serialize_config(config));
        return out;
    }

    let mut sanitized = config.clone();
    for server in &mut sanitized.servers {
        server.sasl_password = None;
        server.server_password = None;
        server.auto_join = server
            .auto_join
            .iter()
            .map(|entry| ServerConfig::split_auto_join(entry).0.to_owned())
            .collect();
    }

    let mut out = String::from(
        "# Secrets omitted (sasl_password, server_password, and channel keys were stripped)\n",
    );
    out.push_str(&serialize_config(&sanitized));
    out
}

/// Parses, validates, and migrates an imported UTF-8 configuration string.
///
/// # Errors
///
/// Returns a [`StoreError::Parse`] if the input exceeds [`MAX_IMPORT_BYTES`],
/// contains invalid syntax, or declares an invalid `schema_version` (`0`).
pub fn import_config(text: &str) -> Result<AppConfig, StoreError> {
    if text.len() > MAX_IMPORT_BYTES {
        return Err(StoreError::Parse {
            line: 1,
            message: format!("import payload exceeds {MAX_IMPORT_BYTES} bytes limit"),
        });
    }
    for (idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "schema_version" && strip_inline_comment(value.trim()) == "0" {
                return Err(StoreError::Parse {
                    line: idx + 1,
                    message: "invalid schema_version 0".to_string(),
                });
            }
        }
    }
    let parsed = parse_config(text)?;
    Ok(parsed.config)
}

/// Deterministically serializes `config` into UTF-8 text.
#[must_use]
pub fn serialize_config(config: &AppConfig) -> String {
    let mut out = String::new();
    out.push_str("# zirc configuration (UTF-8)\n");

    out.push_str("\n[general]\n");
    let version = config.schema_version.max(CONFIG_SCHEMA_VERSION);
    let _ = writeln!(out, "schema_version = {version}");
    let _ = writeln!(
        out,
        "language = {}",
        format_quoted(&config.general.language)
    );
    let _ = writeln!(out, "close_to_tray = {}", config.general.close_to_tray);
    let _ = writeln!(out, "autostart = {}", config.general.autostart);
    let _ = writeln!(out, "confirm_close = {}", config.general.confirm_close);
    let _ = writeln!(
        out,
        "link_behavior = {}",
        format_quoted(&config.general.link_behavior)
    );

    out.push_str("\n[appearance]\n");
    let _ = writeln!(out, "theme = {}", format_quoted(&config.appearance.theme));
    let _ = writeln!(
        out,
        "density = {}",
        format_quoted(&config.appearance.density)
    );
    let _ = writeln!(out, "font_scale = {}", config.appearance.font_scale);
    let _ = writeln!(out, "ui_font_size = {}", config.appearance.ui_font_size);
    let _ = writeln!(out, "chat_font_size = {}", config.appearance.chat_font_size);
    let _ = writeln!(
        out,
        "time_format = {}",
        format_quoted(&config.appearance.time_format)
    );
    let _ = writeln!(out, "nick_colors = {}", config.appearance.nick_colors);
    let _ = writeln!(out, "avatars = {}", config.appearance.avatars);
    let _ = writeln!(
        out,
        "panel_visibility = {}",
        format_quoted(&config.appearance.panel_visibility)
    );
    let _ = writeln!(out, "jumbo_emoji = {}", config.appearance.jumbo_emoji);
    let _ = writeln!(
        out,
        "emoji_style = {}",
        format_quoted(&config.appearance.emoji_style)
    );
    let _ = writeln!(
        out,
        "skin_tone = {}",
        format_quoted(&config.appearance.skin_tone)
    );

    out.push_str("\n[messages]\n");
    let _ = writeln!(
        out,
        "highlights = {}",
        format_string_list(&config.messages.highlights)
    );
    let _ = writeln!(
        out,
        "system_events = {}",
        format_quoted(config.messages.system_events.as_str())
    );
    let _ = writeln!(
        out,
        "enter_mode = {}",
        format_quoted(&config.messages.enter_mode)
    );
    let _ = writeln!(
        out,
        "long_message_mode = {}",
        format_quoted(&config.messages.long_message_mode)
    );
    let _ = writeln!(out, "mirc_colors = {}", config.messages.mirc_colors);
    let _ = writeln!(
        out,
        "auto_ascii_emotes = {}",
        config.messages.auto_ascii_emotes
    );
    let _ = writeln!(
        out,
        "show_nsfw_emotes = {}",
        config.messages.show_nsfw_emotes
    );
    let _ = writeln!(
        out,
        "ignored = {}",
        format_string_list(&config.messages.ignored)
    );
    let _ = writeln!(
        out,
        "default_part = {}",
        format_quoted(&config.messages.default_part)
    );
    let _ = writeln!(
        out,
        "default_quit = {}",
        format_quoted(&config.messages.default_quit)
    );
    let caps = &config.messages.caps;
    let _ = writeln!(out, "cap_echo_message = {}", caps.echo_message);
    let _ = writeln!(out, "cap_message_tags = {}", caps.message_tags);
    let _ = writeln!(out, "cap_chathistory = {}", caps.chathistory);
    let _ = writeln!(out, "cap_typing = {}", caps.typing);
    let _ = writeln!(out, "cap_draft_reply = {}", caps.draft_reply);
    let _ = writeln!(out, "cap_draft_react = {}", caps.draft_react);
    let _ = writeln!(out, "cap_labeled_response = {}", caps.labeled_response);
    let _ = writeln!(out, "cap_away_notify = {}", caps.away_notify);

    out.push_str("\n[notifications]\n");
    let n = &config.notifications;
    let _ = writeln!(out, "enabled = {}", n.enabled);
    let _ = writeln!(out, "mentions_only = {}", n.mentions_only);
    let _ = writeln!(out, "dm = {}", n.dm);
    let _ = writeln!(out, "sounds = {}", n.sounds);
    let _ = writeln!(out, "dnd = {}", n.dnd);
    let _ = writeln!(out, "badge = {}", n.badge);
    let _ = writeln!(out, "active_window_suppress = {}", n.active_window_suppress);

    out.push_str("\n[shortcuts]\n");
    for (action, keys) in &config.shortcuts.overrides {
        let _ = writeln!(out, "{action} = {}", format_quoted(keys));
    }

    out.push_str("\n[history]\n");
    let _ = writeln!(out, "logging = {}", config.history.logging);
    let _ = writeln!(out, "retention_days = {}", config.history.retention_days);
    let _ = writeln!(
        out,
        "export_format = {}",
        format_quoted(&config.history.export_format)
    );
    let _ = writeln!(out, "history_lines = {}", config.history.history_lines);
    for (network, over) in &config.history.per_network {
        out.push('\n');
        let _ = writeln!(out, "[history.network.{network}]");
        if let Some(logging) = over.logging {
            let _ = writeln!(out, "logging = {logging}");
        }
        if let Some(days) = over.retention_days {
            let _ = writeln!(out, "retention_days = {days}");
        }
    }

    out.push_str("\n[privacy]\n");
    if let Some(proxy) = &config.privacy.proxy {
        write_proxy(&mut out, proxy);
    }
    let _ = writeln!(
        out,
        "tls_policy = {}",
        format_quoted(&config.privacy.tls_policy)
    );
    let _ = writeln!(out, "previews = {}", config.privacy.previews);
    let _ = writeln!(out, "send_typing = {}", config.privacy.send_typing);
    let _ = writeln!(out, "sanitize = {}", config.privacy.sanitize);
    let _ = writeln!(out, "use_keyring = {}", config.privacy.use_keyring);

    out.push_str("\n[advanced]\n");
    let _ = writeln!(out, "raw_log = {}", config.advanced.raw_log);
    let _ = writeln!(
        out,
        "log_level = {}",
        format_quoted(&config.advanced.log_level)
    );

    for server in &config.servers {
        out.push('\n');
        let _ = writeln!(out, "[server.{}]", server.id);
        let _ = writeln!(out, "name = {}", format_quoted(&server.name));
        let _ = writeln!(out, "host = {}", format_quoted(&server.host));
        let _ = writeln!(out, "port = {}", server.port);
        let _ = writeln!(out, "tls = {}", server.tls);
        let _ = writeln!(out, "nick = {}", format_quoted(&server.nick));
        let _ = writeln!(out, "alt_nicks = {}", format_string_list(&server.alt_nicks));
        if let Some(ref username) = server.username {
            let _ = writeln!(out, "username = {}", format_quoted(username));
        }
        if let Some(ref realname) = server.realname {
            let _ = writeln!(out, "realname = {}", format_quoted(realname));
        }
        let _ = writeln!(
            out,
            "secret_store = {}",
            format_quoted(server.secret_store.as_str())
        );
        if let Some(ref user) = server.sasl_username {
            let _ = writeln!(out, "sasl_username = {}", format_quoted(user));
        }
        if let Some(ref pass) = server.sasl_password {
            let value = if server.secret_store == SecretStore::Keyring {
                ""
            } else {
                pass.expose()
            };
            let _ = writeln!(out, "sasl_password = {}", format_quoted(value));
        }
        if let Some(ref mechanism) = server.sasl_mechanism {
            let _ = writeln!(out, "sasl_mechanism = {}", format_quoted(mechanism));
        }
        if let Some(ref pass) = server.server_password {
            let value = if server.secret_store == SecretStore::Keyring {
                ""
            } else {
                pass.expose()
            };
            let _ = writeln!(out, "server_password = {}", format_quoted(value));
        }
        let _ = writeln!(out, "autoconnect = {}", server.autoconnect);
        let _ = writeln!(out, "perform = {}", format_string_list(&server.perform));
        let _ = writeln!(out, "reconnect = {}", server.reconnect);
        if let Some(proxy) = &server.proxy {
            write_proxy(&mut out, proxy);
        }
        let _ = writeln!(out, "encoding = {}", format_quoted(&server.encoding));
        let _ = writeln!(out, "byte_limit = {}", server.byte_limit);
        let _ = writeln!(out, "auto_join = {}", format_string_list(&server.auto_join));
    }

    out
}

fn write_proxy(out: &mut String, proxy: &ProxyConfig) {
    let _ = writeln!(out, "proxy_kind = {}", format_quoted(proxy.kind.as_str()));
    let _ = writeln!(out, "proxy_host = {}", format_quoted(&proxy.host));
    let _ = writeln!(out, "proxy_port = {}", proxy.port);
}

fn format_string_list(items: &[String]) -> String {
    let mut out = String::new();
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&format_quoted(item));
    }
    out.push(']');
    out
}

enum Section {
    None,
    General,
    Appearance,
    Messages,
    Notifications,
    Shortcuts,
    History,
    HistoryNetwork(String),
    Privacy,
    Advanced,
    Ui,
    Server(usize),
    Unknown(String),
}

/// Parses a UTF-8 configuration string into [`ParsedConfig`].
///
/// Legacy v1 inputs are migrated to the current schema transparently. Files
/// declaring a newer `schema_version` are preserved as-is (with a warning) so
/// unknown future settings are not silently downgraded on load.
pub fn parse_config(input: &str) -> Result<ParsedConfig, StoreError> {
    let mut config = AppConfig::default();
    let mut warnings = Vec::new();
    let mut section = Section::None;
    let mut saw_schema_version = false;
    let mut schema_version_line = 0usize;

    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let header = inner.trim();
            if header.is_empty() {
                return Err(StoreError::Parse {
                    line: line_no,
                    message: "empty section header".to_string(),
                });
            }
            if header == "general" {
                section = Section::General;
            } else if header == "appearance" {
                section = Section::Appearance;
            } else if header == "messages" {
                section = Section::Messages;
            } else if header == "notifications" {
                section = Section::Notifications;
            } else if header == "shortcuts" {
                section = Section::Shortcuts;
            } else if header == "history" {
                section = Section::History;
            } else if let Some(id) = header.strip_prefix("history.network.") {
                let id = id.trim();
                if id.is_empty() {
                    return Err(StoreError::Parse {
                        line: line_no,
                        message: "empty network identifier in section header".to_string(),
                    });
                }
                config.history.per_network.entry(id.to_owned()).or_default();
                section = Section::HistoryNetwork(id.to_owned());
            } else if header == "privacy" {
                section = Section::Privacy;
            } else if header == "advanced" {
                section = Section::Advanced;
            } else if header == "ui" {
                // Legacy v1 section, mapped into `[appearance] theme`.
                section = Section::Ui;
            } else if let Some(id) = header.strip_prefix("server.") {
                let id = id.trim();
                if id.is_empty() {
                    return Err(StoreError::Parse {
                        line: line_no,
                        message: "empty server identifier in section header".to_string(),
                    });
                }
                let pos = if let Some(existing) = config.servers.iter().position(|s| s.id == id) {
                    existing
                } else {
                    config.servers.push(ServerConfig::with_defaults(id));
                    config.servers.len() - 1
                };
                section = Section::Server(pos);
            } else {
                warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown section [{header}] ignored"),
                });
                section = Section::Unknown(header.to_string());
            }
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            return Err(StoreError::Parse {
                line: line_no,
                message: "expected 'key = value' or '[section]'".to_string(),
            });
        };
        let key = key.trim();
        let value = strip_inline_comment(value.trim());

        match &mut section {
            Section::None => {
                warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("key '{key}' outside of any section ignored"),
                });
            }
            Section::General => match key {
                "schema_version" => {
                    config.schema_version = parse_u32(value, line_no, "schema_version")?;
                    saw_schema_version = true;
                    schema_version_line = line_no;
                }
                "language" => config.general.language = parse_string(value, line_no)?,
                "close_to_tray" => config.general.close_to_tray = parse_bool(value, line_no)?,
                "autostart" => config.general.autostart = parse_bool(value, line_no)?,
                "confirm_close" => config.general.confirm_close = parse_bool(value, line_no)?,
                "link_behavior" => config.general.link_behavior = parse_string(value, line_no)?,
                _ => warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown key '{key}' in [general] ignored"),
                }),
            },
            Section::Appearance => {
                let appearance = &mut config.appearance;
                match key {
                    "theme" => appearance.theme = parse_string(value, line_no)?,
                    "density" => appearance.density = parse_string(value, line_no)?,
                    "font_scale" => {
                        let parsed = value.parse::<f32>().map_err(|_| StoreError::Parse {
                            line: line_no,
                            message: format!("invalid font_scale '{value}'"),
                        })?;
                        if !parsed.is_finite() || !(0.75..=2.0).contains(&parsed) {
                            return Err(StoreError::Parse {
                                line: line_no,
                                message: "font_scale must be between 0.75 and 2.0".to_string(),
                            });
                        }
                        appearance.font_scale = parsed;
                    }
                    "ui_font_size" => {
                        appearance.ui_font_size = parse_u32(value, line_no, "ui_font_size")?;
                    }
                    "chat_font_size" => {
                        appearance.chat_font_size = parse_u32(value, line_no, "chat_font_size")?;
                    }
                    "time_format" => appearance.time_format = parse_string(value, line_no)?,
                    "nick_colors" => appearance.nick_colors = parse_bool(value, line_no)?,
                    "avatars" => appearance.avatars = parse_bool(value, line_no)?,
                    "panel_visibility" => {
                        appearance.panel_visibility = parse_string(value, line_no)?;
                    }
                    "jumbo_emoji" => appearance.jumbo_emoji = parse_bool(value, line_no)?,
                    "emoji_style" => {
                        let parsed = parse_string(value, line_no)?;
                        if parsed != "system" {
                            return Err(StoreError::Parse {
                                line: line_no,
                                message: "emoji_style must be 'system'".to_string(),
                            });
                        }
                        appearance.emoji_style = parsed;
                    }
                    "skin_tone" => {
                        let parsed = parse_string(value, line_no)?;
                        if !matches!(
                            parsed.as_str(),
                            "none" | "light" | "medium-light" | "medium" | "medium-dark" | "dark"
                        ) {
                            return Err(StoreError::Parse {
                                line: line_no,
                                message: "invalid skin_tone".to_string(),
                            });
                        }
                        appearance.skin_tone = parsed;
                    }
                    _ => warnings.push(ConfigWarning {
                        line: line_no,
                        message: format!("unknown key '{key}' in [appearance] ignored"),
                    }),
                }
            }
            Section::Messages => {
                let messages = &mut config.messages;
                match key {
                    "highlights" => messages.highlights = parse_string_list(value, line_no)?,
                    "system_events" => {
                        let parsed_str = parse_string(value, line_no)?;
                        messages.system_events =
                            SystemEventsMode::parse(&parsed_str).ok_or_else(|| StoreError::Parse {
                                line: line_no,
                                message: format!(
                                    "invalid system_events mode '{parsed_str}' (expected 'all', 'smart' or 'hidden')"
                                ),
                            })?;
                    }
                    "enter_mode" => messages.enter_mode = parse_string(value, line_no)?,
                    "long_message_mode" => {
                        messages.long_message_mode = parse_string(value, line_no)?;
                    }
                    "mirc_colors" => messages.mirc_colors = parse_bool(value, line_no)?,
                    "auto_ascii_emotes" => messages.auto_ascii_emotes = parse_bool(value, line_no)?,
                    "show_nsfw_emotes" => messages.show_nsfw_emotes = parse_bool(value, line_no)?,
                    "ignored" => messages.ignored = parse_string_list(value, line_no)?,
                    "default_part" => messages.default_part = parse_string(value, line_no)?,
                    "default_quit" => messages.default_quit = parse_string(value, line_no)?,
                    "cap_echo_message" => {
                        messages.caps.echo_message = parse_bool(value, line_no)?;
                    }
                    "cap_message_tags" => {
                        messages.caps.message_tags = parse_bool(value, line_no)?;
                    }
                    "cap_chathistory" => {
                        messages.caps.chathistory = parse_bool(value, line_no)?;
                    }
                    "cap_typing" => messages.caps.typing = parse_bool(value, line_no)?,
                    "cap_draft_reply" => {
                        messages.caps.draft_reply = parse_bool(value, line_no)?;
                    }
                    "cap_draft_react" => {
                        messages.caps.draft_react = parse_bool(value, line_no)?;
                    }
                    "cap_labeled_response" => {
                        messages.caps.labeled_response = parse_bool(value, line_no)?;
                    }
                    "cap_away_notify" => {
                        messages.caps.away_notify = parse_bool(value, line_no)?;
                    }
                    _ => warnings.push(ConfigWarning {
                        line: line_no,
                        message: format!("unknown key '{key}' in [messages] ignored"),
                    }),
                }
            }
            Section::Notifications => {
                let n = &mut config.notifications;
                match key {
                    "enabled" => n.enabled = parse_bool(value, line_no)?,
                    "mentions_only" => n.mentions_only = parse_bool(value, line_no)?,
                    "dm" => n.dm = parse_bool(value, line_no)?,
                    "sounds" => n.sounds = parse_bool(value, line_no)?,
                    "dnd" => n.dnd = parse_bool(value, line_no)?,
                    "badge" => n.badge = parse_bool(value, line_no)?,
                    "active_window_suppress" => {
                        n.active_window_suppress = parse_bool(value, line_no)?;
                    }
                    _ => warnings.push(ConfigWarning {
                        line: line_no,
                        message: format!("unknown key '{key}' in [notifications] ignored"),
                    }),
                }
            }
            Section::Shortcuts => {
                if key.is_empty() {
                    return Err(StoreError::Parse {
                        line: line_no,
                        message: "empty shortcut identifier".to_string(),
                    });
                }
                config
                    .shortcuts
                    .overrides
                    .insert(key.to_owned(), parse_string(value, line_no)?);
            }
            Section::History => match key {
                "logging" => config.history.logging = parse_bool(value, line_no)?,
                "retention_days" => {
                    config.history.retention_days = parse_u32(value, line_no, "retention_days")?;
                }
                "export_format" => config.history.export_format = parse_string(value, line_no)?,
                "history_lines" => {
                    config.history.history_lines =
                        parse_u32(value, line_no, "history_lines")? as usize;
                }
                _ => warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown key '{key}' in [history] ignored"),
                }),
            },
            Section::HistoryNetwork(network) => {
                let over = config
                    .history
                    .per_network
                    .entry(network.clone())
                    .or_default();
                match key {
                    "logging" => over.logging = Some(parse_bool(value, line_no)?),
                    "retention_days" => {
                        over.retention_days = Some(parse_u32(value, line_no, "retention_days")?);
                    }
                    _ => warnings.push(ConfigWarning {
                        line: line_no,
                        message: format!(
                            "unknown key '{key}' in [history.network.{network}] ignored"
                        ),
                    }),
                }
            }
            Section::Privacy => {
                let p = &mut config.privacy;
                match key {
                    "proxy_kind" => {
                        let parsed = parse_string(value, line_no)?;
                        p.proxy.get_or_insert_with(ProxyConfig::default).kind =
                            ProxyKind::parse(&parsed).ok_or_else(|| StoreError::Parse {
                                line: line_no,
                                message: format!(
                                    "invalid proxy_kind '{parsed}' (expected 'socks5' or 'http')"
                                ),
                            })?;
                    }
                    "proxy_host" => {
                        p.proxy.get_or_insert_with(ProxyConfig::default).host =
                            parse_string(value, line_no)?;
                    }
                    "proxy_port" => {
                        p.proxy.get_or_insert_with(ProxyConfig::default).port =
                            parse_port(value, line_no)?;
                    }
                    "tls_policy" => p.tls_policy = parse_string(value, line_no)?,
                    "previews" => p.previews = parse_bool(value, line_no)?,
                    "send_typing" => p.send_typing = parse_bool(value, line_no)?,
                    "sanitize" => p.sanitize = parse_bool(value, line_no)?,
                    "use_keyring" => p.use_keyring = parse_bool(value, line_no)?,
                    _ => warnings.push(ConfigWarning {
                        line: line_no,
                        message: format!("unknown key '{key}' in [privacy] ignored"),
                    }),
                }
            }
            Section::Advanced => match key {
                "raw_log" => config.advanced.raw_log = parse_bool(value, line_no)?,
                "log_level" => config.advanced.log_level = parse_string(value, line_no)?,
                _ => warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown key '{key}' in [advanced] ignored"),
                }),
            },
            Section::Ui => match key {
                "theme" => config.appearance.theme = parse_string(value, line_no)?,
                _ => warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown key '{key}' in [ui] ignored"),
                }),
            },
            Section::Server(pos) => {
                let server = &mut config.servers[*pos];
                match key {
                    "name" => server.name = parse_string(value, line_no)?,
                    "host" => server.host = parse_string(value, line_no)?,
                    "port" => server.port = parse_port(value, line_no)?,
                    "tls" => server.tls = parse_bool(value, line_no)?,
                    "nick" => server.nick = parse_string(value, line_no)?,
                    "alt_nicks" => server.alt_nicks = parse_string_list(value, line_no)?,
                    "username" => server.username = Some(parse_string(value, line_no)?),
                    "realname" => server.realname = Some(parse_string(value, line_no)?),
                    "sasl_username" => server.sasl_username = Some(parse_string(value, line_no)?),
                    "sasl_password" => {
                        server.sasl_password =
                            Some(SecretString::new(parse_string(value, line_no)?));
                    }
                    "sasl_mechanism" => {
                        server.sasl_mechanism = Some(parse_string(value, line_no)?);
                    }
                    "server_password" => {
                        server.server_password =
                            Some(SecretString::new(parse_string(value, line_no)?));
                    }
                    "secret_store" => {
                        let parsed = parse_string(value, line_no)?;
                        server.secret_store =
                            SecretStore::parse(&parsed).ok_or_else(|| StoreError::Parse {
                                line: line_no,
                                message: format!(
                                    "invalid secret_store '{parsed}' (expected 'file' or 'keyring')"
                                ),
                            })?;
                    }
                    "autoconnect" => server.autoconnect = parse_bool(value, line_no)?,
                    "perform" => server.perform = parse_string_list(value, line_no)?,
                    "reconnect" => server.reconnect = parse_bool(value, line_no)?,
                    "proxy_kind" => {
                        let parsed = parse_string(value, line_no)?;
                        server.proxy.get_or_insert_with(ProxyConfig::default).kind =
                            ProxyKind::parse(&parsed).ok_or_else(|| StoreError::Parse {
                                line: line_no,
                                message: format!(
                                    "invalid proxy_kind '{parsed}' (expected 'socks5' or 'http')"
                                ),
                            })?;
                    }
                    "proxy_host" => {
                        server.proxy.get_or_insert_with(ProxyConfig::default).host =
                            parse_string(value, line_no)?;
                    }
                    "proxy_port" => {
                        server.proxy.get_or_insert_with(ProxyConfig::default).port =
                            parse_port(value, line_no)?;
                    }
                    "encoding" => server.encoding = parse_string(value, line_no)?,
                    "byte_limit" => {
                        let parsed = value.parse::<usize>().map_err(|_| StoreError::Parse {
                            line: line_no,
                            message: format!("invalid byte_limit '{value}'"),
                        })?;
                        if parsed == 0 {
                            return Err(StoreError::Parse {
                                line: line_no,
                                message: "byte_limit must be greater than zero".to_string(),
                            });
                        }
                        server.byte_limit = parsed;
                    }
                    "auto_join" => server.auto_join = parse_string_list(value, line_no)?,
                    _ => warnings.push(ConfigWarning {
                        line: line_no,
                        message: format!("unknown key '{key}' in [server.{}] ignored", server.id),
                    }),
                }
            }
            Section::Unknown(name) => {
                warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown key '{key}' in [{name}] ignored"),
                });
            }
        }
    }

    if !saw_schema_version {
        config.schema_version = 1;
    }
    if config.schema_version > CONFIG_SCHEMA_VERSION {
        warnings.push(ConfigWarning {
            line: schema_version_line.max(1),
            message: format!(
                "configuration schema_version {} is newer than supported {}; preserving file without migration",
                config.schema_version, CONFIG_SCHEMA_VERSION
            ),
        });
    } else {
        config = migrate_config(config);
    }

    Ok(ParsedConfig {
        config,
        warnings,
        keyring_warnings: Vec::new(),
    })
}

fn format_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn strip_inline_comment(value: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return value[..idx].trim_end(),
            _ => {}
        }
    }
    value
}

fn parse_bool(value: &str, line: usize) -> Result<bool, StoreError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(StoreError::Parse {
            line,
            message: format!("invalid boolean '{value}', expected 'true' or 'false'"),
        }),
    }
}

fn parse_u32(value: &str, line: usize, field: &str) -> Result<u32, StoreError> {
    value.parse::<u32>().map_err(|_| StoreError::Parse {
        line,
        message: format!("invalid {field} '{value}'"),
    })
}

fn parse_port(value: &str, line: usize) -> Result<u16, StoreError> {
    let port = value.parse::<u16>().map_err(|_| StoreError::Parse {
        line,
        message: format!("invalid port number '{value}'"),
    })?;
    if port == 0 {
        return Err(StoreError::Parse {
            line,
            message: "port must be between 1 and 65535".to_string(),
        });
    }
    Ok(port)
}

fn parse_string(value: &str, line: usize) -> Result<String, StoreError> {
    if let Some(rest) = value.strip_prefix('"') {
        let (parsed, remaining) = parse_quoted_prefix(rest, line)?;
        if !remaining.trim().is_empty() {
            return Err(StoreError::Parse {
                line,
                message: "unexpected trailing characters after closing quote".to_string(),
            });
        }
        Ok(parsed)
    } else {
        Ok(value.to_string())
    }
}

fn parse_quoted_prefix(rest: &str, line: usize) -> Result<(String, &str), StoreError> {
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Ok((out, &rest[idx + 1..])),
            '\\' => {
                let (_, esc) = chars.next().ok_or_else(|| StoreError::Parse {
                    line,
                    message: "unterminated escape sequence".to_string(),
                })?;
                match esc {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => {
                        return Err(StoreError::Parse {
                            line,
                            message: format!("unknown escape sequence '\\{other}'"),
                        });
                    }
                }
            }
            other => out.push(other),
        }
    }
    Err(StoreError::Parse {
        line,
        message: "unterminated quoted string".to_string(),
    })
}

fn parse_string_list(value: &str, line: usize) -> Result<Vec<String>, StoreError> {
    let Some(mut rest) = value.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(StoreError::Parse {
            line,
            message: "expected list syntax '[...]'".to_string(),
        });
    };
    rest = rest.trim();
    if rest.is_empty() {
        return Ok(Vec::new());
    }

    let mut items = Vec::new();
    loop {
        rest = rest.trim_start();
        let (item, after) = if let Some(quoted) = rest.strip_prefix('"') {
            parse_quoted_prefix(quoted, line)?
        } else {
            match rest.find(',') {
                Some(pos) => (rest[..pos].trim().to_string(), &rest[pos..]),
                None => (rest.trim().to_string(), ""),
            }
        };
        items.push(item);

        let after = after.trim_start();
        if after.is_empty() {
            break;
        }
        let Some(next) = after.strip_prefix(',') else {
            return Err(StoreError::Parse {
                line,
                message: "expected ',' between list items".to_string(),
            });
        };
        rest = next;
        if rest.trim().is_empty() {
            break;
        }
    }

    Ok(items)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::{
        AdvancedConfig, AppearanceConfig, CapToggles, GeneralConfig, HistoryConfig,
        HistoryOverride, MessagesConfig, NotificationsConfig, PrivacyConfig, ShortcutsConfig,
    };

    use super::*;

    fn sample_full_config() -> AppConfig {
        let mut overrides = BTreeMap::new();
        overrides.insert("open_settings".to_owned(), "Ctrl+,".to_owned());
        overrides.insert("quick_switch".to_owned(), "Ctrl+K".to_owned());
        let mut per_network = BTreeMap::new();
        per_network.insert(
            "libera".to_owned(),
            HistoryOverride {
                logging: Some(false),
                retention_days: Some(14),
            },
        );
        AppConfig {
            schema_version: CONFIG_SCHEMA_VERSION,
            general: GeneralConfig {
                language: "en".to_owned(),
                close_to_tray: true,
                autostart: true,
                confirm_close: false,
                link_behavior: "copy".to_owned(),
            },
            appearance: AppearanceConfig {
                theme: "high-contrast".to_owned(),
                density: "compact".to_owned(),
                font_scale: 1.25,
                ui_font_size: 15,
                chat_font_size: 16,
                time_format: "12h".to_owned(),
                nick_colors: false,
                avatars: false,
                panel_visibility: "chat".to_owned(),
                jumbo_emoji: false,
                emoji_style: "system".to_owned(),
                skin_tone: "medium".to_owned(),
            },
            messages: MessagesConfig {
                highlights: vec!["zirc".to_owned(), "release \"now\"".to_owned()],
                system_events: SystemEventsMode::Hidden,
                enter_mode: "ctrl-enter-to-send".to_owned(),
                long_message_mode: "block".to_owned(),
                mirc_colors: false,
                auto_ascii_emotes: true,
                show_nsfw_emotes: true,
                ignored: vec!["troll".to_owned(), "bot*".to_owned()],
                default_part: "bye".to_owned(),
                default_quit: "leaving".to_owned(),
                caps: CapToggles {
                    echo_message: false,
                    message_tags: false,
                    chathistory: true,
                    typing: false,
                    draft_reply: true,
                    draft_react: false,
                    labeled_response: true,
                    away_notify: false,
                },
            },
            notifications: NotificationsConfig {
                enabled: false,
                mentions_only: false,
                dm: false,
                sounds: false,
                dnd: true,
                badge: false,
                active_window_suppress: false,
            },
            shortcuts: ShortcutsConfig { overrides },
            history: HistoryConfig {
                logging: false,
                retention_days: 90,
                per_network,
                export_format: "markdown".to_owned(),
                history_lines: 5000,
            },
            privacy: PrivacyConfig {
                proxy: Some(ProxyConfig {
                    kind: ProxyKind::Http,
                    host: "proxy.example.org".to_owned(),
                    port: 8080,
                }),
                tls_policy: "accept-self-signed".to_owned(),
                previews: true,
                send_typing: false,
                sanitize: false,
                use_keyring: false,
            },
            advanced: AdvancedConfig {
                raw_log: true,
                log_level: "debug".to_owned(),
            },
            servers: vec![ServerConfig {
                id: "libera".to_owned(),
                name: "Libera \"Chat\" \\ HQ".to_owned(),
                host: "irc.libera.chat".to_owned(),
                port: 6697,
                tls: true,
                nick: "zirc".to_owned(),
                alt_nicks: vec!["zirc_".to_owned(), "zirc__".to_owned()],
                username: Some("ident".to_owned()),
                realname: Some("Zirc User".to_owned()),
                sasl_username: Some("alice".to_owned()),
                sasl_password: Some(SecretString::new("p@ss\"word\n1")),
                sasl_mechanism: Some("PLAIN".to_owned()),
                server_password: Some(SecretString::new("server-secret")),
                secret_store: SecretStore::File,
                autoconnect: true,
                perform: vec!["MODE zirc +B".to_owned(), "JOIN #zirc".to_owned()],
                reconnect: false,
                proxy: Some(ProxyConfig {
                    kind: ProxyKind::Socks5,
                    host: "127.0.0.1".to_owned(),
                    port: 1080,
                }),
                encoding: "windows-1250".to_owned(),
                byte_limit: 300,
                auto_join: vec!["#rust".to_owned(), "#debian:secretkey".to_owned()],
            }],
        }
    }

    #[test]
    fn round_trip_config_preserves_all_fields() {
        let original = sample_full_config();
        let serialized = serialize_config(&original);
        let parsed = parse_config(&serialized).expect("serialized config should parse");
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.config, original);
        assert!(serialized.contains("schema_version = 2"));
    }

    #[test]
    fn debug_output_redacts_server_secrets() {
        let config = sample_full_config();
        let debug = format!("{config:?}");
        assert!(!debug.contains("p@ss"));
        assert!(!debug.contains("server-secret"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn migrates_real_v1_file_without_losing_networks_or_secrets() {
        let v1 = r##"
[general]

[ui]
theme = "light"

[server.libera]
name = "Libera.Chat"
host = "irc.libera.chat"
port = 6697
tls = true
nick = "zirc_user"
sasl_username = "alice"
sasl_password = "s3cr3t"
auto_join = ["#rust", "#debian:key"]
"##;
        let parsed = parse_config(v1).expect("v1 config should parse");
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        let config = parsed.config;
        assert_eq!(config.schema_version, 2);
        assert_eq!(config.appearance.theme, "light");
        assert_eq!(config.appearance.font_scale, 1.0);
        assert_eq!(config.general.language, "pl");
        assert!(!config.privacy.previews);
        assert_eq!(config.messages.system_events, SystemEventsMode::Smart);
        assert_eq!(config.servers.len(), 1);
        let server = &config.servers[0];
        assert_eq!(server.id, "libera");
        assert_eq!(server.host, "irc.libera.chat");
        assert_eq!(server.port, 6697);
        assert_eq!(server.nick, "zirc_user");
        assert_eq!(server.sasl_username.as_deref(), Some("alice"));
        assert_eq!(
            server.sasl_password.as_ref().map(SecretString::expose),
            Some("s3cr3t")
        );
        assert_eq!(server.auto_join, vec!["#rust", "#debian:key"]);
        assert!(server.reconnect);
        assert_eq!(server.encoding, "utf-8");
        assert_eq!(server.byte_limit, 400);

        let reserialized = serialize_config(&config);
        let reparsed = parse_config(&reserialized).expect("migrated config should reparse");
        assert!(reparsed.warnings.is_empty());
        assert_eq!(reparsed.config, config);
    }

    #[test]
    fn explicit_legacy_schema_version_is_migrated() {
        let input = "[general]\nschema_version = 1\n\n[appearance]\ntheme = \"slate\"\n";
        let parsed = parse_config(input).expect("parse");
        assert!(parsed.warnings.is_empty());
        assert_eq!(parsed.config.schema_version, 2);
        assert_eq!(parsed.config.appearance.theme, "slate");
    }

    #[test]
    fn newer_schema_version_warns_and_is_preserved() {
        let input = "[general]\nschema_version = 99\nlanguage = \"en\"\n\n[appearance]\ntheme = \"light\"\n";
        let parsed = parse_config(input).expect("parse");
        assert_eq!(parsed.config.schema_version, 99);
        assert_eq!(parsed.config.general.language, "en");
        assert_eq!(parsed.config.appearance.theme, "light");
        assert!(
            parsed
                .warnings
                .iter()
                .any(|w| w.message.contains("schema_version 99"))
        );
        let serialized = serialize_config(&parsed.config);
        assert!(serialized.contains("schema_version = 99"));
    }

    #[test]
    fn unknown_keys_emit_warnings_without_failing() {
        let input = r#"
[general]
future_flag = true

[ui]
theme = "light"
experimental_blur = true

[messages]
cap_typing = false
future_message_flag = 1

[future_section]
foo = "bar"
"#;
        let parsed = parse_config(input).expect("parse");
        assert_eq!(parsed.config.appearance.theme, "light");
        assert!(!parsed.config.messages.caps.typing);
        // unknown: general future_flag (1), ui experimental_blur (1),
        // messages future_message_flag (1), future_section header + key (2).
        assert_eq!(parsed.warnings.len(), 5);
    }

    #[test]
    fn malformed_lines_return_parse_error() {
        assert!(parse_config("[appearance]\nnot_a_pair\n").is_err());
        assert!(parse_config("[server.libera]\nport = 99999\n").is_err());
        assert!(parse_config("[server.libera]\nport = 0\n").is_err());
        assert!(parse_config("[server.libera]\ntls = maybe\n").is_err());
        assert!(parse_config("[appearance]\ntheme = \"unterminated\n").is_err());
        assert!(parse_config("[appearance]\nfont_scale = 3.5\n").is_err());
        assert!(parse_config("[messages]\nsystem_events = \"loud\"\n").is_err());
        assert!(parse_config("[privacy]\nproxy_kind = \"ftp\"\n").is_err());
    }

    #[test]
    fn proxy_config_round_trips_and_can_be_omitted() {
        let mut config = AppConfig::default();
        assert_eq!(config.privacy.proxy, None);
        let serialized = serialize_config(&config);
        assert!(!serialized.contains("proxy_kind"));
        let parsed = parse_config(&serialized).expect("parse");
        assert_eq!(parsed.config.privacy.proxy, None);

        config.privacy.proxy = Some(ProxyConfig {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".to_owned(),
            port: 9050,
        });
        let parsed = parse_config(&serialize_config(&config)).expect("parse");
        assert_eq!(parsed.config.privacy.proxy, config.privacy.proxy);
    }

    #[test]
    fn auto_join_key_helper_splits_channel_keys() {
        assert_eq!(
            ServerConfig::split_auto_join("#debian:secret"),
            ("#debian", Some("secret"))
        );
        assert_eq!(ServerConfig::split_auto_join("#rust"), ("#rust", None));
        assert_eq!(ServerConfig::split_auto_join("#chan:"), ("#chan:", None));
    }
}
