//! System tray icon, menu, and unread badge built from the `dioxus-desktop`
//! re-exports (`trayicon` and `muda`).
//!
//! The tray is constructed directly with `TrayIconBuilder` because
//! `dioxus_desktop::trayicon::init_tray_icon` requires a Dioxus component
//! context (`provide_context`), which the tao/wry host does not provide.
//! Every failure is reported to the caller so the window can keep running
//! without a tray icon on desktops lacking an appindicator/status notifier.

use std::collections::HashMap;

use dioxus_desktop::muda::MenuId;
use dioxus_desktop::trayicon::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use dioxus_desktop::trayicon::{Icon, TrayIcon, TrayIconBuilder};
use irc_core::{Event as CoreEvent, EventBatch, ServerId};

/// Menu item identifier for the show/hide window action.
pub const MENU_ID_TOGGLE: &str = "zirc.tray.toggle";
/// Menu item identifier for the do-not-disturb toggle.
pub const MENU_ID_DND: &str = "zirc.tray.dnd";
/// Menu item identifier for the graceful quit action.
pub const MENU_ID_QUIT: &str = "zirc.tray.quit";

/// Raster size of the generated tray icon (width and height, pixels).
pub const TRAY_ICON_SIZE: u32 = 32;

const BACKGROUND: [u8; 4] = [0x2f, 0x6f, 0xeb, 0xff];
const FOREGROUND: [u8; 4] = [0xff, 0xff, 0xff, 0xff];
const BADGE_RING: [u8; 4] = [0xff, 0xff, 0xff, 0xff];
const BADGE_FILL: [u8; 4] = [0xe5, 0x48, 0x4d, 0xff];
const GLYPH_ROWS: [u8; 7] = [
    0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
];
const GLYPH_SCALE: i32 = 3;

/// Action triggered by a tray context-menu item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Toggle window visibility.
    ToggleWindow,
    /// Toggle do-not-disturb mode.
    ToggleDnd,
    /// Quit the application gracefully.
    Quit,
}

/// Action to take when the main window receives `CloseRequested`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Hide the window and keep the application running in the tray.
    HideToTray,
    /// Shut down the engine and exit.
    Quit,
}

/// Localized tray menu labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayLabels {
    /// Show/hide window label.
    pub toggle: &'static str,
    /// Do-not-disturb toggle label.
    pub dnd: &'static str,
    /// Quit label.
    pub quit: &'static str,
}

/// Resolves menu labels for the configured UI language (Polish default, English fallback).
#[must_use]
pub fn tray_labels(language: &str) -> TrayLabels {
    if language.trim().eq_ignore_ascii_case("en") {
        TrayLabels {
            toggle: "Show/Hide window",
            dnd: "Do not disturb",
            quit: "Quit",
        }
    } else {
        TrayLabels {
            toggle: "Pokaż/Ukryj okno",
            dnd: "Nie przeszkadzać",
            quit: "Wyjście",
        }
    }
}

/// Maps a tray menu identifier to its action. Unknown identifiers are ignored.
#[must_use]
pub fn tray_action(id: &MenuId) -> Option<TrayAction> {
    let raw = id.as_ref();
    if raw == MENU_ID_TOGGLE {
        Some(TrayAction::ToggleWindow)
    } else if raw == MENU_ID_DND {
        Some(TrayAction::ToggleDnd)
    } else if raw == MENU_ID_QUIT {
        Some(TrayAction::Quit)
    } else {
        None
    }
}

/// Decides the close behaviour from `general.close_to_tray` and tray availability.
#[must_use]
pub const fn close_action(close_to_tray: bool) -> CloseAction {
    if close_to_tray {
        CloseAction::HideToTray
    } else {
        CloseAction::Quit
    }
}

/// Tooltip/label text for the tray icon in Polish (default UI language).
#[must_use]
pub fn tray_tooltip(unread: u32) -> String {
    tray_tooltip_for("pl", unread)
}

/// Tooltip/label text for the tray icon for the given UI language.
#[must_use]
pub fn tray_tooltip_for(language: &str, unread: u32) -> String {
    if unread == 0 {
        return "zirc".to_owned();
    }
    if language.trim().eq_ignore_ascii_case("en") {
        if unread == 1 {
            "zirc (1 unread)".to_owned()
        } else {
            format!("zirc ({unread} unread)")
        }
    } else {
        format!("zirc ({unread} nieprzeczytanych)")
    }
}

/// Updates per-server unread totals from `ChannelListUpdated` events and returns
/// the new global total when any server changed.
///
/// `ChannelListUpdated` carries the full channel list for one server, so the
/// total is aggregated across the latest snapshot of every known server.
pub fn update_unread_totals(
    totals: &mut HashMap<ServerId, u32>,
    batch: &EventBatch,
) -> Option<u32> {
    let mut changed = false;
    for event in &batch.events {
        if let CoreEvent::ChannelListUpdated {
            server_id,
            channels,
        } = event
        {
            let server_total = channels.iter().fold(0_u32, |acc, channel| {
                acc.saturating_add(channel.unread_count.max(channel.mention_count))
            });
            if totals.get(server_id).copied() != Some(server_total) {
                totals.insert(*server_id, server_total);
                changed = true;
            }
        }
    }
    if !changed {
        return None;
    }
    let total = totals
        .values()
        .copied()
        .fold(0_u32, |acc, value| acc.saturating_add(value));
    Some(total)
}

/// Generates a deterministic 32×32 RGBA tray icon with a white "z" monogram.
///
/// When `unread > 0` a red notification dot with a white ring is painted in
/// the top-right corner (Linux tray-icon has no native badge support, so the
/// icon plus tooltip/title communicate the unread state).
#[must_use]
pub fn tray_icon_rgba(unread: u32) -> Vec<u8> {
    let size = i32::try_from(TRAY_ICON_SIZE).unwrap_or(32);
    let glyph_w = 5 * GLYPH_SCALE;
    let glyph_h = 7 * GLYPH_SCALE;
    let glyph_x0 = (size - glyph_w) / 2;
    let glyph_y0 = (size - glyph_h) / 2;
    let mut pixels = vec![0_u8; (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize];

    for y in 0..size {
        for x in 0..size {
            let mut color = [0_u8; 4];
            if rounded_rect_contains(x, y, size, 1, 6) {
                color = BACKGROUND;
                let gx = x - glyph_x0;
                let gy = y - glyph_y0;
                if gx >= 0 && gy >= 0 {
                    let col = gx / GLYPH_SCALE;
                    let row = gy / GLYPH_SCALE;
                    if col < 5 && row < 7 {
                        let mask = GLYPH_ROWS[usize::try_from(row).unwrap_or(0)];
                        if (mask >> (4 - col)) & 1 == 1 {
                            color = FOREGROUND;
                        }
                    }
                }
            }
            if unread > 0 {
                // Doubled pixel coordinates keep the circle test exact integer math.
                let dx = (2 * x + 1) - 50;
                let dy = (2 * y + 1) - 15;
                let dist_sq = dx * dx + dy * dy;
                if dist_sq <= 144 {
                    color = BADGE_RING;
                }
                if dist_sq <= 81 {
                    color = BADGE_FILL;
                }
            }
            let offset = usize::try_from((y * size + x) * 4).unwrap_or(0);
            if let Some(slot) = pixels.get_mut(offset..offset + 4) {
                slot.copy_from_slice(&color);
            }
        }
    }
    pixels
}

fn rounded_rect_contains(x: i32, y: i32, size: i32, margin: i32, radius: i32) -> bool {
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let min = margin as f32;
    let max = (size - margin) as f32;
    if px < min || py < min || px > max || py > max {
        return false;
    }
    let radius = radius as f32;
    let cx = px.clamp(min + radius, max - radius);
    let cy = py.clamp(min + radius, max - radius);
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= radius * radius
}

/// Owns the live tray icon and its interactive menu items.
pub struct Tray {
    tray_icon: TrayIcon,
    dnd_item: CheckMenuItem,
    language: String,
}

impl std::fmt::Debug for Tray {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Tray")
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

impl Tray {
    /// Builds the tray icon and menu. Returns a human-readable error when the
    /// platform tray backend is unavailable or icon creation fails.
    ///
    /// # Errors
    ///
    /// Returns an error string when the icon raster is rejected, the menu
    /// cannot be assembled, or the tray icon backend cannot be initialized.
    pub fn build(language: &str, dnd: bool, unread: u32) -> Result<Self, String> {
        let labels = tray_labels(language);
        let menu = Menu::new();
        let toggle_item = MenuItem::with_id(MENU_ID_TOGGLE, labels.toggle, true, None);
        let dnd_item = CheckMenuItem::with_id(MENU_ID_DND, labels.dnd, true, dnd, None);
        let separator = PredefinedMenuItem::separator();
        let quit_item = MenuItem::with_id(MENU_ID_QUIT, labels.quit, true, None);
        menu.append_items(&[&toggle_item, &dnd_item, &separator, &quit_item])
            .map_err(|err| err.to_string())?;

        let icon = tray_icon_for(unread)?;
        let tooltip = tray_tooltip_for(language, unread);
        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_tooltip(tooltip.as_str())
            .with_title(tooltip.as_str())
            .with_menu_on_left_click(false)
            .build()
            .map_err(|err| err.to_string())?;

        Ok(Self {
            tray_icon,
            dnd_item,
            language: language.to_owned(),
        })
    }

    /// Updates the tooltip/title and badge icon for the new unread total.
    pub fn set_unread(&self, unread: u32) {
        let tooltip = tray_tooltip_for(&self.language, unread);
        let _ = self.tray_icon.set_tooltip(Some(tooltip.as_str()));
        self.tray_icon.set_title(Some(tooltip.as_str()));
        if let Ok(icon) = tray_icon_for(unread) {
            let _ = self.tray_icon.set_icon(Some(icon));
        }
    }

    /// Syncs the menu check state for do-not-disturb mode.
    pub fn set_dnd(&self, active: bool) {
        self.dnd_item.set_checked(active);
    }
}

fn tray_icon_for(unread: u32) -> Result<Icon, String> {
    Icon::from_rgba(tray_icon_rgba(unread), TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use irc_core::{ChannelId, ChannelSummary};

    fn channel(id: u64, unread: u32, mention: u32) -> ChannelSummary {
        ChannelSummary {
            id: ChannelId(id),
            name: format!("#chan{id}"),
            is_direct: false,
            is_favorite: false,
            unread_count: unread,
            mention_count: mention,
            modes: String::new(),
            member_count: 0,
        }
    }

    fn list_event(server: u32, channels: Vec<ChannelSummary>) -> CoreEvent {
        CoreEvent::ChannelListUpdated {
            server_id: ServerId(server),
            channels,
        }
    }

    #[test]
    fn tray_icon_rgba_is_deterministic_and_non_empty() {
        let first = tray_icon_rgba(0);
        let second = tray_icon_rgba(0);
        assert_eq!(first, second);
        assert_eq!(first.len(), (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize);
        assert!(first.chunks_exact(4).any(|pixel| pixel[3] > 0));
        // Corner pixel is transparent (rounded rect), center is opaque.
        assert_eq!(&first[0..4], &[0, 0, 0, 0]);
        let center = ((16 * TRAY_ICON_SIZE + 16) * 4) as usize;
        assert_eq!(first[center + 3], 0xff);
        // Background and monogram colors both appear.
        assert!(first.chunks_exact(4).any(|pixel| pixel == BACKGROUND));
        assert!(first.chunks_exact(4).any(|pixel| pixel == FOREGROUND));
    }

    #[test]
    fn tray_icon_badge_variant_differs_when_unread() {
        let clear = tray_icon_rgba(0);
        let unread = tray_icon_rgba(3);
        assert_eq!(clear.len(), unread.len());
        assert_ne!(clear, unread);
        assert!(unread.chunks_exact(4).any(|pixel| pixel == BADGE_FILL));
        assert_eq!(unread, tray_icon_rgba(3));
    }

    #[test]
    fn tooltip_formats_unread_count() {
        assert_eq!(tray_tooltip(0), "zirc");
        assert_eq!(tray_tooltip(1), "zirc (1 nieprzeczytanych)");
        assert_eq!(tray_tooltip(3), "zirc (3 nieprzeczytanych)");
        assert_eq!(tray_tooltip_for("en", 0), "zirc");
        assert_eq!(tray_tooltip_for("en", 3), "zirc (3 unread)");
    }

    #[test]
    fn unread_totals_aggregate_servers_and_suppress_unchanged_updates() {
        let mut totals = HashMap::new();
        let batch = EventBatch {
            events: vec![
                list_event(1, vec![channel(10, 2, 1), channel(11, 1, 0)]),
                list_event(2, vec![channel(20, 4, 0)]),
            ],
        };
        assert_eq!(update_unread_totals(&mut totals, &batch), Some(7));
        // Repeating the same snapshot does not emit another update.
        assert_eq!(update_unread_totals(&mut totals, &batch), None);
        // Partial update on one server keeps the other server's total.
        let update = EventBatch {
            events: vec![list_event(1, vec![channel(10, 0, 0)])],
        };
        assert_eq!(update_unread_totals(&mut totals, &update), Some(4));
        // Reading all channels brings the total back to zero and still notifies.
        let cleared = EventBatch {
            events: vec![list_event(2, vec![channel(20, 0, 0)])],
        };
        assert_eq!(update_unread_totals(&mut totals, &cleared), Some(0));
        // Non-channel events are ignored.
        let empty = EventBatch { events: vec![] };
        assert_eq!(update_unread_totals(&mut totals, &empty), None);
    }

    #[test]
    fn close_action_follows_close_to_tray_flag() {
        assert_eq!(close_action(true), CloseAction::HideToTray);
        assert_eq!(close_action(false), CloseAction::Quit);
    }

    #[test]
    fn tray_menu_actions_map_known_ids() {
        assert_eq!(
            tray_action(&MenuId::new(MENU_ID_TOGGLE)),
            Some(TrayAction::ToggleWindow)
        );
        assert_eq!(
            tray_action(&MenuId::new(MENU_ID_DND)),
            Some(TrayAction::ToggleDnd)
        );
        assert_eq!(
            tray_action(&MenuId::new(MENU_ID_QUIT)),
            Some(TrayAction::Quit)
        );
        assert_eq!(tray_action(&MenuId::new("zirc.tray.unknown")), None);
    }

    #[test]
    fn labels_follow_language_with_polish_default() {
        assert_eq!(tray_labels("pl").toggle, "Pokaż/Ukryj okno");
        assert_eq!(tray_labels("").dnd, "Nie przeszkadzać");
        assert_eq!(tray_labels("en").quit, "Quit");
        assert_eq!(tray_labels("EN").toggle, "Show/Hide window");
    }
}
