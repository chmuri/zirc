//! Adapter between the engine's [`ConfigSink`] hook and persisted `AppConfig`.
//!
//! Maps validated partial configuration patches onto the schema v2
//! [`AppConfig`], saves them atomically with `0600` permissions, and keeps the
//! in-memory configuration in sync. Never logs or leaks secrets.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use irc_client::ConfigSink;
use irc_core::{
    AdvancedPatch, AppearancePatch, CapTogglePatch, ConfigPatch, GeneralPatch, HistoryPatch,
    MessagesPatch, NotificationsPatch, PrivacyPatch, ServerPatch, ShortcutsPatch,
    UiAdvancedSettings, UiAppearanceSettings, UiGeneralSettings, UiHistoryOverrideView,
    UiHistorySettings, UiMessagesSettings, UiNotificationsSettings, UiPrivacySettings,
    UiProxySettings, UiSettingsPaths, UiSettingsServerProfile, UiSettingsView, UiShortcutsSettings,
};
use irc_store::{
    AppConfig, ConfigWarning, HistoryOverride, MessagesConfig, PrivacyConfig, ProxyConfig,
    ProxyKind, SecretString, ServerConfig, StoreError, SystemEventsMode, load_config, save_config,
};

/// Result of loading the startup configuration without panicking.
#[derive(Debug)]
pub struct StartupConfig {
    /// Loaded configuration or defaults after a read/parse failure.
    pub config: AppConfig,
    /// Non-fatal warnings (unknown keys/sections).
    pub warnings: Vec<ConfigWarning>,
    /// Non-fatal keyring warnings (never contain secrets).
    pub keyring_warnings: Vec<String>,
    /// Parse error `(line, message)` when the existing file was malformed.
    pub parse_error: Option<(usize, String)>,
    /// Filesystem read error description when the file could not be read.
    pub io_error: Option<String>,
}

impl StartupConfig {
    /// True when the existing file must be backed up before the first save.
    #[must_use]
    pub const fn needs_backup(&self) -> bool {
        self.parse_error.is_some()
    }
}

/// Loads the startup configuration, falling back to defaults on errors.
///
/// A missing file is a normal first start (no error notice). Malformed files
/// produce a line-numbered parse error and are left untouched on disk.
#[must_use]
pub fn load_startup_config(path: &Path) -> StartupConfig {
    match load_config(path) {
        Ok(parsed) => StartupConfig {
            config: parsed.config,
            warnings: parsed.warnings,
            keyring_warnings: parsed.keyring_warnings,
            parse_error: None,
            io_error: None,
        },
        Err(StoreError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => StartupConfig {
            config: AppConfig::default(),
            warnings: Vec::new(),
            keyring_warnings: Vec::new(),
            parse_error: None,
            io_error: None,
        },
        Err(StoreError::Io(err)) => StartupConfig {
            config: AppConfig::default(),
            warnings: Vec::new(),
            keyring_warnings: Vec::new(),
            parse_error: None,
            io_error: Some(err.to_string()),
        },
        Err(StoreError::Parse { line, message }) => StartupConfig {
            config: AppConfig::default(),
            warnings: Vec::new(),
            keyring_warnings: Vec::new(),
            parse_error: Some((line, message)),
            io_error: None,
        },
        Err(StoreError::UnsafePathComponent(name)) => StartupConfig {
            config: AppConfig::default(),
            warnings: Vec::new(),
            keyring_warnings: Vec::new(),
            parse_error: None,
            io_error: Some(format!("rejected unsafe storage path component: {name}")),
        },
    }
}

/// Applies a validated [`ConfigPatch`] to `config` in place.
///
/// # Errors
///
/// Returns a secret-free human-readable error when a patch leaves a server or
/// proxy profile in an invalid state.
pub fn apply_config_patch(config: &mut AppConfig, patch: &ConfigPatch) -> Result<(), String> {
    if let Some(general) = &patch.general {
        apply_general(&mut config.general, general);
    }
    if let Some(appearance) = &patch.appearance {
        apply_appearance(&mut config.appearance, appearance);
    }
    if let Some(messages) = &patch.messages {
        apply_messages(&mut config.messages, messages);
    }
    if let Some(notifications) = &patch.notifications {
        apply_notifications(&mut config.notifications, notifications);
    }
    if let Some(shortcuts) = &patch.shortcuts {
        apply_shortcuts(config, shortcuts);
    }
    if let Some(history) = &patch.history {
        apply_history(config, history);
    }
    if let Some(privacy) = &patch.privacy {
        apply_privacy(&mut config.privacy, privacy)?;
    }
    if let Some(advanced) = &patch.advanced {
        apply_advanced(config, advanced);
    }
    for server in &patch.servers {
        apply_server(config, server)?;
    }
    Ok(())
}

fn apply_general(target: &mut irc_store::GeneralConfig, patch: &GeneralPatch) {
    if let Some(value) = &patch.language {
        target.language = value.clone();
    }
    if let Some(value) = patch.close_to_tray {
        target.close_to_tray = value;
    }
    if let Some(value) = patch.autostart {
        target.autostart = value;
    }
    if let Some(value) = patch.confirm_close {
        target.confirm_close = value;
    }
    if let Some(value) = &patch.link_behavior {
        target.link_behavior = value.clone();
    }
}

fn apply_appearance(target: &mut irc_store::AppearanceConfig, patch: &AppearancePatch) {
    if let Some(value) = &patch.theme {
        target.theme = value.clone();
    }
    if let Some(value) = &patch.density {
        target.density = value.clone();
    }
    if let Some(value) = patch.font_scale {
        target.font_scale = value;
    }
    if let Some(value) = patch.ui_font_size {
        target.ui_font_size = value;
    }
    if let Some(value) = patch.chat_font_size {
        target.chat_font_size = value;
    }
    if let Some(value) = &patch.time_format {
        target.time_format = value.clone();
    }
    if let Some(value) = patch.nick_colors {
        target.nick_colors = value;
    }
    if let Some(value) = patch.avatars {
        target.avatars = value;
    }
    if let Some(value) = &patch.panel_visibility {
        target.panel_visibility = value.clone();
    }
}

fn apply_cap_toggles(target: &mut irc_store::CapToggles, patch: &CapTogglePatch) {
    if let Some(value) = patch.echo_message {
        target.echo_message = value;
    }
    if let Some(value) = patch.message_tags {
        target.message_tags = value;
    }
    if let Some(value) = patch.chathistory {
        target.chathistory = value;
    }
    if let Some(value) = patch.typing {
        target.typing = value;
    }
    if let Some(value) = patch.draft_reply {
        target.draft_reply = value;
    }
    if let Some(value) = patch.draft_react {
        target.draft_react = value;
    }
    if let Some(value) = patch.labeled_response {
        target.labeled_response = value;
    }
    if let Some(value) = patch.away_notify {
        target.away_notify = value;
    }
}

fn apply_messages(target: &mut MessagesConfig, patch: &MessagesPatch) {
    if let Some(value) = &patch.highlights {
        target.highlights = value.clone();
    }
    if let Some(value) = &patch.system_events {
        if let Some(mode) = SystemEventsMode::parse(value) {
            target.system_events = mode;
        }
    }
    if let Some(value) = &patch.enter_mode {
        target.enter_mode = value.clone();
    }
    if let Some(value) = &patch.long_message_mode {
        target.long_message_mode = value.clone();
    }
    if let Some(value) = patch.mirc_colors {
        target.mirc_colors = value;
    }
    if let Some(value) = patch.auto_ascii_emotes {
        target.auto_ascii_emotes = value;
    }
    if let Some(value) = patch.show_nsfw_emotes {
        target.show_nsfw_emotes = value;
    }
    if let Some(value) = &patch.ignored {
        target.ignored = value.clone();
    }
    if let Some(value) = &patch.default_part {
        target.default_part = value.clone();
    }
    if let Some(value) = &patch.default_quit {
        target.default_quit = value.clone();
    }
    if let Some(value) = &patch.caps {
        apply_cap_toggles(&mut target.caps, value);
    }
}

fn apply_notifications(target: &mut irc_store::NotificationsConfig, patch: &NotificationsPatch) {
    if let Some(value) = patch.enabled {
        target.enabled = value;
    }
    if let Some(value) = patch.mentions_only {
        target.mentions_only = value;
    }
    if let Some(value) = patch.dm {
        target.dm = value;
    }
    if let Some(value) = patch.sounds {
        target.sounds = value;
    }
    if let Some(value) = patch.dnd {
        target.dnd = value;
    }
    if let Some(value) = patch.badge {
        target.badge = value;
    }
    if let Some(value) = patch.active_window_suppress {
        target.active_window_suppress = value;
    }
}

fn apply_shortcuts(config: &mut AppConfig, patch: &ShortcutsPatch) {
    if let Some(overrides) = &patch.overrides {
        config.shortcuts.overrides = overrides.clone();
    }
}

fn apply_history(config: &mut AppConfig, patch: &HistoryPatch) {
    if let Some(value) = patch.logging {
        config.history.logging = value;
    }
    if let Some(value) = patch.retention_days {
        config.history.retention_days = value;
    }
    if let Some(value) = &patch.export_format {
        config.history.export_format = value.clone();
    }
    if let Some(per_network) = &patch.per_network {
        let mut mapped = std::collections::BTreeMap::new();
        for (network, over) in per_network {
            mapped.insert(
                network.clone(),
                HistoryOverride {
                    logging: over.logging,
                    retention_days: over.retention_days,
                },
            );
        }
        config.history.per_network = mapped;
    }
}

fn apply_privacy(target: &mut PrivacyConfig, patch: &PrivacyPatch) -> Result<(), String> {
    if patch.proxy_enabled == Some(false) {
        target.proxy = None;
    } else {
        let wants_proxy = patch.proxy_enabled == Some(true) || target.proxy.is_some();
        if wants_proxy {
            let mut current = target.proxy.clone().unwrap_or(ProxyConfig {
                kind: ProxyKind::default(),
                host: String::new(),
                port: 1080,
            });
            if let Some(kind) = &patch.proxy_kind {
                current.kind = ProxyKind::parse(kind)
                    .ok_or_else(|| format!("unsupported proxy kind '{kind}'"))?;
            }
            if let Some(host) = &patch.proxy_host {
                current.host = host.clone();
            }
            if let Some(port) = patch.proxy_port {
                current.port = port;
            }
            if current.host.trim().is_empty() {
                return Err("proxy_host must not be empty when proxy is enabled".to_owned());
            }
            if current.port == 0 {
                return Err("proxy_port must be between 1 and 65535".to_owned());
            }
            target.proxy = Some(current);
        }
    }
    if let Some(value) = &patch.tls_policy {
        target.tls_policy = value.clone();
    }
    if let Some(value) = patch.previews {
        target.previews = value;
    }
    if let Some(value) = patch.send_typing {
        target.send_typing = value;
    }
    if let Some(value) = patch.sanitize {
        target.sanitize = value;
    }
    if let Some(value) = patch.use_keyring {
        target.use_keyring = value;
    }
    Ok(())
}

/// Non-configuration metadata included in [`UiSettingsView`] (paths and keyring status).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsMeta {
    /// Configuration directory as displayed to the user.
    pub config_dir: String,
    /// Data directory as displayed to the user.
    pub data_dir: String,
    /// Chat logs directory as displayed to the user.
    pub logs_dir: String,
    /// Exports directory as displayed to the user.
    pub exports_dir: String,
    /// Whether `secret-tool` is available on this system.
    pub keyring_available: bool,
    /// Non-fatal keyring warnings (never contain secrets).
    pub keyring_warnings: Vec<String>,
}

/// Builds the complete secret-free settings view from `config` and metadata.
#[must_use]
pub fn to_ui_settings(config: &AppConfig, meta: &SettingsMeta) -> UiSettingsView {
    let caps = &config.messages.caps;
    let privacy = &config.privacy;
    UiSettingsView {
        general: UiGeneralSettings {
            language: config.general.language.clone(),
            close_to_tray: config.general.close_to_tray,
            autostart: config.general.autostart,
            confirm_close: config.general.confirm_close,
            link_behavior: config.general.link_behavior.clone(),
        },
        appearance: UiAppearanceSettings {
            theme: config.appearance.theme.clone(),
            density: config.appearance.density.clone(),
            font_scale: config.appearance.font_scale,
            ui_font_size: config.appearance.ui_font_size,
            chat_font_size: config.appearance.chat_font_size,
            time_format: config.appearance.time_format.clone(),
            nick_colors: config.appearance.nick_colors,
            avatars: config.appearance.avatars,
            panel_visibility: config.appearance.panel_visibility.clone(),
            jumbo_emoji: config.appearance.jumbo_emoji,
            emoji_style: config.appearance.emoji_style.clone(),
            skin_tone: config.appearance.skin_tone.clone(),
        },
        messages: UiMessagesSettings {
            highlights: config.messages.highlights.clone(),
            system_events: config.messages.system_events.as_str().to_owned(),
            enter_mode: config.messages.enter_mode.clone(),
            long_message_mode: config.messages.long_message_mode.clone(),
            mirc_colors: config.messages.mirc_colors,
            auto_ascii_emotes: config.messages.auto_ascii_emotes,
            show_nsfw_emotes: config.messages.show_nsfw_emotes,
            ignored: config.messages.ignored.clone(),
            default_part: config.messages.default_part.clone(),
            default_quit: config.messages.default_quit.clone(),
            caps: irc_core::CapToggles {
                echo_message: caps.echo_message,
                message_tags: caps.message_tags,
                chathistory: caps.chathistory,
                typing: caps.typing,
                draft_reply: caps.draft_reply,
                draft_react: caps.draft_react,
                labeled_response: caps.labeled_response,
                away_notify: caps.away_notify,
            },
        },
        notifications: UiNotificationsSettings {
            enabled: config.notifications.enabled,
            mentions_only: config.notifications.mentions_only,
            dm: config.notifications.dm,
            sounds: config.notifications.sounds,
            dnd: config.notifications.dnd,
            badge: config.notifications.badge,
            active_window_suppress: config.notifications.active_window_suppress,
        },
        shortcuts: UiShortcutsSettings {
            overrides: config.shortcuts.overrides.clone(),
        },
        history: UiHistorySettings {
            logging: config.history.logging,
            retention_days: config.history.retention_days,
            per_network: config
                .history
                .per_network
                .iter()
                .map(|(network, over)| {
                    (
                        network.clone(),
                        UiHistoryOverrideView {
                            logging: over.logging,
                            retention_days: over.retention_days,
                        },
                    )
                })
                .collect(),
            export_format: config.history.export_format.clone(),
        },
        privacy: UiPrivacySettings {
            proxy: privacy.proxy.as_ref().map(|proxy| UiProxySettings {
                kind: proxy.kind.as_str().to_owned(),
                host: proxy.host.clone(),
                port: proxy.port,
            }),
            tls_policy: privacy.tls_policy.clone(),
            previews: privacy.previews,
            send_typing: privacy.send_typing,
            sanitize: privacy.sanitize,
            use_keyring: privacy.use_keyring,
        },
        advanced: UiAdvancedSettings {
            raw_log: config.advanced.raw_log,
            log_level: config.advanced.log_level.clone(),
        },
        servers: config
            .servers
            .iter()
            .map(|server| UiSettingsServerProfile {
                profile_id: server.id.clone(),
                name: if server.name.trim().is_empty() {
                    server.id.clone()
                } else {
                    server.name.clone()
                },
                byte_limit: server.byte_limit,
            })
            .collect(),
        paths: UiSettingsPaths {
            config_dir: meta.config_dir.clone(),
            data_dir: meta.data_dir.clone(),
            logs_dir: meta.logs_dir.clone(),
            exports_dir: meta.exports_dir.clone(),
        },
        keyring_available: meta.keyring_available,
        keyring_warnings: meta.keyring_warnings.clone(),
    }
}

fn apply_advanced(config: &mut AppConfig, patch: &AdvancedPatch) {
    if let Some(value) = patch.raw_log {
        config.advanced.raw_log = value;
    }
    if let Some(value) = &patch.log_level {
        config.advanced.log_level = value.clone();
    }
}

fn non_empty_opt(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Preserves a previously stored channel key when the UI edits a server
/// without re-entering keys (snapshots never expose channel keys).
fn merge_auto_join_key(entry: &str, previous: &[String]) -> String {
    let trimmed = entry.trim();
    let (channel, explicit_key) = ServerConfig::split_auto_join(trimmed);
    if explicit_key.is_some() {
        return trimmed.to_owned();
    }
    for old in previous {
        let (old_channel, old_key) = ServerConfig::split_auto_join(old);
        if old_channel == channel {
            if let Some(key) = old_key {
                return format!("{channel}:{key}");
            }
        }
    }
    channel.to_owned()
}

fn apply_server_proxy(target: &mut Option<ProxyConfig>, patch: &ServerPatch) -> Result<(), String> {
    if patch.proxy_enabled == Some(false) {
        *target = None;
        return Ok(());
    }
    let wants_proxy = patch.proxy_enabled == Some(true) || target.is_some();
    if !wants_proxy {
        return Ok(());
    }
    let mut current = target.clone().unwrap_or(ProxyConfig {
        kind: ProxyKind::default(),
        host: String::new(),
        port: 1080,
    });
    if let Some(kind) = &patch.proxy_kind {
        current.kind =
            ProxyKind::parse(kind).ok_or_else(|| format!("unsupported proxy kind '{kind}'"))?;
    }
    if let Some(host) = &patch.proxy_host {
        current.host = host.clone();
    }
    if let Some(port) = patch.proxy_port {
        current.port = port;
    }
    if current.host.trim().is_empty() {
        return Err("server proxy_host must not be empty when proxy is enabled".to_owned());
    }
    if current.port == 0 {
        return Err("server proxy_port must be between 1 and 65535".to_owned());
    }
    *target = Some(current);
    Ok(())
}

fn apply_server(config: &mut AppConfig, patch: &ServerPatch) -> Result<(), String> {
    let existing = config
        .servers
        .iter()
        .position(|server| server.id == patch.id);
    let mut server = match existing {
        Some(index) => config.servers[index].clone(),
        None => ServerConfig::with_defaults(patch.id.clone()),
    };

    if let Some(value) = &patch.name {
        server.name = value.clone();
    }
    if let Some(value) = &patch.host {
        server.host = value.clone();
    }
    if let Some(value) = patch.port {
        server.port = value;
    }
    if let Some(value) = patch.tls {
        server.tls = value;
    }
    if let Some(value) = &patch.nick {
        server.nick = value.clone();
    }
    if let Some(value) = &patch.alt_nicks {
        server.alt_nicks = value
            .iter()
            .map(|nick| nick.trim().to_owned())
            .filter(|nick| !nick.is_empty())
            .collect();
    }
    if let Some(value) = &patch.username {
        server.username = non_empty_opt(value);
    }
    if let Some(value) = &patch.realname {
        server.realname = non_empty_opt(value);
    }
    if let Some(value) = &patch.sasl_username {
        server.sasl_username = non_empty_opt(value);
    }
    // `None` preserves an existing secret (blank form field); `Some("")`
    // explicitly clears it (e.g., switching authentication method).
    if let Some(value) = &patch.sasl_password {
        server.sasl_password = if value.is_empty() {
            None
        } else {
            Some(SecretString::new(value.clone()))
        };
    }
    if let Some(value) = &patch.sasl_mechanism {
        server.sasl_mechanism = non_empty_opt(&value.trim().to_ascii_uppercase());
    }
    if let Some(value) = &patch.server_password {
        server.server_password = if value.is_empty() {
            None
        } else {
            Some(SecretString::new(value.clone()))
        };
    }
    if let Some(value) = patch.autoconnect {
        server.autoconnect = value;
    }
    if let Some(value) = &patch.perform {
        server.perform = value
            .iter()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect();
    }
    if let Some(value) = patch.reconnect {
        server.reconnect = value;
    }
    if let Some(value) = &patch.encoding {
        server.encoding = value.clone();
    }
    if let Some(value) = patch.byte_limit {
        server.byte_limit = value;
    }
    if let Some(value) = &patch.auto_join {
        let previous = server.auto_join.clone();
        server.auto_join = value
            .iter()
            .map(|entry| merge_auto_join_key(entry, &previous))
            .collect();
    }
    apply_server_proxy(&mut server.proxy, patch)?;

    if server.host.trim().is_empty() {
        return Err(format!("server '{}' requires a non-empty host", patch.id));
    }
    if server.nick.trim().is_empty() {
        return Err(format!("server '{}' requires a non-empty nick", patch.id));
    }

    match existing {
        Some(index) => config.servers[index] = server,
        None => config.servers.push(server),
    }
    Ok(())
}

struct SinkState {
    config: AppConfig,
    backup_pending: bool,
}

/// File-backed [`ConfigSink`] that maps patches to `AppConfig` and writes atomically.
pub struct FileConfigSink {
    path: PathBuf,
    state: Mutex<SinkState>,
}

impl fmt::Debug for FileConfigSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileConfigSink")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl FileConfigSink {
    /// Creates a new sink bound to `path` with the loaded configuration snapshot.
    #[must_use]
    pub fn new(path: PathBuf, config: AppConfig, backup_pending: bool) -> Self {
        Self {
            path,
            state: Mutex::new(SinkState {
                config,
                backup_pending,
            }),
        }
    }

    /// Returns a snapshot of the last successfully saved configuration.
    pub fn snapshot(&self) -> Result<AppConfig, String> {
        self.state
            .lock()
            .map(|state| state.config.clone())
            .map_err(|_| "configuration sink lock poisoned".to_owned())
    }
}

impl ConfigSink for FileConfigSink {
    fn save(&self, patch: &ConfigPatch) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "configuration sink lock poisoned".to_owned())?;
        let mut updated = state.config.clone();
        apply_config_patch(&mut updated, patch)?;
        if state.backup_pending && self.path.exists() {
            let mut backup = self.path.as_os_str().to_os_string();
            backup.push(".bak");
            fs::copy(&self.path, PathBuf::from(backup))
                .map_err(|err| format!("could not back up configuration: {err}"))?;
        }
        save_config(&self.path, &updated)
            .map_err(|err| format!("could not write configuration: {err}"))?;
        state.config = updated;
        state.backup_pending = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use irc_core::{
        AppearancePatch, ConfigPatch, GeneralPatch, MessagesPatch, PrivacyPatch, ServerPatch,
    };

    fn temp_config_path(tag: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "zirc-config-adapter-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&path);
        path.join("config.conf")
    }

    #[test]
    fn applies_sections_and_servers() {
        let mut config = AppConfig::default();
        let patch = ConfigPatch {
            general: Some(GeneralPatch {
                language: Some("en".to_owned()),
                ..GeneralPatch::default()
            }),
            appearance: Some(AppearancePatch {
                theme: Some("light".to_owned()),
                font_scale: Some(1.25),
                ..AppearancePatch::default()
            }),
            messages: Some(MessagesPatch {
                highlights: Some(vec!["zirc".to_owned()]),
                ..MessagesPatch::default()
            }),
            privacy: Some(PrivacyPatch {
                proxy_enabled: Some(true),
                proxy_kind: Some("socks5".to_owned()),
                proxy_host: Some("127.0.0.1".to_owned()),
                proxy_port: Some(1080),
                send_typing: Some(false),
                ..PrivacyPatch::default()
            }),
            servers: vec![ServerPatch {
                id: "libera".to_owned(),
                name: Some("Libera".to_owned()),
                host: Some("irc.libera.chat".to_owned()),
                port: Some(6697),
                nick: Some("alice".to_owned()),
                sasl_password: Some("secret".to_owned()),
                auto_join: Some(vec!["#rust".to_owned()]),
                ..ServerPatch::default()
            }],
            ..ConfigPatch::default()
        };
        apply_config_patch(&mut config, &patch).expect("patch should apply");
        assert_eq!(config.general.language, "en");
        assert_eq!(config.appearance.theme, "light");
        assert_eq!(config.appearance.font_scale, 1.25);
        assert_eq!(config.messages.highlights, vec!["zirc".to_owned()]);
        assert!(!config.privacy.send_typing);
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.servers[0].host, "irc.libera.chat");
        assert_eq!(
            config.servers[0]
                .sasl_password
                .as_ref()
                .map(SecretString::expose),
            Some("secret")
        );
    }

    #[test]
    fn preserves_empty_password_fields_and_merges_channel_keys_on_edit() {
        let mut config = AppConfig::default();
        let mut server = ServerConfig::with_defaults("libera");
        server.host = "irc.libera.chat".to_owned();
        server.nick = "alice".to_owned();
        server.sasl_password = Some(SecretString::new("old-sasl".to_owned()));
        server.server_password = Some(SecretString::new("old-pass".to_owned()));
        server.auto_join = vec!["#rust:old-key".to_owned(), "#debian".to_owned()];
        config.servers.push(server);

        let preserve = ConfigPatch {
            servers: vec![ServerPatch {
                id: "libera".to_owned(),
                nick: Some("alice2".to_owned()),
                auto_join: Some(vec!["#rust".to_owned(), "#new:new-key".to_owned()]),
                ..ServerPatch::default()
            }],
            ..ConfigPatch::default()
        };
        apply_config_patch(&mut config, &preserve).expect("preserve patch should apply");
        let server = &config.servers[0];
        assert_eq!(server.nick, "alice2");
        assert_eq!(
            server.sasl_password.as_ref().map(SecretString::expose),
            Some("old-sasl")
        );
        assert_eq!(
            server.server_password.as_ref().map(SecretString::expose),
            Some("old-pass")
        );
        assert_eq!(
            server.auto_join,
            vec!["#rust:old-key".to_owned(), "#new:new-key".to_owned()]
        );

        let clear = ConfigPatch {
            servers: vec![ServerPatch {
                id: "libera".to_owned(),
                sasl_password: Some(String::new()),
                server_password: Some(String::new()),
                sasl_mechanism: Some(String::new()),
                ..ServerPatch::default()
            }],
            ..ConfigPatch::default()
        };
        apply_config_patch(&mut config, &clear).expect("clear patch should apply");
        let server = &config.servers[0];
        assert!(server.sasl_password.is_none());
        assert!(server.server_password.is_none());
        assert!(server.sasl_mechanism.is_none());
    }

    #[test]
    fn rejects_server_without_host() {
        let mut config = AppConfig::default();
        let patch = ConfigPatch {
            servers: vec![ServerPatch {
                id: "broken".to_owned(),
                nick: Some("alice".to_owned()),
                ..ServerPatch::default()
            }],
            ..ConfigPatch::default()
        };
        assert!(apply_config_patch(&mut config, &patch).is_err());
        assert!(config.servers.is_empty());
    }

    #[test]
    fn sink_writes_config_and_backups_corrupt_file() {
        let path = temp_config_path("sink");
        fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        fs::write(&path, "this is not valid config syntax\n").expect("write broken");
        let loaded = load_startup_config(&path);
        assert!(loaded.parse_error.is_some());
        let backup_pending = loaded.needs_backup();
        let sink = FileConfigSink::new(path.clone(), loaded.config, backup_pending);
        let patch = ConfigPatch {
            appearance: Some(AppearancePatch {
                theme: Some("light".to_owned()),
                ..AppearancePatch::default()
            }),
            ..ConfigPatch::default()
        };
        sink.save(&patch).expect("save should succeed");
        let mut backup = path.as_os_str().to_os_string();
        backup.push(".bak");
        assert!(Path::new(&backup).exists());
        let reloaded = load_config(&path).expect("saved config should parse");
        assert_eq!(reloaded.config.appearance.theme, "light");
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn ui_settings_view_maps_all_sections_without_secrets() {
        let mut config = AppConfig::default();
        config.general.language = "en".to_owned();
        config.privacy.use_keyring = false;
        config.privacy.previews = true;
        config.messages.highlights = vec!["zirc".to_owned()];
        config.messages.caps.typing = false;
        config.history.per_network.insert(
            "libera".to_owned(),
            HistoryOverride {
                logging: Some(false),
                retention_days: Some(7),
            },
        );
        let mut server = ServerConfig::with_defaults("libera");
        server.name = "Libera".to_owned();
        server.host = "irc.libera.chat".to_owned();
        server.nick = "alice".to_owned();
        server.sasl_password = Some(SecretString::new("super-secret-sasl"));
        server.server_password = Some(SecretString::new("super-secret-pass"));
        server.auto_join = vec!["#rust:channel-key".to_owned()];
        server.byte_limit = 512;
        config.servers.push(server);
        let meta = SettingsMeta {
            config_dir: "/config".to_owned(),
            data_dir: "/data".to_owned(),
            logs_dir: "/data/logs".to_owned(),
            exports_dir: "/data/exports".to_owned(),
            keyring_available: false,
            keyring_warnings: vec!["keyring unavailable".to_owned()],
        };
        let view = to_ui_settings(&config, &meta);
        let debug = format!("{view:?}");
        assert!(!debug.contains("super-secret"));
        assert!(!debug.contains("channel-key"));
        assert_eq!(view.general.language, "en");
        assert!(!view.privacy.use_keyring);
        assert!(view.privacy.previews);
        assert!(!view.messages.caps.typing);
        assert_eq!(view.messages.highlights, vec!["zirc".to_owned()]);
        assert_eq!(view.servers.len(), 1);
        assert_eq!(view.servers[0].profile_id, "libera");
        assert_eq!(view.servers[0].byte_limit, 512);
        assert_eq!(
            view.history
                .per_network
                .get("libera")
                .and_then(|over| over.retention_days),
            Some(7)
        );
        assert_eq!(view.paths.logs_dir, "/data/logs");
        assert!(!view.keyring_available);
        assert_eq!(
            view.keyring_warnings,
            vec!["keyring unavailable".to_owned()]
        );
    }

    #[test]
    fn applies_use_keyring_patch() {
        let mut config = AppConfig::default();
        assert!(config.privacy.use_keyring);
        let patch = ConfigPatch {
            privacy: Some(PrivacyPatch {
                use_keyring: Some(false),
                ..PrivacyPatch::default()
            }),
            ..ConfigPatch::default()
        };
        apply_config_patch(&mut config, &patch).expect("use_keyring patch applies");
        assert!(!config.privacy.use_keyring);
    }

    #[test]
    fn missing_file_is_clean_first_start() {
        let path = temp_config_path("missing");
        let loaded = load_startup_config(&path);
        assert!(loaded.parse_error.is_none());
        assert!(loaded.io_error.is_none());
        assert!(loaded.config.servers.is_empty());
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }
}
