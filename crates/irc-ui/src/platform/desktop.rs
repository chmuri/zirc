//! Dioxus Desktop window hosting the embedded `zirc://app/` frontend.
//!
//! The window uses the `tao` event loop and `wry` WebView re-exported by
//! `dioxus-desktop` 0.7.10. Assets are served exclusively by a custom URI
//! scheme handler (no local HTTP server), navigation is restricted to
//! `zirc://app/`, and JavaScript IPC is validated before reaching Rust.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dioxus_desktop::muda::{MenuEvent, MenuId};
use dioxus_desktop::tao::event::{Event, WindowEvent};
use dioxus_desktop::tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use dioxus_desktop::tao::monitor::MonitorHandle;
use dioxus_desktop::tao::window::{Icon, Window, WindowBuilder};
use dioxus_desktop::trayicon::{MouseButton, MouseButtonState, TrayIconEvent};
use dioxus_desktop::wry::http::{Request, Response, StatusCode};
use dioxus_desktop::wry::{WebContext, WebViewBuilder};
use dioxus_desktop::{LogicalPosition, LogicalSize};
use irc_client::engine::EngineProxyConfig;
use irc_client::transport::TlsMode;
use irc_client::{
    Engine, EngineConfig, EngineHooks, EngineLogRecord, EngineServerConfig, ExportSink, LogSink,
    PlaybackCursorSink,
};
use irc_core::export::ExportFormat;
use irc_core::{
    Command, ConnectionState, Event as CoreEvent, EventBatch, NoticeSeverity, ServerId,
    UiServerProfile, UiStatePatch, UiStateSnapshot, UiWindowGeometry,
};
use irc_format::{
    Rgb, ThemeId, ensure_min_contrast, min_contrast_for_theme, nick_color, theme_palette,
};
use irc_store::{
    AppConfig, DEFAULT_MAX_LOG_BYTES, HistoryConfig, LogRecord, LogWriter, StoreError, StorePaths,
    UiState, format_utc_date, is_valid_conversation_key, keyring_available, load_ui_state,
    prune_logs, sanitize_draft, sanitize_path_component, save_ui_state, write_atomic,
};

use crate::assets::{get_asset, get_custom_emoji_asset};
use crate::bridge::UiBridge;
use crate::config_adapter::{
    FileConfigSink, SettingsMeta, StartupConfig, load_startup_config, to_ui_settings,
};
use crate::json_codec::{
    JsonCodecError, UiStateCommand, decode_command_frame, decode_ui_state_command,
    encode_event_batch_chunked, validate_json_frame,
};
use crate::security::{is_internal_navigation_allowed, open_external_url};
use crate::{CSP_HEADER, UiError, WebViewHost};

use super::notify::{
    DEFAULT_THROTTLE, NotificationPolicy, NotificationRateLimiter, NotificationRequest,
    send_desktop_notification, should_notify,
};
use super::tray::{CloseAction, Tray, TrayAction, close_action, tray_action, update_unread_totals};

/// Window title, minimum enforced size, and default logical size.
const WINDOW_TITLE: &str = "zirc";
const WINDOW_MIN_WIDTH: f64 = 800.0;
const WINDOW_MIN_HEIGHT: f64 = 600.0;
const WINDOW_DEFAULT_WIDTH: f64 = 1200.0;
const WINDOW_DEFAULT_HEIGHT: f64 = 800.0;
const WINDOW_MAX_WIDTH: f64 = 4096.0;
const WINDOW_MAX_HEIGHT: f64 = 4096.0;

/// Debounce for persisting UI state changes triggered from the frontend.
const UI_STATE_DEBOUNCE: Duration = Duration::from_millis(1000);
/// Maximum wait for the frontend to flush pending state frames on close (<= 500 ms budget).
const UI_STATE_CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_millis(150);

/// A monitor's logical usable area in virtual-desktop coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MonitorBounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl MonitorBounds {
    /// Converts a monitor's physical position/size to logical pixels.
    fn from_physical(x: i32, y: i32, width: u32, height: u32, scale_factor: f64) -> Option<Self> {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let width = f64::from(width) / scale;
        let height = f64::from(height) / scale;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        Some(Self {
            x: f64::from(x) / scale,
            y: f64::from(y) / scale,
            width,
            height,
        })
    }

    fn right(self) -> f64 {
        self.x + self.width
    }

    fn bottom(self) -> f64 {
        self.y + self.height
    }

    fn overlap_area(self, x: f64, y: f64, width: f64, height: f64) -> f64 {
        let overlap_width = (x + width).min(self.right()) - x.max(self.x);
        let overlap_height = (y + height).min(self.bottom()) - y.max(self.y);
        if overlap_width <= 0.0 || overlap_height <= 0.0 {
            0.0
        } else {
            overlap_width * overlap_height
        }
    }

    fn distance_sq_to_point(self, x: f64, y: f64) -> f64 {
        let nearest_x = x.clamp(self.x, self.right());
        let nearest_y = y.clamp(self.y, self.bottom());
        let dx = x - nearest_x;
        let dy = y - nearest_y;
        dx * dx + dy * dy
    }
}

/// Resolved startup window geometry in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WindowPlacement {
    width: f64,
    height: f64,
    position: Option<(f64, f64)>,
}

/// Logical monitor areas plus an optional index of the primary monitor.
#[derive(Debug, Default, Clone)]
struct MonitorLayout {
    areas: Vec<MonitorBounds>,
    primary_index: Option<usize>,
}

impl MonitorLayout {
    fn from_monitors<I>(monitors: I, primary: Option<MonitorHandle>) -> Self
    where
        I: IntoIterator<Item = MonitorHandle>,
    {
        let mut areas = Vec::new();
        let mut primary_index = None;
        for monitor in monitors {
            let is_primary = primary.as_ref().is_some_and(|p| p == &monitor);
            let position = monitor.position();
            let size = monitor.size();
            let scale = monitor.scale_factor();
            if let Some(area) =
                MonitorBounds::from_physical(position.x, position.y, size.width, size.height, scale)
            {
                if is_primary {
                    primary_index = Some(areas.len());
                }
                areas.push(area);
            }
        }
        Self {
            areas,
            primary_index,
        }
    }
}

fn sanitize_window_dimension(raw: u32, default: f64, min: f64, max: f64) -> f64 {
    if raw == 0 {
        default.clamp(min, max)
    } else {
        f64::from(raw).clamp(min, max)
    }
}

fn select_monitor_for_rect(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    monitors: &[MonitorBounds],
    primary_index: Option<usize>,
) -> usize {
    let fallback = primary_index
        .filter(|&index| index < monitors.len())
        .unwrap_or(0);
    let Some(fallback_monitor) = monitors.get(fallback) else {
        return 0;
    };
    let mut best_index = fallback;
    let mut best_overlap = fallback_monitor.overlap_area(x, y, width, height);
    for (index, monitor) in monitors.iter().enumerate() {
        let overlap = monitor.overlap_area(x, y, width, height);
        if overlap > best_overlap + 0.5 {
            best_index = index;
            best_overlap = overlap;
        }
    }
    if best_overlap > 0.0 {
        return best_index;
    }

    // No overlap at all: pick the monitor nearest to the window center.
    let center_x = x + width / 2.0;
    let center_y = y + height / 2.0;
    let mut nearest_index = fallback;
    let mut nearest_distance = fallback_monitor.distance_sq_to_point(center_x, center_y);
    for (index, monitor) in monitors.iter().enumerate() {
        let distance = monitor.distance_sq_to_point(center_x, center_y);
        if distance + 0.5 < nearest_distance {
            nearest_index = index;
            nearest_distance = distance;
        }
    }
    nearest_index
}

/// Clamps persisted logical window geometry to the configured minimum/maximum
/// size and to the logical area of the most relevant available monitor.
fn clamp_window_placement(
    stored_width: u32,
    stored_height: u32,
    stored_x: Option<i32>,
    stored_y: Option<i32>,
    monitors: &[MonitorBounds],
    primary_index: Option<usize>,
) -> WindowPlacement {
    let mut width = sanitize_window_dimension(
        stored_width,
        WINDOW_DEFAULT_WIDTH,
        WINDOW_MIN_WIDTH,
        WINDOW_MAX_WIDTH,
    );
    let mut height = sanitize_window_dimension(
        stored_height,
        WINDOW_DEFAULT_HEIGHT,
        WINDOW_MIN_HEIGHT,
        WINDOW_MAX_HEIGHT,
    );
    let desired_position = match (stored_x, stored_y) {
        (Some(x), Some(y)) => Some((f64::from(x), f64::from(y))),
        _ => None,
    };

    if monitors.is_empty() {
        // Without monitor information let the window manager center the window
        // instead of restoring a potentially off-screen position.
        return WindowPlacement {
            width,
            height,
            position: None,
        };
    }

    let selected_index = match desired_position {
        Some((x, y)) => select_monitor_for_rect(x, y, width, height, monitors, primary_index),
        None => primary_index
            .filter(|&index| index < monitors.len())
            .unwrap_or(0),
    };
    let Some(monitor) = monitors.get(selected_index).copied() else {
        return WindowPlacement {
            width,
            height,
            position: None,
        };
    };

    // Fit inside the selected monitor, but never below the enforced minimum size.
    width = width.min(monitor.width.max(WINDOW_MIN_WIDTH));
    height = height.min(monitor.height.max(WINDOW_MIN_HEIGHT));

    let position = desired_position.map(|(x, y)| {
        let max_x = (monitor.right() - width).max(monitor.x);
        let max_y = (monitor.bottom() - height).max(monitor.y);
        (x.clamp(monitor.x, max_x), y.clamp(monitor.y, max_y))
    });
    WindowPlacement {
        width,
        height,
        position,
    }
}

/// Maximum raw IPC frames buffered between the WebView and the event loop.
const MAX_IPC_INBOX: usize = 256;
/// Maximum engine batch frames buffered until the frontend reports `Ready`.
const MAX_PENDING_BATCHES: usize = 4096;
/// Maximum wait for the engine pump and coordinator threads during shutdown.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// Poll interval while waiting for background threads to finish.
const SHUTDOWN_POLL: Duration = Duration::from_millis(10);
/// Bounded chat-log queue capacity between the engine and disk writer.
const LOG_QUEUE_CAPACITY: usize = 1024;
const PLAYBACK_CURSOR_QUEUE_CAPACITY: usize = 256;
const PLAYBACK_CURSOR_MAX_BYTES: u64 = 20;
const PLAYBACK_CURSOR_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Script injected before the page loads. It exposes the IPC send helper,
/// a receive hook dispatching `zirc:bridge-in` CustomEvent, and emits a
/// one-time `Ready` frame once the DOM is available.
const BRIDGE_SCRIPT: &str = r#"
(function () {
  function serialize(payload) {
    if (typeof payload === "string") {
      return payload;
    }
    try {
      return JSON.stringify(payload);
    } catch (_err) {
      return null;
    }
  }

  window.zircBridgeSend = function (payload) {
    var text = serialize(payload);
    if (text && window.ipc && typeof window.ipc.postMessage === "function") {
      window.ipc.postMessage(text);
    }
  };

  window.zircReceiveBatch = function (payload) {
    var detail = payload;
    if (typeof payload === "string") {
      try {
        detail = JSON.parse(payload);
      } catch (_err) {
        return;
      }
    }
    document.dispatchEvent(new CustomEvent("zirc:bridge-in", { detail: detail }));
  };

  function sendReady() {
    window.zircBridgeSend({ type: "Ready" });
  }

  if (document.readyState === "complete") {
    sendReady();
  } else {
    window.addEventListener("load", sendReady, { once: true });
  }
})();
"#;

/// Custom user events delivered to the tao loop from the IPC handler or bridge.
#[derive(Debug)]
enum UserEvent {
    /// Frontend finished loading and is ready to receive event batches.
    Ready,
    /// Serialized `EventBatch` JSON waiting to be evaluated in the WebView.
    Batch(String),
    /// Raw IPC command frames are waiting in the shared inbox.
    Ipc,
    /// UI requested a graceful application shutdown.
    Quit,
    /// A tray context-menu item was activated.
    TrayMenu(MenuId),
    /// The tray icon was clicked (left click on platforms that report it).
    TrayShow,
    /// Total unread count across all servers changed.
    UnreadTotal(u32),
    /// UI session state frames (`save_ui_state`, `draft_changed`, `reset_ui_state`) are waiting in the UI inbox.
    UiState,
    /// A configuration update persisted; carries the refreshed secret-free config.
    ConfigReloaded(Box<AppConfig>),
    /// Clear on-disk chat logs and cache directories.
    ClearHistory,
    /// Export the current configuration to `data_dir/exports/zirc-config-<date>.conf`.
    ExportConfig { include_secrets: bool },
    /// Import a pasted configuration file.
    ImportConfig { text: String },
    /// Dispatch a policy-gated desktop notification via `notify-send`.
    Notify(NotificationRequest),
}

/// Session-stable mapping between a configured profile and the engine server id.
struct StartupProfile {
    ui: UiServerProfile,
    engine: EngineServerConfig,
}

/// [`WebViewHost`] implementation that forwards batches to the tao event loop.
struct DesktopHost {
    proxy: EventLoopProxy<UserEvent>,
    inbox: Arc<Mutex<VecDeque<String>>>,
    invalid_frames: Arc<AtomicU64>,
}

impl WebViewHost for DesktopHost {
    fn dispatch_events(&mut self, batch: &EventBatch) -> Result<(), UiError> {
        for frame in encode_event_batch_chunked(batch) {
            self.proxy
                .send_event(UserEvent::Batch(frame))
                .map_err(|_| UiError::Platform("window event loop is closed".to_owned()))?;
        }
        Ok(())
    }

    fn poll_commands(&mut self) -> Vec<Command> {
        let frames = match self.inbox.lock() {
            Ok(mut queue) => queue.drain(..).collect::<Vec<_>>(),
            Err(_) => {
                self.invalid_frames.fetch_add(1, Ordering::Relaxed);
                Vec::new()
            }
        };
        let mut commands = Vec::new();
        for frame in frames {
            match decode_command_frame(&frame) {
                Ok(command) => commands.push(command),
                Err(JsonCodecError::IgnoredCommand(_)) => {}
                Err(_) => {
                    self.invalid_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        commands
    }
}

impl DesktopHost {
    const fn new(
        proxy: EventLoopProxy<UserEvent>,
        inbox: Arc<Mutex<VecDeque<String>>>,
        invalid_frames: Arc<AtomicU64>,
    ) -> Self {
        Self {
            proxy,
            inbox,
            invalid_frames,
        }
    }
}

fn theme_id_for(theme: &str) -> ThemeId {
    match theme.trim().to_ascii_lowercase().as_str() {
        "light" => ThemeId::CleanLight,
        "slate" => ThemeId::SoftSlate,
        "high-contrast" | "highcontrast" => ThemeId::HighContrast,
        _ => ThemeId::ModernDark,
    }
}

fn hex_color(rgb: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b)
}

/// Computes deterministic, WCAG-verified rail monogram colors from a display
/// name using the `irc-format` theme palette (foreground contrast guaranteed).
fn rail_accent_colors(name: &str, theme: ThemeId) -> (String, String) {
    let background = nick_color(name, theme);
    let palette = theme_palette(theme);
    let min_ratio = min_contrast_for_theme(theme);
    let foreground = ensure_min_contrast(palette.bg_chat, background, min_ratio);
    (hex_color(background), hex_color(foreground))
}

/// Chat-log adapter between the engine's [`LogSink`] hook and the bounded
/// background [`LogWriter`]. Filtering follows [`HistoryConfig`]: a per-network
/// override (`[history.network.<id>] logging`) wins over the global toggle.
type PlaybackCursorWriter = (SyncSender<(String, u64)>, JoinHandle<()>);

struct StoreLogSink {
    history: Mutex<HistoryConfig>,
    writer: Mutex<Option<LogWriter>>,
    logs_dir: PathBuf,
    playback_cursor_dir: PathBuf,
    playback_cursor_tx: Mutex<Option<SyncSender<(String, u64)>>>,
    playback_cursor_worker: Mutex<Option<JoinHandle<()>>>,
}

fn spawn_playback_cursor_writer(cursor_dir: PathBuf) -> Option<PlaybackCursorWriter> {
    let (tx, rx) = sync_channel(PLAYBACK_CURSOR_QUEUE_CAPACITY);
    let worker = std::thread::Builder::new()
        .name("zirc-playback-cursors".to_owned())
        .spawn(move || {
            let mut persisted = HashMap::<String, u64>::new();
            while let Ok((network, timestamp_ms)) = rx.recv() {
                let mut updates = HashMap::<String, u64>::from([(network, timestamp_ms)]);
                let mut disconnected = false;
                loop {
                    match rx.recv_timeout(PLAYBACK_CURSOR_FLUSH_INTERVAL) {
                        Ok((network, timestamp_ms)) => {
                            updates
                                .entry(network)
                                .and_modify(|current| *current = (*current).max(timestamp_ms))
                                .or_insert(timestamp_ms);
                        }
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                for (network, timestamp_ms) in updates {
                    let Ok(network) = sanitize_path_component(&network) else {
                        continue;
                    };
                    if timestamp_ms <= persisted.get(&network).copied().unwrap_or(0) {
                        continue;
                    }
                    let path = cursor_dir.join(format!("{network}.cursor"));
                    if write_atomic(&path, timestamp_ms.to_string().as_bytes(), true).is_ok() {
                        persisted.insert(network, timestamp_ms);
                    }
                }
                if disconnected {
                    break;
                }
            }
        })
        .ok()?;
    Some((tx, worker))
}

impl StoreLogSink {
    #[cfg(test)]
    fn new(history: HistoryConfig, writer: LogWriter) -> Self {
        Self {
            history: Mutex::new(history),
            writer: Mutex::new(Some(writer)),
            logs_dir: PathBuf::new(),
            playback_cursor_dir: PathBuf::new(),
            playback_cursor_tx: Mutex::new(None),
            playback_cursor_worker: Mutex::new(None),
        }
    }

    fn with_optional_writer(
        history: HistoryConfig,
        writer: Option<LogWriter>,
        logs_dir: PathBuf,
        playback_cursor_dir: PathBuf,
    ) -> Self {
        let cursor_worker = spawn_playback_cursor_writer(playback_cursor_dir.clone());
        let (playback_cursor_tx, playback_cursor_worker) = match cursor_worker {
            Some((tx, worker)) => (Some(tx), Some(worker)),
            None => (None, None),
        };
        Self {
            history: Mutex::new(history),
            writer: Mutex::new(writer),
            logs_dir,
            playback_cursor_dir,
            playback_cursor_tx: Mutex::new(playback_cursor_tx),
            playback_cursor_worker: Mutex::new(playback_cursor_worker),
        }
    }

    fn update_history(&self, history: HistoryConfig) {
        if let Ok(mut guard) = self.history.lock() {
            *guard = history;
        }
    }

    fn ensure_writer(&self) -> Result<(), String> {
        let enabled = self
            .history
            .lock()
            .map(|history| history.logging)
            .unwrap_or(false);
        if !enabled {
            return Ok(());
        }
        let has_writer = self
            .writer
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false);
        if has_writer {
            return Ok(());
        }
        if self.logs_dir.as_os_str().is_empty() {
            return Ok(());
        }
        let writer = LogWriter::spawn(
            self.logs_dir.clone(),
            LOG_QUEUE_CAPACITY,
            DEFAULT_MAX_LOG_BYTES,
        )
        .map_err(|err| err.to_string())?;
        if let Ok(mut guard) = self.writer.lock() {
            if guard.is_none() {
                *guard = Some(writer);
            }
        }
        Ok(())
    }

    fn shutdown(&self) {
        if let Ok(mut guard) = self.writer.lock() {
            if let Some(writer) = guard.take() {
                writer.shutdown();
            }
        }
        if let Ok(mut guard) = self.playback_cursor_tx.lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.playback_cursor_worker.lock() {
            if let Some(worker) = guard.take() {
                let _ = worker.join();
            }
        }
    }
}

impl PlaybackCursorSink for StoreLogSink {
    fn load_timestamp_ms(&self, network: &str) -> Option<u64> {
        use std::io::Read;

        let network = sanitize_path_component(network).ok()?;
        if self.playback_cursor_dir.as_os_str().is_empty() {
            return None;
        }
        let path = self.playback_cursor_dir.join(format!("{network}.cursor"));
        let metadata = std::fs::metadata(&path).ok()?;
        if metadata.len() > PLAYBACK_CURSOR_MAX_BYTES {
            return None;
        }
        let mut contents = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(PLAYBACK_CURSOR_MAX_BYTES + 1)
            .read_to_string(&mut contents)
            .ok()?;
        if contents.len() as u64 > PLAYBACK_CURSOR_MAX_BYTES {
            return None;
        }
        contents.trim().parse().ok()
    }

    fn store_timestamp_ms(&self, network: &str, timestamp_ms: u64) {
        let Ok(network) = sanitize_path_component(network) else {
            return;
        };
        let Ok(guard) = self.playback_cursor_tx.lock() else {
            return;
        };
        let Some(tx) = guard.as_ref() else {
            return;
        };
        let _ = tx.try_send((network, timestamp_ms));
    }
}

impl LogSink for StoreLogSink {
    fn is_enabled(&self, network: &str, _target: &str) -> bool {
        let Ok(history) = self.history.lock() else {
            return false;
        };
        history
            .per_network
            .get(network)
            .and_then(|over| over.logging)
            .unwrap_or(history.logging)
    }

    fn log(&self, record: &EngineLogRecord) {
        let Ok(guard) = self.writer.lock() else {
            return;
        };
        let Some(writer) = guard.as_ref() else {
            return;
        };
        let _ = writer.try_log(LogRecord {
            network: record.network.clone(),
            target: record.target.clone(),
            timestamp_secs: record.timestamp_secs,
            line: record.line.clone(),
        });
    }

    fn load_recent(&self, network: &str, target: &str, limit: usize) -> Vec<String> {
        let configured = self.history.lock().map(|h| h.history_lines).unwrap_or(5000);
        let max_lines = if configured == 0 {
            0
        } else {
            limit.min(configured)
        };
        if max_lines == 0 || self.logs_dir.as_os_str().is_empty() {
            return Vec::new();
        }
        let net_dir = self.logs_dir.join(network);
        let exact_dir = net_dir.join(target);
        let dir = if exact_dir.is_dir() {
            exact_dir
        } else if let Ok(net_entries) = std::fs::read_dir(&net_dir) {
            let target_lower = target.to_ascii_lowercase();
            match net_entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .find(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|name| name.to_ascii_lowercase() == target_lower)
                }) {
                Some(found) => found,
                None => return Vec::new(),
            }
        } else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("log"))
            .collect();
        files.sort();

        // Bounded tail read budget per file (~256 bytes/line, clamped 128 KiB..=4 MiB).
        let max_tail_bytes: u64 = (max_lines as u64)
            .saturating_mul(256)
            .clamp(128 * 1024, 4 * 1024 * 1024);

        let mut collected = Vec::new();
        for path in files.into_iter().rev() {
            if collected.len() >= max_lines {
                break;
            }
            let needed = max_lines - collected.len();
            let mut file_lines = read_tail_lines(&path, max_tail_bytes, needed);
            file_lines.append(&mut collected);
            collected = file_lines;
        }
        collected
    }
}

/// Reads at most the last `max_lines` non-empty lines from the tail of `path`,
/// seeking at most `max_tail_bytes` from EOF to avoid loading huge files into RAM.
fn read_tail_lines(path: &Path, max_tail_bytes: u64, max_lines: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    if max_lines == 0 || max_tail_bytes == 0 {
        return Vec::new();
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    let len = meta.len();
    let start = len.saturating_sub(max_tail_bytes);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    // Drop a potentially truncated leading line when we sought into the middle of the file.
    let slice = if start > 0 {
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => &buf[pos + 1..],
            None => return Vec::new(),
        }
    } else {
        &buf[..]
    };
    let text = String::from_utf8_lossy(slice);
    let mut lines: Vec<String> = text
        .lines()
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if lines.len() > max_lines {
        lines.drain(..lines.len() - max_lines);
    }
    lines
}

/// Export adapter writing UTF-8 channel transcripts atomically under
/// `data_dir/exports/` with `0600` permissions (chat transcripts are private).
struct FileExportSink {
    exports_dir: PathBuf,
}

impl ExportSink for FileExportSink {
    fn export(
        &self,
        format: ExportFormat,
        network: &str,
        target: &str,
        content: &str,
    ) -> Result<String, String> {
        let network_part = sanitize_path_component(network)
            .map_err(|err| format!("invalid export network name: {err}"))?;
        let target_part = sanitize_path_component(target)
            .map_err(|err| format!("invalid export channel name: {err}"))?;
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let date = format_utc_date(now_secs);
        let file_name = format!("{network_part}-{target_part}-{date}.{}", format.extension());
        let path = self.exports_dir.join(file_name);
        write_atomic(&path, content.as_bytes(), true)
            .map_err(|err| format!("could not write export file: {err}"))?;
        Ok(path.to_string_lossy().into_owned())
    }
}

fn build_startup_profiles(config: &AppConfig) -> Vec<StartupProfile> {
    let theme = theme_id_for(&config.appearance.theme);
    config
        .servers
        .iter()
        .enumerate()
        .map(|(index, server)| {
            let raw_id = u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX);
            let server_id = ServerId(raw_id);
            let tls_mode = if server.tls {
                TlsMode::Tls
            } else {
                TlsMode::PlainInsecure
            };
            let engine = EngineServerConfig {
                server_id,
                name: server.name.clone(),
                host: server.host.clone(),
                port: server.port,
                tls_mode,
                nick: server.nick.clone(),
                alt_nicks: server.alt_nicks.clone(),
                username: server.username.clone(),
                realname: server.realname.clone(),
                sasl_username: server.sasl_username.clone(),
                sasl_password: server
                    .sasl_password
                    .as_ref()
                    .map(|secret| secret.expose().to_owned()),
                sasl_mechanism: server.sasl_mechanism.clone(),
                server_password: server
                    .server_password
                    .as_ref()
                    .map(|secret| secret.expose().to_owned()),
                profile_id: Some(server.id.clone()),
                autoconnect: server.autoconnect,
                perform: server.perform.clone(),
                reconnect: server.reconnect,
                proxy: server.proxy.as_ref().map(|proxy| EngineProxyConfig {
                    kind: proxy.kind.as_str().to_owned(),
                    host: proxy.host.clone(),
                    port: proxy.port,
                }),
                encoding: server.encoding.clone(),
                byte_limit: server.byte_limit,
                auto_join: server.auto_join.clone(),
            };
            let name = if server.name.trim().is_empty() {
                server.id.clone()
            } else {
                server.name.clone()
            };
            let (accent_color, accent_fg) = rail_accent_colors(&name, theme);
            let ui = UiServerProfile {
                server_id,
                profile_id: server.id.clone(),
                name,
                host: server.host.clone(),
                port: server.port,
                tls: server.tls,
                accent_color: Some(accent_color),
                accent_fg: Some(accent_fg),
                nick: server.nick.clone(),
                alt_nicks: server.alt_nicks.clone(),
                username: server.username.clone(),
                realname: server.realname.clone(),
                sasl_username: server.sasl_username.clone(),
                sasl_mechanism: server.sasl_mechanism.clone(),
                has_sasl_password: server
                    .sasl_password
                    .as_ref()
                    .is_some_and(|secret| !secret.is_empty()),
                has_server_password: server
                    .server_password
                    .as_ref()
                    .is_some_and(|secret| !secret.is_empty()),
                autoconnect: server.autoconnect,
                perform: server.perform.clone(),
                reconnect: server.reconnect,
                proxy_kind: server
                    .proxy
                    .as_ref()
                    .map(|proxy| proxy.kind.as_str().to_owned()),
                proxy_host: server.proxy.as_ref().map(|proxy| proxy.host.clone()),
                proxy_port: server.proxy.as_ref().map(|proxy| proxy.port),
                encoding: server.encoding.clone(),
                byte_limit: server.byte_limit,
                auto_join: server
                    .auto_join
                    .iter()
                    .map(|entry| match entry.split_once(':') {
                        Some((channel, _)) if !channel.is_empty() => channel.to_owned(),
                        _ => entry.clone(),
                    })
                    .collect(),
            };
            StartupProfile { ui, engine }
        })
        .collect()
}

fn to_core_ui_state_snapshot(state: &UiState) -> UiStateSnapshot {
    UiStateSnapshot {
        window: UiWindowGeometry {
            width: state.window.width,
            height: state.window.height,
            x: state.window.x,
            y: state.window.y,
            maximized: state.window.maximized,
        },
        sidebar_width: state.sidebar_width,
        context_width: state.context_width,
        sidebar_collapsed: state.sidebar_collapsed,
        context_collapsed: state.context_collapsed,
        collapsed_sections: state.collapsed_sections.clone(),
        rail_order: state.rail_order.clone(),
        last_channel: state
            .last_channel
            .map(|(server_id, channel_id)| (ServerId(server_id), irc_core::ChannelId(channel_id))),
        drafts: state.drafts.clone(),
        density: state.density.clone(),
        theme: state.theme.clone(),
        emoji_recent: state.emoji_recent.clone(),
        emoji_favorites: state.emoji_favorites.clone(),
    }
}

/// In-memory UI session state controller with debounced atomic persistence.
struct UiStateController {
    path: PathBuf,
    state: UiState,
    dirty: bool,
    deadline: Option<Instant>,
}

impl UiStateController {
    fn new(path: PathBuf, state: UiState) -> Self {
        Self {
            path,
            state,
            dirty: false,
            deadline: None,
        }
    }

    fn mark_dirty(&mut self, now: Instant) {
        self.dirty = true;
        self.deadline = Some(now + UI_STATE_DEBOUNCE);
    }

    fn deadline(&self) -> Option<Instant> {
        if self.dirty { self.deadline } else { None }
    }

    fn is_due(&self, now: Instant) -> bool {
        self.dirty && self.deadline.is_some_and(|deadline| now >= deadline)
    }

    fn apply_patch(&mut self, patch: &UiStatePatch, now: Instant) {
        let mut changed = false;
        if let Some(width) = patch.sidebar_width {
            if self.state.sidebar_width != Some(width) {
                self.state.sidebar_width = Some(width);
                changed = true;
            }
        }
        if let Some(width) = patch.context_width {
            if self.state.context_width != Some(width) {
                self.state.context_width = Some(width);
                changed = true;
            }
        }
        if let Some(collapsed) = patch.sidebar_collapsed {
            if self.state.sidebar_collapsed != Some(collapsed) {
                self.state.sidebar_collapsed = Some(collapsed);
                changed = true;
            }
        }
        if let Some(collapsed) = patch.context_collapsed {
            if self.state.context_collapsed != Some(collapsed) {
                self.state.context_collapsed = Some(collapsed);
                changed = true;
            }
        }
        if let Some(sections) = &patch.collapsed_sections {
            if &self.state.collapsed_sections != sections {
                self.state.collapsed_sections = sections.clone();
                changed = true;
            }
        }
        if let Some(order) = &patch.rail_order {
            if &self.state.rail_order != order {
                self.state.rail_order = order.clone();
                changed = true;
            }
        }
        if let Some(recent) = &patch.emoji_recent {
            if &self.state.emoji_recent != recent {
                self.state.emoji_recent = recent
                    .iter()
                    .take(32)
                    .filter(|alias| alias.len() <= 64)
                    .cloned()
                    .collect();
                changed = true;
            }
        }
        if let Some(favorites) = &patch.emoji_favorites {
            if &self.state.emoji_favorites != favorites {
                self.state.emoji_favorites = favorites
                    .iter()
                    .take(32)
                    .filter(|alias| alias.len() <= 64)
                    .cloned()
                    .collect();
                changed = true;
            }
        }
        if let Some(last_channel) = patch.last_channel {
            let mapped = last_channel.map(|(server_id, channel_id)| (server_id.0, channel_id.0));
            if self.state.last_channel != mapped {
                self.state.last_channel = mapped;
                changed = true;
            }
        }
        if changed {
            self.mark_dirty(now);
        }
    }

    fn apply_draft(&mut self, conversation: &str, text: &str, now: Instant) {
        if !is_valid_conversation_key(conversation) {
            return;
        }
        let next = sanitize_draft(text);
        let changed = match next {
            Some(clean) => {
                if self.state.drafts.get(conversation) == Some(&clean) {
                    false
                } else {
                    self.state.drafts.insert(conversation.to_owned(), clean);
                    true
                }
            }
            None => self.state.drafts.remove(conversation).is_some(),
        };
        if changed {
            self.mark_dirty(now);
        }
    }

    fn capture_window(&mut self, window: &Window, now: Instant) {
        if window.is_minimized() {
            // Minimized windows report transient geometry; keep the last normal size.
            return;
        }
        let mut changed = false;
        let maximized = window.is_maximized();
        if self.state.window.maximized != Some(maximized) {
            self.state.window.maximized = Some(maximized);
            changed = true;
        }
        let scale = window.scale_factor();
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if !maximized {
            let size = window.inner_size();
            let logical_width = ((f64::from(size.width)) / scale).round();
            let logical_height = ((f64::from(size.height)) / scale).round();
            let width = logical_width.clamp(1.0, f64::from(u32::MAX)) as u32;
            let height = logical_height.clamp(1.0, f64::from(u32::MAX)) as u32;
            if width > 0 && self.state.window.width != width {
                self.state.window.width = width;
                changed = true;
            }
            if height > 0 && self.state.window.height != height {
                self.state.window.height = height;
                changed = true;
            }
            if let Ok(position) = window.outer_position() {
                let x = ((f64::from(position.x)) / scale).round();
                let y = ((f64::from(position.y)) / scale).round();
                let x = x.clamp(-32000.0, 32000.0) as i32;
                let y = y.clamp(-32000.0, 32000.0) as i32;
                if self.state.window.x != Some(x) {
                    self.state.window.x = Some(x);
                    changed = true;
                }
                if self.state.window.y != Some(y) {
                    self.state.window.y = Some(y);
                    changed = true;
                }
            }
        }
        if changed {
            self.mark_dirty(now);
        }
    }

    fn reset_layout(&mut self, now: Instant) {
        self.state.sidebar_width = None;
        self.state.context_width = None;
        self.state.sidebar_collapsed = None;
        self.state.context_collapsed = None;
        self.state.collapsed_sections.clear();
        self.state.rail_order.clear();
        self.state.last_channel = None;
        self.state.drafts.clear();
        self.mark_dirty(now);
    }

    fn flush(&mut self) -> Result<(), StoreError> {
        if !self.dirty {
            return Ok(());
        }
        save_ui_state(&self.path, &self.state)?;
        self.dirty = false;
        self.deadline = None;
        Ok(())
    }
}

fn flush_ui_state(
    controller: &mut UiStateController,
    window: &Window,
    proxy: &EventLoopProxy<UserEvent>,
) {
    controller.capture_window(window, Instant::now());
    if let Err(err) = controller.flush() {
        let notice = EventBatch {
            events: vec![CoreEvent::UserFriendlyNotice {
                server_id: None,
                severity: NoticeSeverity::Warning,
                title: "Could not save UI state".to_owned(),
                body: err.to_string(),
                action: None,
                notice_code: Some("could_not_save_ui_state".to_owned()),
            }],
        };
        for frame in encode_event_batch_chunked(&notice) {
            let _ = proxy.send_event(UserEvent::Batch(frame));
        }
    }
}

fn request_ui_state_flush(webview: &dioxus_desktop::wry::WebView) {
    let _ = webview.evaluate_script("window.zircFlushUiState && window.zircFlushUiState();");
}

fn build_snapshot_events(
    config: &AppConfig,
    profiles: &[StartupProfile],
    ui_state: &UiState,
    meta: &SettingsMeta,
) -> Vec<CoreEvent> {
    let mut packs = Vec::new();
    let store_paths = irc_store::StorePaths::resolve();
    if let Ok(loaded_packs) = irc_store::load_emoji_packs(&store_paths) {
        for pack in loaded_packs.iter().take(16) {
            let mut entries = Vec::new();
            for (index, emote) in pack.emotes.iter().take(256).enumerate() {
                let opaque = format!(
                    "{}-{}",
                    pack.id,
                    irc_format::hash_nick_fnv1a(&emote.alias) & 0xffff_ffff
                );
                entries.push(irc_core::CustomEmojiEntrySnapshot {
                    id: format!("{opaque}-{index}"),
                    alias: emote.alias.clone(),
                    label: emote.alias.replace('_', " "),
                    mime: "application/x-zirc-custom".to_owned(),
                    nsfw: pack.nsfw || emote.nsfw,
                });
            }
            packs.push(irc_core::CustomEmojiPackSnapshot {
                id: pack.id.clone(),
                name: pack.name.clone(),
                nsfw: pack.nsfw,
                entries,
            });
        }
    }

    vec![
        CoreEvent::UiConfigSnapshot {
            theme: config.appearance.theme.clone(),
            language: config.general.language.clone(),
            density: config.appearance.density.clone(),
            font_scale: config.appearance.font_scale,
            servers: profiles.iter().map(|profile| profile.ui.clone()).collect(),
        },
        CoreEvent::UiStateSnapshot {
            state: to_core_ui_state_snapshot(ui_state),
        },
        CoreEvent::SettingsSnapshot {
            settings: Box::new(to_ui_settings(config, meta)),
        },
        CoreEvent::CustomEmojiPacksSnapshot { packs },
    ]
}

fn build_startup_batch(
    config: &AppConfig,
    profiles: &[StartupProfile],
    loaded: &StartupConfig,
    ui_state: &UiState,
    meta: &SettingsMeta,
) -> EventBatch {
    let mut events = build_snapshot_events(config, profiles, ui_state, meta);

    for profile in profiles {
        events.push(CoreEvent::ServerStateChanged {
            server_id: profile.ui.server_id,
            state: ConnectionState::Disconnected { reason: None },
        });
        events.push(CoreEvent::ChannelListUpdated {
            server_id: profile.ui.server_id,
            channels: Vec::new(),
        });
    }

    if let Some((line, _message)) = &loaded.parse_error {
        events.push(CoreEvent::UserFriendlyNotice {
            server_id: None,
            severity: NoticeSeverity::Error,
            title: "Invalid configuration file".to_owned(),
            body: format!(
                "The configuration file could not be parsed at line {line}. Starting with default settings; the original file was not modified."
            ),
            action: None,
            notice_code: Some("invalid_config_file".to_owned()),
        });
    }
    if let Some(message) = &loaded.io_error {
        events.push(CoreEvent::UserFriendlyNotice {
            server_id: None,
            severity: NoticeSeverity::Warning,
            title: "Could not read configuration".to_owned(),
            body: message.clone(),
            action: None,
            notice_code: Some("config_read_failed".to_owned()),
        });
    }
    if let Some(first) = loaded.warnings.first() {
        events.push(CoreEvent::UserFriendlyNotice {
            server_id: None,
            severity: NoticeSeverity::Info,
            title: "Configuration warnings".to_owned(),
            body: format!(
                "{} unknown configuration entr{} ignored (first at line {}).",
                loaded.warnings.len(),
                if loaded.warnings.len() == 1 {
                    "y"
                } else {
                    "ies"
                },
                first.line
            ),
            action: None,
            notice_code: Some("config_warnings".to_owned()),
        });
    }

    EventBatch { events }
}

/// Rebuilds the frontend bootstrap without resetting live engine state.
///
/// Used when the WebView reloads; the engine follows up with `ResyncUi` so the
/// restored page receives the live server, channel, topic, and member state.
fn build_reload_batch(
    config: &AppConfig,
    profiles: &[StartupProfile],
    ui_state: &UiState,
    meta: &SettingsMeta,
) -> EventBatch {
    EventBatch {
        events: build_snapshot_events(config, profiles, ui_state, meta),
    }
}

fn evaluate_frame(webview: &dioxus_desktop::wry::WebView, frame: &str) -> Result<(), UiError> {
    let script = format!("window.zircReceiveBatch && window.zircReceiveBatch({frame});");
    webview
        .evaluate_script(&script)
        .map_err(|err| UiError::Platform(err.to_string()))
}

fn evaluate_batch(
    webview: &dioxus_desktop::wry::WebView,
    batch: &EventBatch,
) -> Result<(), UiError> {
    for frame in encode_event_batch_chunked(batch) {
        evaluate_frame(webview, &frame)?;
    }
    Ok(())
}

fn shutdown_engine(
    tx_cmd: &std::sync::mpsc::SyncSender<Command>,
    pump_handle: &mut Option<JoinHandle<()>>,
) {
    let _ = tx_cmd.send(Command::Shutdown);
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    while Instant::now() < deadline {
        let finished = pump_handle
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished);
        if finished {
            break;
        }
        std::thread::sleep(SHUTDOWN_POLL);
    }
    let finished = pump_handle
        .as_ref()
        .is_none_or(std::thread::JoinHandle::is_finished);
    if finished {
        if let Some(handle) = pump_handle.take() {
            let _ = handle.join();
        }
    }
}

fn shutdown_application(
    tx_cmd: &std::sync::mpsc::SyncSender<Command>,
    pump_handle: &mut Option<JoinHandle<()>>,
    log_sink: &StoreLogSink,
) {
    shutdown_engine(tx_cmd, pump_handle);
    log_sink.shutdown();
}

/// Launches the native window and blocks until it is closed.
///
/// # Errors
///
/// Returns [`UiError::Platform`] when the window, WebView, engine, or event
/// loop cannot be initialized.
pub fn run() -> Result<(), UiError> {
    let mut builder = EventLoopBuilder::<UserEvent>::with_user_event();
    #[cfg(unix)]
    {
        use dioxus_desktop::tao::platform::unix::EventLoopBuilderExtUnix;
        builder.with_app_id("org.zirc.Zirc");
    }
    let event_loop = builder.build();
    let proxy = event_loop.create_proxy();

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let _ = menu_proxy.send_event(UserEvent::TrayMenu(event.id));
    }));
    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = tray_proxy.send_event(UserEvent::TrayShow);
        }
    }));

    let paths = StorePaths::resolve();
    let config_path = paths.config_file();
    let config_path_for_io = config_path.clone();
    let exports_dir_for_config = paths.data_dir.join("exports");
    let loaded = load_startup_config(&config_path);
    let startup_config = loaded.config.clone();
    let settings_meta = SettingsMeta {
        config_dir: paths.config_dir.to_string_lossy().into_owned(),
        data_dir: paths.data_dir.to_string_lossy().into_owned(),
        logs_dir: paths.logs_dir().to_string_lossy().into_owned(),
        exports_dir: paths
            .data_dir
            .join("exports")
            .to_string_lossy()
            .into_owned(),
        keyring_available: keyring_available(),
        keyring_warnings: loaded.keyring_warnings.clone(),
    };
    let ui_state_path = paths.ui_state_file();
    let loaded_ui_state = load_ui_state(&ui_state_path);
    let restored_ui_state = loaded_ui_state.state.clone();

    let monitor_layout = MonitorLayout::from_monitors(
        event_loop.available_monitors(),
        event_loop.primary_monitor(),
    );
    let placement = clamp_window_placement(
        restored_ui_state.window.width,
        restored_ui_state.window.height,
        restored_ui_state.window.x,
        restored_ui_state.window.y,
        &monitor_layout.areas,
        monitor_layout.primary_index,
    );
    let mut window_builder = WindowBuilder::new()
        .with_title(WINDOW_TITLE)
        .with_window_icon(build_window_icon())
        .with_inner_size(LogicalSize::new(placement.width, placement.height))
        .with_min_inner_size(LogicalSize::new(WINDOW_MIN_WIDTH, WINDOW_MIN_HEIGHT));
    if let Some((x, y)) = placement.position {
        window_builder = window_builder.with_position(LogicalPosition::new(x, y));
    }
    if restored_ui_state.window.maximized == Some(true) {
        window_builder = window_builder.with_maximized(true);
    }
    let window = window_builder
        .build(&event_loop)
        .map_err(|err| UiError::Platform(err.to_string()))?;

    // Some backends only report monitors once a window exists. Re-run the clamp
    // with the window handle so a saved off-screen position is still recovered.
    if placement.position.is_none()
        && restored_ui_state.window.x.is_some()
        && restored_ui_state.window.y.is_some()
    {
        let window_layout =
            MonitorLayout::from_monitors(window.available_monitors(), window.primary_monitor());
        let adjusted = clamp_window_placement(
            restored_ui_state.window.width,
            restored_ui_state.window.height,
            restored_ui_state.window.x,
            restored_ui_state.window.y,
            &window_layout.areas,
            window_layout.primary_index,
        );
        if let Some((x, y)) = adjusted.position {
            window.set_outer_position(LogicalPosition::new(x, y));
        }
    }

    let profiles = build_startup_profiles(&startup_config);
    let mut startup_batch = build_startup_batch(
        &startup_config,
        &profiles,
        &loaded,
        &restored_ui_state,
        &settings_meta,
    );
    if let Some(warning) = &loaded_ui_state.warning {
        startup_batch.events.push(CoreEvent::UserFriendlyNotice {
            server_id: None,
            severity: NoticeSeverity::Warning,
            title: "Could not restore UI state".to_owned(),
            body: warning.clone(),
            action: None,
            notice_code: Some("ui_state_restore_failed".to_owned()),
        });
    }
    let logs_dir = paths.logs_dir();
    if let Err(err) = prune_logs(&logs_dir, startup_config.history.retention_days) {
        startup_batch.events.push(CoreEvent::UserFriendlyNotice {
            server_id: None,
            severity: NoticeSeverity::Warning,
            title: "Could not prune chat logs".to_owned(),
            body: err.to_string(),
            action: None,
            notice_code: Some("logs_prune_failed".to_owned()),
        });
    }
    let any_logging = startup_config.history.logging
        || startup_config
            .history
            .per_network
            .values()
            .any(|over| over.logging == Some(true));
    let writer = if any_logging {
        match LogWriter::spawn(logs_dir.clone(), LOG_QUEUE_CAPACITY, DEFAULT_MAX_LOG_BYTES) {
            Ok(writer) => Some(writer),
            Err(err) => {
                startup_batch.events.push(CoreEvent::UserFriendlyNotice {
                    server_id: None,
                    severity: NoticeSeverity::Warning,
                    title: "Chat logging unavailable".to_owned(),
                    body: format!("Could not start the chat log writer: {err}"),
                    action: None,
                    notice_code: Some("logging_unavailable".to_owned()),
                });
                None
            }
        }
    } else {
        None
    };
    let store_log_sink: Arc<StoreLogSink> = Arc::new(StoreLogSink::with_optional_writer(
        startup_config.history.clone(),
        writer,
        logs_dir.clone(),
        paths.data_dir.join("playback-cursors"),
    ));
    let export_sink = Arc::new(FileExportSink {
        exports_dir: paths.data_dir.join("exports"),
    });
    let engine_servers: Vec<EngineServerConfig> = profiles
        .iter()
        .map(|profile| profile.engine.clone())
        .collect();
    let sink = Arc::new(FileConfigSink::new(
        config_path,
        startup_config.clone(),
        loaded.needs_backup(),
    ));
    let sink_for_pump = Arc::clone(&sink);
    let meta_for_pump = settings_meta.clone();
    let sink_for_resync = Arc::clone(&sink_for_pump);
    let meta_for_resync = meta_for_pump.clone();
    let startup_config_for_resync = startup_config.clone();
    let engine_config = EngineConfig {
        theme: theme_id_for(&startup_config.appearance.theme),
        raw_log: startup_config.advanced.raw_log,
        accept_self_signed_tls: startup_config.privacy.tls_policy == "accept-self-signed",
        ..EngineConfig::default()
    };
    let hooks = EngineHooks::default()
        .with_config_sink(sink)
        .with_export_sink(export_sink)
        .with_log_sink(Arc::clone(&store_log_sink) as Arc<dyn LogSink>)
        .with_playback_cursor_sink(Arc::clone(&store_log_sink) as Arc<dyn PlaybackCursorSink>);
    let log_sink_for_shutdown = Arc::clone(&store_log_sink);
    let engine = Engine::spawn_with_hooks(engine_config, engine_servers, hooks)
        .map_err(|err| UiError::Platform(format!("could not start engine coordinator: {err}")))?;
    let tx_cmd = engine.command_sender().clone();
    let pump_proxy = proxy.clone();
    let pump_handle = std::thread::Builder::new()
        .name("zirc-ui-pump".to_owned())
        .spawn(move || {
            let mut unread_totals: HashMap<ServerId, u32> = HashMap::new();
            while let Ok(mut batch) = engine.events().recv() {
                if let Some(total) = update_unread_totals(&mut unread_totals, &batch) {
                    if pump_proxy
                        .send_event(UserEvent::UnreadTotal(total))
                        .is_err()
                    {
                        return;
                    }
                }
                let has_config_update = batch
                    .events
                    .iter()
                    .any(|event| matches!(event, CoreEvent::ConfigUpdated { .. }));
                if has_config_update {
                    if let Ok(config) = sink_for_pump.snapshot() {
                        batch.events.push(CoreEvent::SettingsSnapshot {
                            settings: Box::new(to_ui_settings(&config, &meta_for_pump)),
                        });
                        if pump_proxy
                            .send_event(UserEvent::ConfigReloaded(Box::new(config)))
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                for frame in encode_event_batch_chunked(&batch) {
                    if pump_proxy.send_event(UserEvent::Batch(frame)).is_err() {
                        return;
                    }
                }
            }
            // Dropping the engine joins the coordinator thread if still running.
        })
        .map_err(|err| UiError::Platform(err.to_string()))?;

    for profile in &profiles {
        if profile.ui.autoconnect {
            let _ = tx_cmd.try_send(Command::ConnectServer {
                server_id: profile.ui.server_id,
            });
        }
    }

    let inbox: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let ui_inbox: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let invalid_frames = Arc::new(AtomicU64::new(0));
    let ipc_proxy = proxy.clone();
    let ipc_inbox = Arc::clone(&inbox);
    let ipc_ui_inbox = Arc::clone(&ui_inbox);
    let ipc_invalid = Arc::clone(&invalid_frames);
    let mut web_context = WebContext::new(None);
    let webview_builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url("zirc://app/")
        .with_custom_protocol("zirc".to_owned(), |_id, request| {
            protocol_response(&request)
        })
        .with_ipc_handler(move |request: Request<String>| {
            handle_ipc(
                request.into_body(),
                &ipc_proxy,
                &ipc_inbox,
                &ipc_ui_inbox,
                &ipc_invalid,
            );
        })
        .with_navigation_handler(|url| is_internal_navigation_allowed(&url))
        .with_initialization_script(BRIDGE_SCRIPT);

    let webview = {
        #[cfg(target_os = "linux")]
        {
            use dioxus_desktop::tao::platform::unix::WindowExtUnix;
            use dioxus_desktop::wry::WebViewBuilderExtUnix;

            let vbox = window.default_vbox().ok_or_else(|| {
                UiError::Platform("GTK window does not expose a default container".to_owned())
            })?;
            webview_builder
                .build_gtk(vbox)
                .map_err(|err| UiError::Platform(err.to_string()))?
        }
        #[cfg(not(target_os = "linux"))]
        {
            webview_builder
                .build(&window)
                .map_err(|err| UiError::Platform(err.to_string()))?
        }
    };

    // Tray failures (missing appindicator/DBus, no tray host) are non-fatal:
    // the window keeps running normally and close-to-tray falls back to quit.
    let tray = Tray::build(
        &startup_config.general.language,
        startup_config.notifications.dnd,
        0,
    )
    .ok();
    let mut close_to_tray = startup_config.general.close_to_tray;
    let mut dnd_active = startup_config.notifications.dnd;
    let mut window_focused = true;
    let mut notify_policy = NotificationPolicy {
        enabled: startup_config.notifications.enabled,
        mentions_only: startup_config.notifications.mentions_only,
        dm_enabled: startup_config.notifications.dm,
        dnd: startup_config.notifications.dnd,
        suppress_when_focused: startup_config.notifications.active_window_suppress,
    };
    let mut notify_limiter = NotificationRateLimiter::new(DEFAULT_THROTTLE);
    let logs_dir_for_clear = logs_dir.clone();
    let cache_dir_for_clear = paths.cache_dir.clone();

    let mut bridge = UiBridge::new(DesktopHost::new(
        proxy.clone(),
        Arc::clone(&inbox),
        Arc::clone(&invalid_frames),
    ));
    let mut ready = false;
    let mut pending_batches: VecDeque<String> = VecDeque::new();
    let mut startup_batch = Some(startup_batch);
    let mut pump_handle = Some(pump_handle);
    let mut overflow_notified = false;
    let mut ui_controller = UiStateController::new(ui_state_path, restored_ui_state);
    let mut close_flush_deadline: Option<Instant> = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let now = Instant::now();

        if let Some(deadline) = close_flush_deadline {
            if now >= deadline {
                flush_ui_state(&mut ui_controller, &window, &proxy);
                shutdown_application(&tx_cmd, &mut pump_handle, &log_sink_for_shutdown);
                *control_flow = ControlFlow::Exit;
                return;
            }
        }
        if ui_controller.is_due(now) {
            flush_ui_state(&mut ui_controller, &window, &proxy);
        }

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // Hiding without a usable tray would strand the process with no UI,
                // so close-to-tray only applies when the tray was built successfully.
                if close_action(close_to_tray && tray.is_some()) == CloseAction::HideToTray {
                    flush_ui_state(&mut ui_controller, &window, &proxy);
                    request_ui_state_flush(&webview);
                    window.set_visible(false);
                } else {
                    flush_ui_state(&mut ui_controller, &window, &proxy);
                    request_ui_state_flush(&webview);
                    let deadline = now + UI_STATE_CLOSE_FLUSH_TIMEOUT;
                    close_flush_deadline = Some(deadline);
                    *control_flow = ControlFlow::WaitUntil(deadline);
                    return;
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_) | WindowEvent::Moved(_),
                ..
            } => {
                ui_controller.capture_window(&window, now);
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(focused),
                ..
            } => {
                window_focused = focused;
            }
            Event::UserEvent(UserEvent::Quit) => {
                flush_ui_state(&mut ui_controller, &window, &proxy);
                request_ui_state_flush(&webview);
                let deadline = now + UI_STATE_CLOSE_FLUSH_TIMEOUT;
                close_flush_deadline = Some(deadline);
                *control_flow = ControlFlow::WaitUntil(deadline);
                return;
            }
            Event::UserEvent(UserEvent::TrayMenu(id)) => match tray_action(&id) {
                Some(TrayAction::ToggleWindow) => {
                    if window.is_visible() {
                        window.set_visible(false);
                    } else {
                        window.set_visible(true);
                        window.set_focus();
                    }
                }
                Some(TrayAction::ToggleDnd) => {
                    dnd_active = !dnd_active;
                    notify_policy.dnd = dnd_active;
                    if let Some(tray) = tray.as_ref() {
                        tray.set_dnd(dnd_active);
                    }
                }
                Some(TrayAction::Quit) => {
                    flush_ui_state(&mut ui_controller, &window, &proxy);
                    request_ui_state_flush(&webview);
                    let deadline = now + UI_STATE_CLOSE_FLUSH_TIMEOUT;
                    close_flush_deadline = Some(deadline);
                    *control_flow = ControlFlow::WaitUntil(deadline);
                    return;
                }
                None => {}
            },
            Event::UserEvent(UserEvent::TrayShow) => {
                if !window.is_visible() {
                    window.set_visible(true);
                }
                window.set_focus();
            }
            Event::UserEvent(UserEvent::UnreadTotal(total)) => {
                if let Some(tray) = tray.as_ref() {
                    tray.set_unread(total);
                }
            }
            Event::UserEvent(UserEvent::Ready) => {
                let reloaded = ready;
                ready = true;
                let batch = if reloaded {
                    let config = sink_for_resync
                        .snapshot()
                        .unwrap_or_else(|_| startup_config_for_resync.clone());
                    let profiles = build_startup_profiles(&config);
                    build_reload_batch(&config, &profiles, &ui_controller.state, &meta_for_resync)
                } else {
                    startup_batch.take().unwrap_or_default()
                };
                if evaluate_batch(&webview, &batch).is_err() {
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                if reloaded {
                    // The new page needs the live session state the engine kept
                    // across the WebView reload.
                    let _ = tx_cmd.try_send(Command::ResyncUi);
                }
                while let Some(frame) = pending_batches.pop_front() {
                    if evaluate_frame(&webview, &frame).is_err() {
                        *control_flow = ControlFlow::Exit;
                        return;
                    }
                }
            }
            Event::UserEvent(UserEvent::Batch(json)) => {
                if ready {
                    if evaluate_frame(&webview, &json).is_err() {
                        *control_flow = ControlFlow::Exit;
                    }
                } else {
                    if pending_batches.len() >= MAX_PENDING_BATCHES {
                        let _ = pending_batches.pop_front();
                    }
                    pending_batches.push_back(json);
                }
            }
            Event::UserEvent(UserEvent::UiState) => {
                let frames = match ui_inbox.lock() {
                    Ok(mut queue) => queue.drain(..).collect::<Vec<_>>(),
                    Err(_) => {
                        invalid_frames.fetch_add(1, Ordering::Relaxed);
                        Vec::new()
                    }
                };
                for frame in frames {
                    match decode_ui_state_command(&frame) {
                        Ok(UiStateCommand::SaveUiState(patch)) => {
                            ui_controller.apply_patch(&patch, now);
                        }
                        Ok(UiStateCommand::SaveDraft { conversation, text }) => {
                            ui_controller.apply_draft(&conversation, &text, now);
                        }
                        Ok(UiStateCommand::ResetUiState) => {
                            ui_controller.reset_layout(now);
                            let _ = ui_controller.flush();
                            let reset_batch = EventBatch {
                                events: vec![CoreEvent::UiStateSnapshot {
                                    state: to_core_ui_state_snapshot(&ui_controller.state),
                                }],
                            };
                            let _ = evaluate_batch(&webview, &reset_batch);
                        }
                        Err(JsonCodecError::IgnoredCommand(_)) => {}
                        Err(_) => {
                            invalid_frames.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                if close_flush_deadline.is_some() {
                    flush_ui_state(&mut ui_controller, &window, &proxy);
                }
            }
            Event::UserEvent(UserEvent::ConfigReloaded(config)) => {
                close_to_tray = config.general.close_to_tray;
                dnd_active = config.notifications.dnd;
                notify_policy = NotificationPolicy {
                    enabled: config.notifications.enabled,
                    mentions_only: config.notifications.mentions_only,
                    dm_enabled: config.notifications.dm,
                    dnd: config.notifications.dnd,
                    suppress_when_focused: config.notifications.active_window_suppress,
                };
                if let Some(tray) = tray.as_ref() {
                    tray.set_dnd(dnd_active);
                }
                log_sink_for_shutdown.update_history(config.history.clone());
                if let Err(message) = log_sink_for_shutdown.ensure_writer() {
                    let notice = EventBatch {
                        events: vec![CoreEvent::UserFriendlyNotice {
                            server_id: None,
                            severity: NoticeSeverity::Warning,
                            title: "Chat logging unavailable".to_owned(),
                            body: format!("Could not start the chat log writer: {message}"),
                            action: None,
                            notice_code: Some("logging_unavailable".to_owned()),
                        }],
                    };
                    let _ = evaluate_batch(&webview, &notice);
                }
            }
            Event::UserEvent(UserEvent::ClearHistory) => {
                let logs_result = clear_directory_contents(&logs_dir_for_clear, 8);
                let cache_result = clear_directory_contents(&cache_dir_for_clear, 8);
                if let Err(message) = logs_result.and(cache_result) {
                    let notice = EventBatch {
                        events: vec![CoreEvent::UserFriendlyNotice {
                            server_id: None,
                            severity: NoticeSeverity::Warning,
                            title: "Could not clear history".to_owned(),
                            body: message,
                            action: None,
                            notice_code: Some("clear_history_failed".to_owned()),
                        }],
                    };
                    let _ = evaluate_batch(&webview, &notice);
                }
                let _ = tx_cmd.try_send(Command::ClearHistory);
            }
            Event::UserEvent(UserEvent::ExportConfig { include_secrets }) => {
                let loaded = irc_store::load_config(&config_path_for_io);
                let cfg = match loaded {
                    Ok(parsed) => parsed.config,
                    Err(_) => AppConfig::default(),
                };
                let content = irc_store::config::export_config(&cfg, include_secrets);
                let now_secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0);
                let date = format_utc_date(now_secs);
                let path = exports_dir_for_config.join(format!("zirc-config-{date}.conf"));
                let notice = match write_atomic(&path, content.as_bytes(), true) {
                    Ok(()) => EventBatch {
                        events: vec![CoreEvent::UserFriendlyNotice {
                            server_id: None,
                            severity: NoticeSeverity::Info,
                            title: "Configuration exported".to_owned(),
                            body: path.to_string_lossy().into_owned(),
                            action: None,
                            notice_code: Some("config_exported".to_owned()),
                        }],
                    },
                    Err(err) => EventBatch {
                        events: vec![CoreEvent::UserFriendlyNotice {
                            server_id: None,
                            severity: NoticeSeverity::Warning,
                            title: "Could not export configuration".to_owned(),
                            body: err.to_string(),
                            action: None,
                            notice_code: Some("config_export_failed".to_owned()),
                        }],
                    },
                };
                let _ = evaluate_batch(&webview, &notice);
            }
            Event::UserEvent(UserEvent::ImportConfig { text }) => {
                let notice = match irc_store::config::import_config(&text) {
                    Ok(imported) => {
                        let backup_path = config_path_for_io.with_extension("conf.bak");
                        if let Ok(existing) = std::fs::read(&config_path_for_io) {
                            let _ = write_atomic(&backup_path, &existing, true);
                        }
                        match irc_store::save_config(&config_path_for_io, &imported) {
                            Ok(()) => EventBatch {
                                events: vec![CoreEvent::UserFriendlyNotice {
                                    server_id: None,
                                    severity: NoticeSeverity::Info,
                                    title: "Configuration imported".to_owned(),
                                    body: format!(
                                        "Saved {} network(s) to {}",
                                        imported.servers.len(),
                                        config_path_for_io.display()
                                    ),
                                    action: None,
                                    notice_code: Some("config_imported".to_owned()),
                                }],
                            },
                            Err(err) => EventBatch {
                                events: vec![CoreEvent::UserFriendlyNotice {
                                    server_id: None,
                                    severity: NoticeSeverity::Warning,
                                    title: "Could not save imported configuration".to_owned(),
                                    body: err.to_string(),
                                    action: None,
                                    notice_code: Some("config_import_failed".to_owned()),
                                }],
                            },
                        }
                    }
                    Err(err) => EventBatch {
                        events: vec![CoreEvent::UserFriendlyNotice {
                            server_id: None,
                            severity: NoticeSeverity::Warning,
                            title: "Invalid configuration".to_owned(),
                            body: err.to_string(),
                            action: None,
                            notice_code: Some("config_import_invalid".to_owned()),
                        }],
                    },
                };
                let _ = evaluate_batch(&webview, &notice);
            }
            Event::UserEvent(UserEvent::Notify(req)) => {
                if should_notify(&notify_policy, &req, window_focused)
                    && notify_limiter.allow(&req.channel_key, now)
                {
                    let _ = send_desktop_notification(&req.title, &req.body);
                }
            }
            Event::UserEvent(UserEvent::Ipc) => {
                for command in bridge.poll_commands() {
                    match tx_cmd.try_send(command) {
                        Ok(()) => {
                            overflow_notified = false;
                        }
                        Err(TrySendError::Full(_)) => {
                            if !overflow_notified {
                                overflow_notified = true;
                                let notice = EventBatch {
                                    events: vec![CoreEvent::UserFriendlyNotice {
                                        server_id: None,
                                        severity: NoticeSeverity::Warning,
                                        title: "Engine is busy".to_owned(),
                                        body: "Commands are arriving faster than the engine can process them. Please wait a moment.".to_owned(),
                                        action: None,
                                        notice_code: Some("engine_busy".to_owned()),
                                    }],
                                };
                                if bridge.dispatch_batch(&notice).is_err() {
                                    *control_flow = ControlFlow::Exit;
                                    return;
                                }
                            }
                        }
                        Err(TrySendError::Disconnected(_)) => {
                            *control_flow = ControlFlow::Exit;
                            return;
                        }
                    }
                }
            }
            _ => {}
        }

        if let Some(deadline) = close_flush_deadline {
            *control_flow = ControlFlow::WaitUntil(deadline);
        } else if let Some(deadline) = ui_controller.deadline() {
            *control_flow = ControlFlow::WaitUntil(deadline);
        }
    });
}

fn clear_directory_contents(dir: &Path, depth_left: usize) -> Result<(), String> {
    if depth_left == 0 {
        return Ok(());
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("could not read {}: {err}", dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|err| format!("could not read directory entry: {err}"))?;
        let path = entry.path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            clear_directory_contents(&path, depth_left - 1)?;
            let _ = std::fs::remove_dir(&path);
        } else if metadata.is_file() {
            std::fs::remove_file(&path)
                .map_err(|err| format!("could not remove {}: {err}", path.display()))?;
        }
    }
    Ok(())
}

fn protocol_response(request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let uri = request.uri().to_string();
    match get_asset(&uri) {
        Ok(asset) => {
            let built = Response::builder()
                .status(StatusCode::OK)
                .header("Content-Type", asset.content_type)
                .header("Content-Security-Policy", CSP_HEADER)
                .header("X-Content-Type-Options", "nosniff")
                .body(Cow::Borrowed(asset.bytes));
            built.unwrap_or_else(|_| {
                text_response(StatusCode::INTERNAL_SERVER_ERROR, b"Internal Server Error")
            })
        }
        Err(_) => match get_custom_emoji_asset(&uri) {
            Ok(asset) => {
                let built = Response::builder()
                    .status(StatusCode::OK)
                    .header("Content-Type", asset.content_type)
                    .header("Content-Security-Policy", CSP_HEADER)
                    .header("X-Content-Type-Options", "nosniff")
                    .body(Cow::Owned(asset.bytes));
                built.unwrap_or_else(|_| {
                    text_response(StatusCode::INTERNAL_SERVER_ERROR, b"Internal Server Error")
                })
            }
            Err(_) => text_response(StatusCode::NOT_FOUND, b"Not Found"),
        },
    }
}

fn text_response(status: StatusCode, body: &'static [u8]) -> Response<Cow<'static, [u8]>> {
    let mut response = Response::new(Cow::Borrowed(body));
    *response.status_mut() = status;
    response
}

fn handle_ipc(
    frame: String,
    proxy: &EventLoopProxy<UserEvent>,
    inbox: &Arc<Mutex<VecDeque<String>>>,
    ui_inbox: &Arc<Mutex<VecDeque<String>>>,
    invalid_frames: &Arc<AtomicU64>,
) {
    if validate_json_frame(&frame).is_err() {
        invalid_frames.fetch_add(1, Ordering::Relaxed);
        return;
    }

    match json_string_field(&frame, "type").as_deref() {
        Some("Ready") => {
            let _ = proxy.send_event(UserEvent::Ready);
        }
        Some("Quit" | "CloseWindow") => {
            let _ = proxy.send_event(UserEvent::Quit);
        }
        Some("OpenExternalUrl") => {
            if let Some(url) = json_string_field(&frame, "url") {
                let _ = open_external_url(&url);
            }
        }
        Some("clear_history") => {
            let _ = proxy.send_event(UserEvent::ClearHistory);
        }
        Some("export_config") => {
            let include_secrets = frame.contains("\"include_secrets\":true")
                || frame.contains("\"include_secrets\": true");
            let _ = proxy.send_event(UserEvent::ExportConfig { include_secrets });
        }
        Some("import_config") => {
            if let Some(text) = json_string_field(&frame, "text") {
                let _ = proxy.send_event(UserEvent::ImportConfig { text });
            }
        }
        Some("notify") => {
            let channel_key = json_string_field(&frame, "channel_key").unwrap_or_default();
            let title = json_string_field(&frame, "title").unwrap_or_default();
            let body = json_string_field(&frame, "body").unwrap_or_default();
            let json_bool = |key: &str| {
                let compact = format!("\"{key}\":true");
                let spaced = format!("\"{key}\": true");
                frame.contains(&compact) || frame.contains(&spaced)
            };
            let _ = proxy.send_event(UserEvent::Notify(NotificationRequest {
                channel_key,
                title,
                body,
                is_mention: json_bool("is_mention"),
                is_dm: json_bool("is_dm"),
                is_muted: json_bool("is_muted"),
                is_self: json_bool("is_self"),
            }));
        }
        Some("save_ui_state" | "draft_changed" | "reset_ui_state") => match ui_inbox.lock() {
            Ok(mut queue) => {
                if queue.len() >= MAX_IPC_INBOX {
                    invalid_frames.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                queue.push_back(frame);
                drop(queue);
                let _ = proxy.send_event(UserEvent::UiState);
            }
            Err(_) => {
                invalid_frames.fetch_add(1, Ordering::Relaxed);
            }
        },
        Some(_) => match inbox.lock() {
            Ok(mut queue) => {
                if queue.len() >= MAX_IPC_INBOX {
                    invalid_frames.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                queue.push_back(frame);
                drop(queue);
                let _ = proxy.send_event(UserEvent::Ipc);
            }
            Err(_) => {
                invalid_frames.fetch_add(1, Ordering::Relaxed);
            }
        },
        None => {
            invalid_frames.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Extracts a top-level JSON string field without a full parser dependency.
///
/// The frame is validated by [`validate_json_frame`] before this helper is
/// called, and callers only use the result for whitelisted actions (trusted
/// scheme filtering, URL sanitization, or event selection).
fn json_string_field(frame: &str, key: &str) -> Option<String> {
    let bytes = frame.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }

        let start = i + 1;
        let mut j = start;
        while j < bytes.len() {
            match bytes[j] {
                b'\\' => j += 2,
                b'"' => break,
                _ => j += 1,
            }
        }
        if j >= bytes.len() {
            return None;
        }

        let candidate = &frame[start..j];
        let mut k = j + 1;
        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        if k < bytes.len() && bytes[k] == b':' {
            k += 1;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if candidate == key && k < bytes.len() && bytes[k] == b'"' {
                let value_start = k + 1;
                let mut m = value_start;
                while m < bytes.len() {
                    match bytes[m] {
                        b'\\' => m += 2,
                        b'"' => break,
                        _ => m += 1,
                    }
                }
                if m < bytes.len() {
                    return Some(frame[value_start..m].to_owned());
                }
                return None;
            }
        }

        i = j + 1;
    }

    None
}

/// Renders a crisp 64x64 RGBA window icon matching `packaging/icons/org.zirc.Zirc.svg`
/// without any external image-decoding dependencies.
fn build_window_icon() -> Option<Icon> {
    const SIZE: u32 = 64;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    let blend = |dst: &mut [u8], r: u8, g: u8, b: u8, a: f32| {
        let a = a.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let inv = 1.0 - a;
        dst[0] = (r as f32 * a + dst[0] as f32 * inv).round() as u8;
        dst[1] = (g as f32 * a + dst[1] as f32 * inv).round() as u8;
        dst[2] = (b as f32 * a + dst[2] as f32 * inv).round() as u8;
        dst[3] = (255.0 * (a + (dst[3] as f32 / 255.0) * inv)).round() as u8;
    };

    let dist_seg = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let vx = bx - ax;
        let vy = by - ay;
        let len2 = vx * vx + vy * vy;
        let t = if len2 > 0.0 {
            (((px - ax) * vx + (py - ay) * vy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cx = ax + t * vx;
        let cy = ay + t * vy;
        ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
    };

    let rounded_box_sdf = |px: f32, py: f32, half: f32, radius: f32| -> f32 {
        let qx = (px - 64.0).abs() - (half - radius);
        let qy = (py - 64.0).abs() - (half - radius);
        let ox = qx.max(0.0);
        let oy = qy.max(0.0);
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - radius
    };

    for y in 0..SIZE {
        for x in 0..SIZE {
            // Sample in 128x128 SVG coordinate space.
            let px = (x as f32 + 0.5) * 2.0;
            let py = (y as f32 + 0.5) * 2.0;
            let idx = ((y * SIZE + x) * 4) as usize;
            let pixel = &mut rgba[idx..idx + 4];

            // Outer rounded rect (x=8..120, rx=28) with stroke #5B9BFF (6px) and fill #1E222B.
            let d_rect = rounded_box_sdf(px, py, 56.0, 28.0);
            let outer_cov = (1.5 - d_rect).clamp(0.0, 1.0);
            if outer_cov > 0.0 {
                blend(pixel, 0x1E, 0x22, 0x2B, outer_cov);
                let stroke_cov = (3.5 - d_rect.abs()).clamp(0.0, 1.0);
                blend(pixel, 0x5B, 0x9B, 0xFF, stroke_cov);
            }

            // "Z" stroke: M36 42 H92 L46 86 H92 (stroke-width=11, round caps).
            let d_z = dist_seg(px, py, 36.0, 42.0, 92.0, 42.0)
                .min(dist_seg(px, py, 92.0, 42.0, 46.0, 86.0))
                .min(dist_seg(px, py, 46.0, 86.0, 92.0, 86.0));
            let z_cov = (6.0 - d_z).clamp(0.0, 1.0);
            blend(pixel, 0xED, 0xF1, 0xF7, z_cov);

            // Green status dot: cx=96 cy=36 r=8 (#3DD68C).
            let d_dot = ((px - 96.0).powi(2) + (py - 36.0).powi(2)).sqrt() - 8.0;
            let dot_cov = (1.0 - d_dot).clamp(0.0, 1.0);
            blend(pixel, 0x3D, 0xD6, 0x8C, dot_cov);
        }
    }

    Icon::from_rgba(rgba, SIZE, SIZE).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use irc_core::ChannelSummary;
    use irc_store::ServerConfig;

    #[test]
    fn serves_embedded_assets_with_csp_header() {
        let request = Request::builder()
            .uri("zirc://app/js/chat.js")
            .body(Vec::new())
            .expect("request should build");
        let response = protocol_response(&request);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("Content-Type")
                .and_then(|v| v.to_str().ok()),
            Some("text/javascript; charset=utf-8")
        );
        assert_eq!(
            response
                .headers()
                .get("Content-Security-Policy")
                .and_then(|v| v.to_str().ok()),
            Some(CSP_HEADER)
        );
        assert!(!response.body().is_empty());
    }

    #[test]
    fn serves_index_for_root_and_rejects_traversal() {
        let root = Request::builder()
            .uri("zirc://app/")
            .body(Vec::new())
            .expect("request should build");
        assert_eq!(protocol_response(&root).status(), StatusCode::OK);

        let traversal = Request::builder()
            .uri("zirc://app/../Cargo.toml")
            .body(Vec::new())
            .expect("request should build");
        assert_eq!(
            protocol_response(&traversal).status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn extracts_flat_json_string_fields() {
        let frame = r#"{"type":"OpenExternalUrl","url":"https://example.org/a"}"#;
        assert_eq!(
            json_string_field(frame, "type").as_deref(),
            Some("OpenExternalUrl")
        );
        assert_eq!(
            json_string_field(frame, "url").as_deref(),
            Some("https://example.org/a")
        );
        assert_eq!(json_string_field(frame, "missing"), None);
    }

    #[test]
    fn builds_startup_snapshot_without_secrets_or_channel_keys() {
        let mut config = AppConfig::default();
        config.appearance.theme = "light".to_owned();
        let mut server = ServerConfig::with_defaults("libera");
        server.name = "Libera.Chat".to_owned();
        server.host = "irc.libera.chat".to_owned();
        server.nick = "alice".to_owned();
        server.sasl_username = Some("alice".to_owned());
        server.sasl_password = Some(irc_store::SecretString::new("super-secret"));
        server.server_password = Some(irc_store::SecretString::new("hunter2"));
        server.auto_join = vec!["#rust:channel-key".to_owned()];
        config.servers.push(server);
        let profiles = build_startup_profiles(&config);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].ui.server_id, ServerId(1));
        assert_eq!(profiles[0].ui.profile_id, "libera");
        assert_eq!(profiles[0].engine.server_id, ServerId(1));
        let loaded = StartupConfig {
            config: config.clone(),
            warnings: Vec::new(),
            keyring_warnings: vec!["keyring unavailable".to_owned()],
            parse_error: Some((3, "bad".to_owned())),
            io_error: None,
        };
        let meta = SettingsMeta {
            keyring_warnings: loaded.keyring_warnings.clone(),
            ..SettingsMeta::default()
        };
        let batch = build_startup_batch(&config, &profiles, &loaded, &UiState::default(), &meta);
        let encoded = encode_event_batch_chunked(&batch).join("\n");
        assert!(encoded.contains("\"type\":\"ui_config_snapshot\""));
        assert!(encoded.contains("\"type\":\"ui_state_snapshot\""));
        assert!(encoded.contains("\"type\":\"settings_snapshot\""));
        assert!(encoded.contains("\"keyring_available\""));
        assert!(encoded.contains("\"keyring_warnings\":[\"keyring unavailable\"]"));
        assert!(encoded.contains("\"profile_id\":\"libera\""));
        assert!(encoded.contains("\"theme\":\"light\""));
        assert!(encoded.contains("\"accent_color\":\"#"));
        assert!(encoded.contains("\"accent_fg\":\"#"));
        assert!(encoded.contains("line 3"));
        assert!(!encoded.contains("super-secret"));
        assert!(!encoded.contains("hunter2"));
        assert!(!encoded.contains("channel-key"));
    }

    #[test]
    fn rail_accent_colors_meet_wcag_contrast_for_all_themes() {
        let themes = [
            ThemeId::ModernDark,
            ThemeId::CleanLight,
            ThemeId::SoftSlate,
            ThemeId::HighContrast,
        ];
        for theme in themes {
            let min_ratio = irc_format::min_contrast_for_theme(theme);
            for name in ["Libera.Chat", "OFTC", "Rizon", "DALnet", "znc"] {
                let (bg, fg) = rail_accent_colors(name, theme);
                let parse = |hex: &str| {
                    let byte = |range: std::ops::Range<usize>| {
                        u8::from_str_radix(&hex[range], 16).expect("valid hex byte")
                    };
                    Rgb::new(byte(1..3), byte(3..5), byte(5..7))
                };
                let ratio = irc_format::contrast_ratio(parse(&bg), parse(&fg));
                assert!(
                    ratio >= min_ratio,
                    "{name} in {theme:?}: contrast {ratio:.2} below {min_ratio}"
                );
            }
        }
    }

    #[test]
    fn startup_snapshot_emits_disconnected_state_per_server() {
        let mut config = AppConfig::default();
        let mut server = ServerConfig::with_defaults("net");
        server.host = "irc.example.org".to_owned();
        server.nick = "alice".to_owned();
        config.servers.push(server);
        let profiles = build_startup_profiles(&config);
        let loaded = StartupConfig {
            config: config.clone(),
            warnings: Vec::new(),
            keyring_warnings: Vec::new(),
            parse_error: None,
            io_error: None,
        };
        let batch = build_startup_batch(
            &config,
            &profiles,
            &loaded,
            &UiState::default(),
            &SettingsMeta::default(),
        );
        let has_state = batch.events.iter().any(|event| {
            matches!(
                event,
                CoreEvent::ServerStateChanged {
                    server_id: ServerId(1),
                    state: ConnectionState::Disconnected { .. }
                }
            )
        });
        assert!(has_state);
        let has_empty_list = batch.events.iter().any(|event| {
            matches!(
                event,
                CoreEvent::ChannelListUpdated { server_id: ServerId(1), channels }
                    if channels == &Vec::<ChannelSummary>::new()
            )
        });
        assert!(has_empty_list);
    }

    #[test]
    fn reload_snapshot_restores_profiles_without_clearing_live_state() {
        let mut config = AppConfig::default();
        let mut server = ServerConfig::with_defaults("libera");
        server.name = "Libera.Chat".to_owned();
        server.host = "irc.libera.chat".to_owned();
        server.nick = "alice".to_owned();
        config.servers.push(server);
        let profiles = build_startup_profiles(&config);
        let batch = build_reload_batch(
            &config,
            &profiles,
            &UiState::default(),
            &SettingsMeta::default(),
        );

        let encoded = encode_event_batch_chunked(&batch).join("\n");
        assert!(encoded.contains("\"type\":\"ui_config_snapshot\""));
        assert!(encoded.contains("\"profile_id\":\"libera\""));
        assert!(encoded.contains("\"type\":\"ui_state_snapshot\""));
        assert!(encoded.contains("\"type\":\"settings_snapshot\""));
        assert!(
            !batch
                .events
                .iter()
                .any(|event| matches!(event, CoreEvent::ServerStateChanged { .. }))
        );
        assert!(
            !batch
                .events
                .iter()
                .any(|event| matches!(event, CoreEvent::ChannelListUpdated { .. }))
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("zirc-desktop-{tag}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn store_log_sink_honors_global_and_per_network_filtering() {
        use irc_store::{HistoryConfig, HistoryOverride};

        let dir = temp_dir("logsink");
        let mut history = HistoryConfig {
            logging: true,
            ..HistoryConfig::default()
        };
        history.per_network.insert(
            "quiet".to_owned(),
            HistoryOverride {
                logging: Some(false),
                retention_days: None,
            },
        );
        history.per_network.insert(
            "loud".to_owned(),
            HistoryOverride {
                logging: Some(true),
                retention_days: None,
            },
        );
        let writer = LogWriter::spawn(dir.clone(), 16, DEFAULT_MAX_LOG_BYTES)
            .expect("log writer should spawn");
        let sink = StoreLogSink::new(history.clone(), writer);
        assert!(sink.is_enabled("libera", "#rust"));
        assert!(!sink.is_enabled("quiet", "#rust"));
        assert!(sink.is_enabled("loud", "#rust"));

        sink.log(&EngineLogRecord {
            network: "libera".to_owned(),
            target: "#rust".to_owned(),
            timestamp_secs: 1_709_164_800,
            line: "2024-02-29T00:00:00Z <alice> hello".to_owned(),
        });
        sink.shutdown();

        let log_file = dir.join("libera").join("#rust").join("2024-02-29.log");
        let content = std::fs::read_to_string(&log_file).expect("log file should exist");
        assert!(content.contains("<alice> hello"));

        // Global logging disabled with a per-network enable override still logs.
        let dir2 = temp_dir("logsink-override");
        let mut disabled = HistoryConfig {
            logging: false,
            ..HistoryConfig::default()
        };
        disabled.per_network.insert(
            "libera".to_owned(),
            HistoryOverride {
                logging: Some(true),
                retention_days: None,
            },
        );
        let writer =
            LogWriter::spawn(dir2.clone(), 16, DEFAULT_MAX_LOG_BYTES).expect("spawn writer");
        let sink = StoreLogSink::new(disabled, writer);
        assert!(sink.is_enabled("libera", "#rust"));
        assert!(!sink.is_enabled("other", "#rust"));
        sink.log(&EngineLogRecord {
            network: "libera".to_owned(),
            target: "#rust".to_owned(),
            timestamp_secs: 1_709_164_800,
            line: "2024-02-29T00:00:00Z <alice> override".to_owned(),
        });
        sink.shutdown();
        assert!(
            dir2.join("libera")
                .join("#rust")
                .join("2024-02-29.log")
                .exists()
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn playback_cursor_is_persisted_independently_of_chat_logging() {
        let root = temp_dir("playback-cursor");
        let cursor_dir = root.join("playback-cursors");
        let sink = StoreLogSink::with_optional_writer(
            HistoryConfig::default(),
            None,
            PathBuf::new(),
            cursor_dir.clone(),
        );
        assert_eq!(sink.load_timestamp_ms("libera"), None);
        sink.store_timestamp_ms("libera", 1_766_313_600_123);

        let deadline = Instant::now() + Duration::from_secs(2);
        while sink.load_timestamp_ms("libera") != Some(1_766_313_600_123)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(sink.load_timestamp_ms("libera"), Some(1_766_313_600_123));
        assert_eq!(sink.load_timestamp_ms("../escape"), None);
        sink.shutdown();

        let reopened = StoreLogSink::with_optional_writer(
            HistoryConfig::default(),
            None,
            PathBuf::new(),
            cursor_dir,
        );
        assert_eq!(
            reopened.load_timestamp_ms("libera"),
            Some(1_766_313_600_123)
        );
        reopened.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ui_state_controller_debounces_flushes_and_sanitizes_drafts() {
        let dir = temp_dir("uistate");
        let path = dir.join("ui-state.conf");
        let mut controller = UiStateController::new(path.clone(), UiState::default());
        let start = Instant::now();
        let patch = UiStatePatch {
            sidebar_width: Some(270),
            context_width: Some(290),
            sidebar_collapsed: Some(false),
            context_collapsed: Some(true),
            collapsed_sections: Some(vec!["dms".to_owned()]),
            rail_order: Some(vec!["libera".to_owned()]),
            last_channel: Some(Some((ServerId(1), irc_core::ChannelId(42)))),
            emoji_recent: None,
            emoji_favorites: None,
        };
        controller.apply_patch(&patch, start);
        assert!(controller.dirty);
        assert!(!controller.is_due(start));
        assert_eq!(controller.deadline(), Some(start + UI_STATE_DEBOUNCE));

        controller.apply_draft("1:42", "hello draft", start);
        controller.apply_draft("1:43", "/raw PASS secret", start);
        controller.apply_draft("1:44", "to be cleared", start);
        controller.apply_draft("1:44", "", start);
        controller.apply_draft("bad", "ignored", start);

        assert!(controller.is_due(start + UI_STATE_DEBOUNCE));
        controller.flush().expect("flush should write state");
        assert!(!controller.dirty);
        assert!(path.exists());

        let loaded = irc_store::load_ui_state(&path);
        assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
        let state = loaded.state;
        assert_eq!(state.sidebar_width, Some(270));
        assert_eq!(state.context_width, Some(290));
        assert_eq!(state.sidebar_collapsed, Some(false));
        assert_eq!(state.context_collapsed, Some(true));
        assert_eq!(state.collapsed_sections, vec!["dms".to_owned()]);
        assert_eq!(state.rail_order, vec!["libera".to_owned()]);
        assert_eq!(state.last_channel, Some((1, 42)));
        assert_eq!(
            state.drafts.get("1:42").map(String::as_str),
            Some("hello draft")
        );
        assert!(!state.drafts.contains_key("1:43"));
        assert!(!state.drafts.contains_key("1:44"));
        assert!(!state.drafts.contains_key("bad"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_export_sink_writes_atomically_and_rejects_unsafe_names() {
        let dir = temp_dir("export");
        let sink = FileExportSink {
            exports_dir: dir.join("exports"),
        };
        let path = sink
            .export(ExportFormat::Markdown, "libera", "#rust", "# #rust\n\nhi\n")
            .expect("export should succeed");
        let content = std::fs::read_to_string(&path).expect("export file should exist");
        assert_eq!(content, "# #rust\n\nhi\n");
        let file_name = std::path::Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .expect("file name");
        assert!(file_name.starts_with("libera-#rust-"));
        assert!(file_name.ends_with(".md"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(
            sink.export(ExportFormat::Txt, "../evil", "#rust", "x")
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn monitor(x: f64, y: f64, width: f64, height: f64) -> MonitorBounds {
        MonitorBounds {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn window_minimum_size_is_800x600() {
        assert_eq!(WINDOW_MIN_WIDTH, 800.0);
        assert_eq!(WINDOW_MIN_HEIGHT, 600.0);
    }

    #[test]
    fn window_placement_defaults_and_clamps_sizes() {
        let defaults = clamp_window_placement(0, 0, None, None, &[], None);
        assert_eq!(
            defaults,
            WindowPlacement {
                width: 1200.0,
                height: 800.0,
                position: None,
            }
        );

        let full_hd = [monitor(0.0, 0.0, 1920.0, 1080.0)];
        let minimum = clamp_window_placement(320, 240, Some(10), Some(10), &full_hd, Some(0));
        assert_eq!((minimum.width, minimum.height), (800.0, 600.0));
        assert_eq!(minimum.position, Some((10.0, 10.0)));

        let huge = [monitor(0.0, 0.0, 8000.0, 8000.0)];
        let maximum = clamp_window_placement(9000, 9000, None, None, &huge, Some(0));
        assert_eq!((maximum.width, maximum.height), (4096.0, 4096.0));
    }

    #[test]
    fn window_placement_keeps_valid_position_and_clamps_offscreen() {
        let monitors = [monitor(0.0, 0.0, 1920.0, 1080.0)];
        let inside = clamp_window_placement(1200, 800, Some(100), Some(50), &monitors, Some(0));
        assert_eq!(inside.position, Some((100.0, 50.0)));

        let offscreen =
            clamp_window_placement(1200, 800, Some(5000), Some(5000), &monitors, Some(0));
        assert_eq!(offscreen.position, Some((720.0, 280.0)));

        let negative =
            clamp_window_placement(1200, 800, Some(-800), Some(-400), &monitors, Some(0));
        assert_eq!(negative.position, Some((0.0, 0.0)));
    }

    #[test]
    fn window_placement_handles_multi_monitor_and_left_monitor() {
        let monitors = [
            monitor(0.0, 0.0, 1920.0, 1080.0),
            monitor(1920.0, 0.0, 1920.0, 1080.0),
        ];
        let second = clamp_window_placement(1200, 800, Some(2000), Some(100), &monitors, Some(0));
        assert_eq!(second.position, Some((2000.0, 100.0)));

        let far_right =
            clamp_window_placement(1200, 800, Some(5000), Some(100), &monitors, Some(0));
        assert_eq!(far_right.position, Some((2640.0, 100.0)));

        let left_monitors = [
            monitor(0.0, 0.0, 1920.0, 1080.0),
            monitor(-1920.0, 0.0, 1920.0, 1080.0),
        ];
        let left =
            clamp_window_placement(1200, 800, Some(-2500), Some(100), &left_monitors, Some(0));
        assert_eq!(left.position, Some((-1920.0, 100.0)));
    }

    #[test]
    fn window_placement_shrinks_to_small_monitor_and_drops_unknown_position() {
        let small = [monitor(0.0, 0.0, 800.0, 600.0)];
        let fitted = clamp_window_placement(1400, 900, None, None, &small, Some(0));
        assert_eq!(
            fitted,
            WindowPlacement {
                width: 800.0,
                height: 600.0,
                position: None,
            }
        );

        let no_monitors = clamp_window_placement(1200, 800, Some(-4000), Some(-4000), &[], None);
        assert_eq!(no_monitors.position, None);
        assert_eq!((no_monitors.width, no_monitors.height), (1200.0, 800.0));

        let partial = clamp_window_placement(1200, 800, Some(100), None, &small, Some(0));
        assert_eq!(partial.position, None);
    }

    #[test]
    fn monitor_bounds_convert_physical_to_logical() {
        let area =
            MonitorBounds::from_physical(100, 50, 3840, 2160, 2.0).expect("valid monitor bounds");
        assert_eq!(area, monitor(50.0, 25.0, 1920.0, 1080.0));
        let fallback_scale = MonitorBounds::from_physical(0, 0, 1920, 1080, 0.0)
            .expect("fallback scale should not reject monitor");
        assert_eq!(fallback_scale, monitor(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(MonitorBounds::from_physical(0, 0, 0, 1080, 1.0), None);
    }
}
