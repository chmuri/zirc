//! Dioxus Desktop window hosting the embedded `zirc://app/` frontend.
//!
//! The window uses the `tao` event loop and `wry` WebView re-exported by
//! `dioxus-desktop` 0.7.10. Assets are served exclusively by a custom URI
//! scheme handler (no local HTTP server), navigation is restricted to
//! `zirc://app/`, and JavaScript IPC is validated before reaching Rust.

use std::borrow::Cow;

use dioxus_desktop::tao::event::{Event, WindowEvent};
use dioxus_desktop::tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use dioxus_desktop::tao::window::WindowBuilder;
use dioxus_desktop::wry::http::{Request, Response, StatusCode};
use dioxus_desktop::wry::{WebContext, WebViewBuilder};
use irc_core::{Command, EventBatch};

use crate::assets::get_asset;
use crate::bridge::UiBridge;
use crate::json_codec::{encode_event_batch, validate_json_frame};
use crate::security::{is_internal_navigation_allowed, open_external_url};
use crate::{CSP_HEADER, UiError, WebViewHost};

/// Window title and default logical size.
const WINDOW_TITLE: &str = "zirc";
const WINDOW_WIDTH: f64 = 1200.0;
const WINDOW_HEIGHT: f64 = 800.0;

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

  document.addEventListener("DOMContentLoaded", function () {
    window.zircBridgeSend({ type: "Ready" });
  });
})();
"#;

/// Custom user events delivered to the tao loop from the IPC handler or bridge.
#[derive(Debug)]
enum UserEvent {
    /// Frontend finished loading and is ready to receive event batches.
    Ready,
    /// Serialized `EventBatch` JSON waiting to be evaluated in the WebView.
    Batch(String),
    /// UI requested a graceful application shutdown.
    Quit,
}

/// [`WebViewHost`] implementation that forwards batches to the tao event loop.
struct DesktopHost {
    proxy: EventLoopProxy<UserEvent>,
}

impl WebViewHost for DesktopHost {
    fn dispatch_events(&mut self, batch: &EventBatch) -> Result<(), UiError> {
        let encoded = encode_event_batch(batch);
        self.proxy
            .send_event(UserEvent::Batch(encoded))
            .map_err(|_| UiError::Platform("window event loop is closed".to_owned()))
    }

    fn poll_commands(&mut self) -> Vec<Command> {
        Vec::new()
    }
}

/// Launches the native window and blocks until it is closed.
///
/// # Errors
///
/// Returns [`UiError::Platform`] when the window, WebView, or event loop
/// cannot be initialized.
pub fn run() -> Result<(), UiError> {
    let mut builder = EventLoopBuilder::<UserEvent>::with_user_event();
    let event_loop = builder.build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(WINDOW_TITLE)
        .with_inner_size(dioxus_desktop::LogicalSize::new(
            WINDOW_WIDTH,
            WINDOW_HEIGHT,
        ))
        .build(&event_loop)
        .map_err(|err| UiError::Platform(err.to_string()))?;

    let mut web_context = WebContext::new(None);
    let ipc_proxy = proxy.clone();
    let webview_builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url("zirc://app/")
        .with_custom_protocol("zirc".to_owned(), |_id, request| {
            protocol_response(&request)
        })
        .with_ipc_handler(move |request: Request<String>| {
            handle_ipc(request.into_body(), &ipc_proxy);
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

    let mut bridge = UiBridge::new(DesktopHost {
        proxy: proxy.clone(),
    });

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
            | Event::UserEvent(UserEvent::Quit) => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Ready) => {
                if bridge.dispatch_batch(&EventBatch::default()).is_err() {
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::Batch(json)) => {
                let script = format!("window.zircReceiveBatch && window.zircReceiveBatch({json});");
                if webview.evaluate_script(&script).is_err() {
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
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
        Err(_) => text_response(StatusCode::NOT_FOUND, b"Not Found"),
    }
}

fn text_response(status: StatusCode, body: &'static [u8]) -> Response<Cow<'static, [u8]>> {
    let mut response = Response::new(Cow::Borrowed(body));
    *response.status_mut() = status;
    response
}

fn handle_ipc(frame: String, proxy: &EventLoopProxy<UserEvent>) {
    if validate_json_frame(&frame).is_err() {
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
        _ => {}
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
