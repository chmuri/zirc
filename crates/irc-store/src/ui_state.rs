//! Persisted UI session state (`state_dir/ui-state.conf`).
//!
//! Keeps window geometry, panel widths/collapse flags, collapsed sidebar
//! sections, rail ordering, the last active conversation, and unsent per-channel
//! drafts across restarts. Uses a deterministic INI-like UTF-8 format
//! (schema v1) with a custom zero-dependency parser and atomic `0600` writes.
//!
//! Privacy rules:
//! - No message history is stored; only short unsent drafts (max 400 bytes,
//!   max 64 drafts / 24 KiB total).
//! - Drafts that look like commands carrying secrets (`/raw`, `/join #chan key`,
//!   `/msg NickServ IDENTIFY ...`, etc.) are dropped on both load and save.
//! - A malformed or oversized state file falls back to defaults with a warning
//!   and the original file is copied to `ui-state.conf.bak` before it can be
//!   overwritten.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::StoreError;
use crate::atomic::write_atomic;

/// Current UI state schema version written by [`serialize_ui_state`].
pub const UI_STATE_SCHEMA_VERSION: u32 = 1;

/// Hard upper bound for reading a UI state file from disk (256 KiB).
pub const MAX_UI_STATE_FILE_BYTES: usize = 256 * 1024;

/// Maximum serialized length of a single draft in bytes.
pub const MAX_DRAFT_BYTES: usize = 400;

/// Maximum number of persisted drafts.
pub const MAX_DRAFTS: usize = 64;

/// Maximum total persisted draft bytes (keeps the startup IPC snapshot under 64 KiB).
pub const MAX_DRAFTS_TOTAL_BYTES: usize = 24 * 1024;

/// Maximum collapsed section identifiers persisted.
pub const MAX_COLLAPSED_SECTIONS: usize = 16;

/// Maximum rail order identifiers persisted.
pub const MAX_RAIL_ORDER: usize = 64;

/// Minimum window width accepted from persisted state.
pub const MIN_WINDOW_WIDTH: u32 = 320;
/// Minimum window height accepted from persisted state.
pub const MIN_WINDOW_HEIGHT: u32 = 240;
/// Maximum window dimension accepted from persisted state.
pub const MAX_WINDOW_DIMENSION: u32 = 16_384;
/// Maximum absolute window position accepted from persisted state.
pub const MAX_WINDOW_POSITION: i32 = 32_000;

/// Default logical window size when no state file exists.
pub const DEFAULT_WINDOW_WIDTH: u32 = 1200;
/// Default logical window height when no state file exists.
pub const DEFAULT_WINDOW_HEIGHT: u32 = 800;

/// Persisted window geometry (logical pixels, HiDPI independent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowGeometry {
    /// Logical window width in pixels.
    pub width: u32,
    /// Logical window height in pixels.
    pub height: u32,
    /// Logical outer X position when known.
    pub x: Option<i32>,
    /// Logical outer Y position when known.
    pub y: Option<i32>,
    /// Last known maximized state when known.
    pub maximized: Option<bool>,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            width: DEFAULT_WINDOW_WIDTH,
            height: DEFAULT_WINDOW_HEIGHT,
            x: None,
            y: None,
            maximized: None,
        }
    }
}

/// Persisted UI session state (schema v1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiState {
    /// State schema version (current: [`UI_STATE_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Window size/position state.
    pub window: WindowGeometry,
    /// Persisted sidebar width in logical pixels.
    pub sidebar_width: Option<u32>,
    /// Persisted context panel width in logical pixels.
    pub context_width: Option<u32>,
    /// Persisted sidebar collapsed state.
    pub sidebar_collapsed: Option<bool>,
    /// Persisted context panel collapsed state.
    pub context_collapsed: Option<bool>,
    /// Collapsed sidebar section keys (unknown keys are filtered by the UI).
    pub collapsed_sections: Vec<String>,
    /// Rail ordering by server profile/session identifier.
    pub rail_order: Vec<String>,
    /// Last active conversation as `(server_id, channel_id)`.
    pub last_channel: Option<(u32, u64)>,
    /// Unsent drafts keyed by `server_id:channel_id`.
    pub drafts: BTreeMap<String, String>,
    /// Optional last known density (config takes precedence at startup).
    pub density: Option<String>,
    /// Optional last known theme (config takes precedence at startup).
    pub theme: Option<String>,
    /// Ostatnio używane aliasy emoji/emotes (maks. 32).
    pub emoji_recent: Vec<String>,
    /// Ulubione aliasy emoji/emotes (maks. 32).
    pub emoji_favorites: Vec<String>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            schema_version: UI_STATE_SCHEMA_VERSION,
            window: WindowGeometry::default(),
            sidebar_width: None,
            context_width: None,
            sidebar_collapsed: None,
            context_collapsed: None,
            collapsed_sections: Vec::new(),
            rail_order: Vec::new(),
            last_channel: None,
            drafts: BTreeMap::new(),
            density: None,
            theme: None,
            emoji_recent: Vec::new(),
            emoji_favorites: Vec::new(),
        }
    }
}

/// Result of loading UI state from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiStateLoad {
    /// Loaded state or defaults after a missing/corrupt file.
    pub state: UiState,
    /// Non-fatal warning when the file was corrupt, unreadable, or had unknown entries.
    pub warning: Option<String>,
    /// True when the existing file was corrupt/unreadable and defaults were used.
    pub corrupt: bool,
}

/// Returns true when `text` is a slash command that may contain a credential.
///
/// Matching is intentionally conservative: only leading slash commands are
/// inspected so ordinary chat text such as "pass the salt" is preserved.
#[must_use]
pub fn draft_is_sensitive(text: &str) -> bool {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('/') {
        return false;
    }
    let body = &trimmed[1..];
    let mut tokens = body.split_whitespace();
    let Some(command) = tokens.next() else {
        return false;
    };
    let command = command.to_ascii_lowercase();
    let args: Vec<String> = tokens.map(|token| token.to_ascii_lowercase()).collect();

    const SENSITIVE_COMMANDS: &[&str] = &[
        "raw",
        "quote",
        "pass",
        "sasl",
        "auth",
        "authenticate",
        "oper",
        "ns",
        "nickserv",
        "identify",
        "ghost",
        "register",
        "release",
        "recover",
        "setname",
    ];
    if SENSITIVE_COMMANDS.contains(&command.as_str()) {
        return true;
    }
    if matches!(command.as_str(), "msg" | "query" | "notice") {
        if let Some(target) = args.first() {
            if matches!(
                target.as_str(),
                "nickserv" | "chanserv" | "operserv" | "hostserv" | "memoserv"
            ) {
                return true;
            }
        }
    }
    if command == "join" && args.len() > 1 {
        // `/join #channel key` exposes a channel key.
        return true;
    }
    args.iter().any(|token| {
        matches!(
            token.as_str(),
            "pass" | "passwd" | "password" | "identify" | "authenticate" | "sasl"
        )
    })
}

/// Truncates `text` to at most `max_bytes` UTF-8 bytes on a character boundary.
#[must_use]
fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

/// Sanitizes a draft: normalizes newlines, strips control characters (except
/// newline/tab), truncates to [`MAX_DRAFT_BYTES`], and returns `None` when the
/// draft is empty or sensitive.
#[must_use]
pub fn sanitize_draft(text: &str) -> Option<String> {
    if draft_is_sensitive(text) {
        return None;
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut clean = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        if ch == '\n' || ch == '\t' || !ch.is_control() {
            clean.push(ch);
        }
    }
    if clean.trim().is_empty() {
        return None;
    }
    let truncated = truncate_utf8(&clean, MAX_DRAFT_BYTES);
    let truncated = truncated.trim_end();
    if truncated.is_empty() {
        None
    } else {
        Some(truncated.to_owned())
    }
}

/// Validates a conversation key of the form `<server_id>:<channel_id>` (digits only).
#[must_use]
pub fn is_valid_conversation_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 32 {
        return false;
    }
    let Some((server, channel)) = key.split_once(':') else {
        return false;
    };
    if server.is_empty() || channel.is_empty() || channel.contains(':') {
        return false;
    }
    let server_ok = server.len() <= 10 && server.bytes().all(|b| b.is_ascii_digit());
    let channel_ok = channel.len() <= 20 && channel.bytes().all(|b| b.is_ascii_digit());
    server_ok && channel_ok
}

fn sanitize_string_list(items: &[String], max_items: usize, max_item_len: usize) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() || trimmed.len() > max_item_len {
            continue;
        }
        if trimmed.chars().any(char::is_control) {
            continue;
        }
        if out.iter().any(|existing: &String| existing == trimmed) {
            continue;
        }
        out.push(trimmed.to_owned());
        if out.len() >= max_items {
            break;
        }
    }
    out
}

/// Returns a normalized clone of `state` enforcing schema and resource limits.
#[must_use]
pub fn normalize_ui_state(state: &UiState) -> UiState {
    let mut out = state.clone();
    out.schema_version = state.schema_version.max(UI_STATE_SCHEMA_VERSION);
    out.window.width = state
        .window
        .width
        .clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_DIMENSION);
    out.window.height = state
        .window
        .height
        .clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_DIMENSION);
    out.window.x = state
        .window
        .x
        .map(|x| x.clamp(-MAX_WINDOW_POSITION, MAX_WINDOW_POSITION));
    out.window.y = state
        .window
        .y
        .map(|y| y.clamp(-MAX_WINDOW_POSITION, MAX_WINDOW_POSITION));
    out.collapsed_sections =
        sanitize_string_list(&state.collapsed_sections, MAX_COLLAPSED_SECTIONS, 64);
    out.rail_order = sanitize_string_list(&state.rail_order, MAX_RAIL_ORDER, 128);
    out.emoji_recent = sanitize_string_list(&state.emoji_recent, 32, 64);
    out.emoji_favorites = sanitize_string_list(&state.emoji_favorites, 32, 64);
    out.sidebar_width = state.sidebar_width.map(|w| w.min(MAX_WINDOW_DIMENSION));
    out.context_width = state.context_width.map(|w| w.min(MAX_WINDOW_DIMENSION));

    let mut drafts = BTreeMap::new();
    let mut total_bytes = 0usize;
    for (key, value) in &state.drafts {
        if drafts.len() >= MAX_DRAFTS {
            break;
        }
        if !is_valid_conversation_key(key) {
            continue;
        }
        let Some(clean) = sanitize_draft(value) else {
            continue;
        };
        if total_bytes + clean.len() > MAX_DRAFTS_TOTAL_BYTES {
            continue;
        }
        total_bytes += clean.len();
        drafts.insert(key.clone(), clean);
    }
    out.drafts = drafts;
    out
}

/// Deterministically serializes `state` into the schema v1 UTF-8 text format.
#[must_use]
pub fn serialize_ui_state(state: &UiState) -> String {
    let state = normalize_ui_state(state);
    let mut out = String::new();
    out.push_str("# zirc ui state (UTF-8)\n");

    out.push_str("\n[state]\n");
    let _ = writeln!(
        out,
        "schema_version = {}",
        state.schema_version.max(UI_STATE_SCHEMA_VERSION)
    );

    out.push_str("\n[window]\n");
    let _ = writeln!(out, "width = {}", state.window.width);
    let _ = writeln!(out, "height = {}", state.window.height);
    if let Some(x) = state.window.x {
        let _ = writeln!(out, "x = {x}");
    }
    if let Some(y) = state.window.y {
        let _ = writeln!(out, "y = {y}");
    }
    if let Some(maximized) = state.window.maximized {
        let _ = writeln!(out, "maximized = {maximized}");
    }

    out.push_str("\n[panels]\n");
    if let Some(width) = state.sidebar_width {
        let _ = writeln!(out, "sidebar_width = {width}");
    }
    if let Some(width) = state.context_width {
        let _ = writeln!(out, "context_width = {width}");
    }
    if let Some(collapsed) = state.sidebar_collapsed {
        let _ = writeln!(out, "sidebar_collapsed = {collapsed}");
    }
    if let Some(collapsed) = state.context_collapsed {
        let _ = writeln!(out, "context_collapsed = {collapsed}");
    }
    if let Some(density) = &state.density {
        let _ = writeln!(out, "density = {}", format_quoted(density));
    }
    if let Some(theme) = &state.theme {
        let _ = writeln!(out, "theme = {}", format_quoted(theme));
    }

    out.push_str("\n[sections]\n");
    let _ = writeln!(
        out,
        "collapsed = {}",
        format_string_list(&state.collapsed_sections)
    );

    out.push_str("\n[rail]\n");
    let _ = writeln!(out, "order = {}", format_string_list(&state.rail_order));

    out.push_str("\n[emoji]\n");
    let _ = writeln!(out, "recent = {}", format_string_list(&state.emoji_recent));
    let _ = writeln!(
        out,
        "favorites = {}",
        format_string_list(&state.emoji_favorites)
    );

    out.push_str("\n[last_channel]\n");
    if let Some((server_id, channel_id)) = state.last_channel {
        let _ = writeln!(out, "server_id = {server_id}");
        let _ = writeln!(out, "channel_id = {channel_id}");
    }

    out.push_str("\n[drafts]\n");
    for (key, value) in &state.drafts {
        let _ = writeln!(out, "{key} = {}", format_quoted(value));
    }

    out
}

/// Parses a UTF-8 UI state string.
///
/// Unknown sections/keys are ignored and reported in the returned warning list.
/// Malformed syntax returns [`StoreError::Parse`].
///
/// # Errors
///
/// Returns [`StoreError::Parse`] when a line is malformed or a known field has
/// an invalid value.
pub fn parse_ui_state(input: &str) -> Result<(UiState, Vec<String>), StoreError> {
    let mut state = UiState {
        schema_version: 0,
        ..UiState::default()
    };
    let mut warnings = Vec::new();
    let mut saw_schema_version = false;
    let mut section = Section::None;
    let mut last_server_id: Option<u32> = None;
    let mut last_channel_id: Option<u64> = None;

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
                    message: "empty section header".to_owned(),
                });
            }
            section = match header {
                "state" => Section::State,
                "window" => Section::Window,
                "panels" => Section::Panels,
                "sections" => Section::Sections,
                "rail" => Section::Rail,
                "emoji" => Section::Emoji,
                "last_channel" => Section::LastChannel,
                "drafts" => Section::Drafts,
                _ => {
                    warnings.push(format!("unknown section [{header}] ignored"));
                    Section::Unknown
                }
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(StoreError::Parse {
                line: line_no,
                message: "expected 'key = value' or '[section]'".to_owned(),
            });
        };
        let key = key.trim();
        let value = strip_inline_comment(value.trim());
        match &section {
            Section::None => warnings.push(format!(
                "key '{key}' outside of any section ignored (line {line_no})"
            )),
            Section::Unknown => warnings.push(format!(
                "key '{key}' in unknown section ignored (line {line_no})"
            )),
            Section::State => match key {
                "schema_version" => {
                    state.schema_version = parse_u32(value, line_no, "schema_version")?;
                    saw_schema_version = true;
                }
                _ => warnings.push(format!(
                    "unknown key '{key}' in [state] ignored (line {line_no})"
                )),
            },
            Section::Window => match key {
                "width" => state.window.width = parse_u32(value, line_no, "width")?,
                "height" => state.window.height = parse_u32(value, line_no, "height")?,
                "x" => state.window.x = Some(parse_i32(value, line_no, "x")?),
                "y" => state.window.y = Some(parse_i32(value, line_no, "y")?),
                "maximized" => state.window.maximized = Some(parse_bool(value, line_no)?),
                _ => warnings.push(format!(
                    "unknown key '{key}' in [window] ignored (line {line_no})"
                )),
            },
            Section::Panels => match key {
                "sidebar_width" => {
                    state.sidebar_width = Some(parse_u32(value, line_no, "sidebar_width")?);
                }
                "context_width" => {
                    state.context_width = Some(parse_u32(value, line_no, "context_width")?);
                }
                "sidebar_collapsed" => {
                    state.sidebar_collapsed = Some(parse_bool(value, line_no)?);
                }
                "context_collapsed" => {
                    state.context_collapsed = Some(parse_bool(value, line_no)?);
                }
                "density" => state.density = Some(parse_string(value, line_no)?),
                "theme" => state.theme = Some(parse_string(value, line_no)?),
                _ => warnings.push(format!(
                    "unknown key '{key}' in [panels] ignored (line {line_no})"
                )),
            },
            Section::Sections => match key {
                "collapsed" => state.collapsed_sections = parse_string_list(value, line_no)?,
                _ => warnings.push(format!(
                    "unknown key '{key}' in [sections] ignored (line {line_no})"
                )),
            },
            Section::Rail => match key {
                "order" => state.rail_order = parse_string_list(value, line_no)?,
                _ => warnings.push(format!(
                    "unknown key '{key}' in [rail] ignored (line {line_no})"
                )),
            },
            Section::Emoji => match key {
                "recent" => state.emoji_recent = parse_string_list(value, line_no)?,
                "favorites" => state.emoji_favorites = parse_string_list(value, line_no)?,
                _ => warnings.push(format!(
                    "unknown key '{key}' in [emoji] ignored (line {line_no})"
                )),
            },
            Section::LastChannel => match key {
                "server_id" => last_server_id = Some(parse_u32(value, line_no, "server_id")?),
                "channel_id" => last_channel_id = Some(parse_u64(value, line_no, "channel_id")?),
                _ => warnings.push(format!(
                    "unknown key '{key}' in [last_channel] ignored (line {line_no})"
                )),
            },
            Section::Drafts => {
                if !is_valid_conversation_key(key) {
                    warnings.push(format!(
                        "invalid draft conversation key ignored (line {line_no})"
                    ));
                    continue;
                }
                let parsed = parse_string(value, line_no)?;
                if parsed.trim().is_empty() {
                    continue;
                }
                match sanitize_draft(&parsed) {
                    Some(clean) => {
                        state.drafts.insert(key.to_owned(), clean);
                    }
                    None => {
                        // Sensitive slash commands are intentionally dropped.
                    }
                }
            }
        }
    }

    match (last_server_id, last_channel_id) {
        (Some(server_id), Some(channel_id)) => {
            state.last_channel = Some((server_id, channel_id));
        }
        (None, None) => {}
        _ => warnings.push("incomplete [last_channel] entry ignored".to_owned()),
    }

    if !saw_schema_version {
        state.schema_version = 0;
    }
    if state.schema_version > UI_STATE_SCHEMA_VERSION {
        warnings.push(format!(
            "ui state schema_version {} is newer than supported {}; preserving known fields",
            state.schema_version, UI_STATE_SCHEMA_VERSION
        ));
    } else {
        state.schema_version = UI_STATE_SCHEMA_VERSION;
    }
    state.window.width = state
        .window
        .width
        .clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_DIMENSION);
    state.window.height = state
        .window
        .height
        .clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_DIMENSION);
    state = normalize_ui_state(&state);
    Ok((state, warnings))
}

/// Loads UI state from disk without panicking.
///
/// A missing file yields defaults with no warning. A corrupt, truncated,
/// unreadable, or oversized file yields defaults, `corrupt = true`, a warning,
/// and a best-effort backup copy at `<path>.bak` (unless a backup already
/// exists) so the original corrupt file is not lost on the next save.
#[must_use]
pub fn load_ui_state(path: &Path) -> UiStateLoad {
    match fs::metadata(path) {
        Ok(meta) => {
            if meta.len() > MAX_UI_STATE_FILE_BYTES as u64 {
                backup_corrupt_file(path);
                return UiStateLoad {
                    state: UiState::default(),
                    warning: Some(format!(
                        "UI state file exceeds {} bytes; starting with defaults",
                        MAX_UI_STATE_FILE_BYTES
                    )),
                    corrupt: true,
                };
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return UiStateLoad {
                state: UiState::default(),
                warning: None,
                corrupt: false,
            };
        }
        Err(err) => {
            return UiStateLoad {
                state: UiState::default(),
                warning: Some(format!("could not inspect UI state file: {err}")),
                corrupt: false,
            };
        }
    }

    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            backup_corrupt_file(path);
            return UiStateLoad {
                state: UiState::default(),
                warning: Some(format!(
                    "could not read UI state file ({err}); starting with defaults"
                )),
                corrupt: true,
            };
        }
    };

    match parse_ui_state(&text) {
        Ok((state, warnings)) => {
            let warning = if warnings.is_empty() {
                None
            } else if warnings.len() == 1 {
                Some(warnings[0].clone())
            } else {
                Some(format!(
                    "{} UI state warnings; {} unknown entries ignored",
                    warnings.len(),
                    warnings.len()
                ))
            };
            UiStateLoad {
                state,
                warning,
                corrupt: false,
            }
        }
        Err(StoreError::Parse { line, message }) => {
            backup_corrupt_file(path);
            UiStateLoad {
                state: UiState::default(),
                warning: Some(format!(
                    "UI state file could not be parsed at line {line} ({message}); starting with defaults"
                )),
                corrupt: true,
            }
        }
        Err(err) => {
            backup_corrupt_file(path);
            UiStateLoad {
                state: UiState::default(),
                warning: Some(format!(
                    "UI state file could not be parsed ({err}); starting with defaults"
                )),
                corrupt: true,
            }
        }
    }
}

fn backup_path_for(path: &Path) -> std::path::PathBuf {
    let mut backup = path.as_os_str().to_os_string();
    backup.push(".bak");
    std::path::PathBuf::from(backup)
}

fn backup_corrupt_file(path: &Path) {
    let backup = backup_path_for(path);
    if backup.exists() {
        return;
    }
    if fs::copy(path, &backup).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&backup, fs::Permissions::from_mode(0o600));
    }
}

/// Atomically saves `state` to `path` with `0600` permissions on Unix.
///
/// Applies normalization (halts/caps, secret draft filtering, UTF-8 truncation)
/// before writing. Creates parent directories as needed.
///
/// # Errors
///
/// Returns [`StoreError`] when the atomic write fails.
pub fn save_ui_state(path: &Path, state: &UiState) -> Result<(), StoreError> {
    let normalized = normalize_ui_state(state);
    let serialized = serialize_ui_state(&normalized);
    write_atomic(path, serialized.as_bytes(), true)
}

enum Section {
    None,
    State,
    Window,
    Panels,
    Sections,
    Rail,
    Emoji,
    LastChannel,
    Drafts,
    Unknown,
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

fn parse_u64(value: &str, line: usize, field: &str) -> Result<u64, StoreError> {
    value.parse::<u64>().map_err(|_| StoreError::Parse {
        line,
        message: format!("invalid {field} '{value}'"),
    })
}

fn parse_i32(value: &str, line: usize, field: &str) -> Result<i32, StoreError> {
    value.parse::<i32>().map_err(|_| StoreError::Parse {
        line,
        message: format!("invalid {field} '{value}'"),
    })
}

fn parse_string(value: &str, line: usize) -> Result<String, StoreError> {
    if let Some(rest) = value.strip_prefix('"') {
        let (parsed, remaining) = parse_quoted_prefix(rest, line)?;
        if !remaining.trim().is_empty() {
            return Err(StoreError::Parse {
                line,
                message: "unexpected trailing characters after closing quote".to_owned(),
            });
        }
        Ok(parsed)
    } else {
        Ok(value.to_owned())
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
                    message: "unterminated escape sequence".to_owned(),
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
        message: "unterminated quoted string".to_owned(),
    })
}

fn parse_string_list(value: &str, line: usize) -> Result<Vec<String>, StoreError> {
    let Some(mut rest) = value.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(StoreError::Parse {
            line,
            message: "expected list syntax '[...]'".to_owned(),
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
                Some(pos) => (rest[..pos].trim().to_owned(), &rest[pos..]),
                None => (rest.trim().to_owned(), ""),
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
                message: "expected ',' between list items".to_owned(),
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
    use super::*;

    #[test]
    fn sensitive_command_detection_matches_credentials_only() {
        assert!(draft_is_sensitive("/raw PASS secret"));
        assert!(draft_is_sensitive("  /QUOTE PRIVMSG x :AUTHENTICATE abc"));
        assert!(draft_is_sensitive("/join #secret channelkey"));
        assert!(draft_is_sensitive("/msg NickServ IDENTIFY hunter2"));
        assert!(draft_is_sensitive("/oper alice opsecret"));
        assert!(!draft_is_sensitive("pass the salt please"));
        assert!(!draft_is_sensitive("/join #public"));
        assert!(!draft_is_sensitive("hello world"));
    }

    #[test]
    fn conversation_key_validation_is_strict() {
        assert!(is_valid_conversation_key("1:42"));
        assert!(is_valid_conversation_key("4294967295:18446744073709551615"));
        assert!(!is_valid_conversation_key(""));
        assert!(!is_valid_conversation_key("1"));
        assert!(!is_valid_conversation_key("a:2"));
        assert!(!is_valid_conversation_key("1:2:3"));
        assert!(!is_valid_conversation_key("1:2\n"));
    }

    #[test]
    fn sanitize_draft_truncates_on_utf8_boundary() {
        let long = "\u{017c}".repeat(250); // 500 bytes
        let clean = sanitize_draft(&long).expect("draft should survive");
        assert!(clean.len() <= MAX_DRAFT_BYTES);
        assert_eq!(clean.len() % 2, 0);
        assert_eq!(clean.chars().count(), 200);
        assert!(sanitize_draft("   \n\t").is_none());
    }
}
