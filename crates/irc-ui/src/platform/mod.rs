//! Platform-specific native window backends.
//!
//! Only desktop targets (Linux, Windows, macOS) compile the Dioxus Desktop
//! (tao + wry) window. Other targets fall back to the headless host.

pub mod desktop;
pub mod notify;
pub mod tray;
