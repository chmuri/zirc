//! IRCv3 CAP 302 capability negotiation state machine.

use std::collections::{BTreeMap, BTreeSet};

/// Default maximum payload bytes for a single `CAP REQ :...` line.
pub const DEFAULT_REQ_PAYLOAD_LIMIT: usize = 400;

/// Supported IRCv3 capabilities requested by `zirc`.
pub const SUPPORTED_CAPS: &[&str] = &[
    "cap-notify",
    "sasl",
    "message-tags",
    "msgid",
    "server-time",
    "echo-message",
    "labeled-response",
    "batch",
    "chathistory",
    "draft/chathistory",
    "account-tag",
    "account-notify",
    "away-notify",
    "extended-join",
    "setname",
    "standard-replies",
    "draft/reply",
    "draft/react",
    "typing",
    "znc.in/self-message",
    "znc.in/playback",
];

/// Current phase of CAP 302 negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapState {
    /// Negotiation has not started.
    Idle,
    /// Sent `CAP LS 302`; waiting for all `LS` lines.
    Listing,
    /// Sent one or more `CAP REQ` lines; waiting for `ACK`/`NAK`.
    Requesting,
    /// `CAP END` has been sent or negotiation is complete.
    Ready,
    /// Server does not support CAP (e.g., returned `421 ERR_UNKNOWNCOMMAND`).
    Unsupported,
}

/// Result of processing a single CAP-related server line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapAction {
    /// No immediate outbound command is required.
    None,
    /// Send these outbound IRC lines (e.g., `CAP REQ :...` or `CAP END`).
    Send(Vec<String>),
    /// Negotiation finished and registration can proceed.
    Finished,
    /// Server does not support CAP; proceed without IRCv3 extensions.
    Unsupported,
}

/// Stateful IRCv3 CAP 302 negotiator.
#[derive(Debug, Clone)]
pub struct CapNegotiator {
    state: CapState,
    req_payload_limit: usize,
    /// Capabilities advertised by the server mapped to optional value strings.
    available: BTreeMap<String, Option<String>>,
    /// Capabilities successfully enabled via `ACK`.
    enabled: BTreeSet<String>,
    /// Number of in-flight `CAP REQ` batches awaiting `ACK`/`NAK`.
    pending_reqs: usize,
    /// Whether `CAP END` has already been emitted.
    ended: bool,
}

impl Default for CapNegotiator {
    fn default() -> Self {
        Self::new(DEFAULT_REQ_PAYLOAD_LIMIT)
    }
}

impl CapNegotiator {
    /// Creates a new negotiator with the given `CAP REQ` payload byte limit.
    #[must_use]
    pub fn new(req_payload_limit: usize) -> Self {
        Self {
            state: CapState::Idle,
            req_payload_limit: req_payload_limit.max(64),
            available: BTreeMap::new(),
            enabled: BTreeSet::new(),
            pending_reqs: 0,
            ended: false,
        }
    }

    /// Starts CAP 302 negotiation and returns the initial `CAP LS 302` command.
    pub fn start(&mut self) -> String {
        self.state = CapState::Listing;
        self.available.clear();
        self.enabled.clear();
        self.pending_reqs = 0;
        self.ended = false;
        "CAP LS 302".to_string()
    }

    /// Current negotiation state.
    #[must_use]
    pub fn state(&self) -> CapState {
        self.state
    }

    /// Capabilities currently advertised by the server.
    #[must_use]
    pub fn available(&self) -> &BTreeMap<String, Option<String>> {
        &self.available
    }

    /// Capabilities currently enabled for this session.
    #[must_use]
    pub fn enabled(&self) -> &BTreeSet<String> {
        &self.enabled
    }

    /// Returns `true` if a given capability is currently enabled.
    #[must_use]
    pub fn is_enabled(&self, cap: &str) -> bool {
        self.enabled.contains(cap)
    }

    /// Handles `421 ERR_UNKNOWNCOMMAND` for `CAP` on servers without IRCv3 support.
    pub fn handle_unknown_command(&mut self, failed_command: &str) -> CapAction {
        if failed_command.eq_ignore_ascii_case("CAP") && self.state != CapState::Ready {
            self.state = CapState::Unsupported;
            self.ended = true;
            return CapAction::Unsupported;
        }
        CapAction::None
    }

    /// Processes a `CAP` subcommand (`LS`, `ACK`, `NAK`, `NEW`, `DEL`).
    ///
    /// `is_multiline` should be `true` when the `*` continuation marker is present
    /// (e.g., `CAP * LS * :...`).
    pub fn handle_cap(
        &mut self,
        subcommand: &str,
        is_multiline: bool,
        caps_list: &str,
    ) -> CapAction {
        match subcommand.to_ascii_uppercase().as_str() {
            "LS" => self.handle_ls(is_multiline, caps_list),
            "ACK" => self.handle_ack(caps_list),
            "NAK" => self.handle_nak(),
            "NEW" => self.handle_new(caps_list),
            "DEL" => self.handle_del(caps_list),
            _ => CapAction::None,
        }
    }

    /// Explicitly finishes negotiation (for example, after SASL completes).
    pub fn finish(&mut self) -> CapAction {
        if self.ended {
            return CapAction::None;
        }
        self.ended = true;
        self.state = CapState::Ready;
        CapAction::Send(vec!["CAP END".to_string()])
    }

    fn handle_ls(&mut self, is_multiline: bool, caps_list: &str) -> CapAction {
        self.insert_caps(caps_list);
        if is_multiline {
            self.state = CapState::Listing;
            return CapAction::None;
        }

        let to_request = self.supported_from_available();
        if to_request.is_empty() {
            self.state = CapState::Ready;
            self.ended = true;
            return CapAction::Send(vec!["CAP END".to_string()]);
        }

        let frames = self.split_req_frames(&to_request);
        self.pending_reqs = frames.len();
        self.state = CapState::Requesting;
        CapAction::Send(frames)
    }

    fn handle_ack(&mut self, caps_list: &str) -> CapAction {
        for token in caps_list.split_whitespace() {
            if let Some(removed) = token.strip_prefix('-') {
                self.enabled.remove(&removed.to_ascii_lowercase());
            } else {
                self.enabled.insert(token.to_ascii_lowercase());
            }
        }
        self.complete_one_req()
    }

    fn handle_nak(&mut self) -> CapAction {
        self.complete_one_req()
    }

    fn handle_new(&mut self, caps_list: &str) -> CapAction {
        let newly_added = self.insert_caps(caps_list);
        let to_request: Vec<String> = newly_added
            .into_iter()
            .filter(|cap| is_supported_cap(cap) && !self.enabled.contains(cap))
            .collect();
        if to_request.is_empty() {
            return CapAction::None;
        }
        let frames = self.split_req_frames(&to_request);
        self.pending_reqs += frames.len();
        CapAction::Send(frames)
    }

    fn handle_del(&mut self, caps_list: &str) -> CapAction {
        for token in caps_list.split_whitespace() {
            let name = parse_cap_name(token).0.to_ascii_lowercase();
            self.available.remove(&name);
            self.enabled.remove(&name);
        }
        CapAction::None
    }

    fn complete_one_req(&mut self) -> CapAction {
        if self.pending_reqs > 0 {
            self.pending_reqs -= 1;
        }
        if self.state == CapState::Requesting && self.pending_reqs == 0 {
            self.state = CapState::Ready;
            return CapAction::Finished;
        }
        CapAction::None
    }

    fn insert_caps(&mut self, caps_list: &str) -> Vec<String> {
        let mut inserted = Vec::new();
        for token in caps_list.split_whitespace() {
            let (raw_name, value) = parse_cap_name(token);
            let name = raw_name.to_ascii_lowercase();
            self.available
                .insert(name.clone(), value.map(ToOwned::to_owned));
            inserted.push(name);
        }
        inserted
    }

    fn supported_from_available(&self) -> Vec<String> {
        SUPPORTED_CAPS
            .iter()
            .filter(|cap| self.available.contains_key(**cap))
            .map(|cap| (*cap).to_string())
            .collect()
    }

    fn split_req_frames(&self, caps: &[String]) -> Vec<String> {
        let mut frames = Vec::new();
        let mut current = String::new();

        for cap in caps {
            let needed = if current.is_empty() {
                cap.len()
            } else {
                cap.len() + 1
            };
            if !current.is_empty() && current.len() + needed > self.req_payload_limit {
                frames.push(format!("CAP REQ :{current}"));
                current.clear();
            }
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(cap);
        }

        if !current.is_empty() {
            frames.push(format!("CAP REQ :{current}"));
        }
        frames
    }
}

fn parse_cap_name(token: &str) -> (&str, Option<&str>) {
    match token.split_once('=') {
        Some((name, val)) => (name, Some(val)),
        None => (token, None),
    }
}

fn is_supported_cap(name: &str) -> bool {
    SUPPORTED_CAPS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_cap_ls_302_collects_and_requests_supported() {
        let mut cap = CapNegotiator::default();
        assert_eq!(cap.start(), "CAP LS 302");
        assert_eq!(cap.state(), CapState::Listing);

        let a1 = cap.handle_cap("LS", true, "cap-notify sasl=PLAIN,EXTERNAL unknown-cap");
        assert_eq!(a1, CapAction::None);

        let a2 = cap.handle_cap("LS", false, "server-time message-tags batch");
        match a2 {
            CapAction::Send(lines) => {
                assert_eq!(lines.len(), 1);
                assert!(lines[0].starts_with("CAP REQ :"));
                assert!(lines[0].contains("cap-notify"));
                assert!(lines[0].contains("sasl"));
                assert!(lines[0].contains("server-time"));
                assert!(!lines[0].contains("unknown-cap"));
            }
            other => panic!("expected Send, got {other:?}"),
        }
        assert_eq!(cap.state(), CapState::Requesting);
        assert_eq!(
            cap.available().get("sasl"),
            Some(&Some("PLAIN,EXTERNAL".to_string()))
        );

        let ack = cap.handle_cap(
            "ACK",
            false,
            "cap-notify sasl server-time message-tags batch",
        );
        assert_eq!(ack, CapAction::Finished);
        assert_eq!(cap.state(), CapState::Ready);
        assert!(cap.is_enabled("sasl"));
    }

    #[test]
    fn splits_large_cap_req_frames() {
        let mut cap = CapNegotiator::new(64);
        cap.start();
        let all = SUPPORTED_CAPS.join(" ");
        let action = cap.handle_cap("LS", false, &all);
        match action {
            CapAction::Send(lines) => {
                assert!(lines.len() >= 3);
                for line in &lines {
                    let payload = line.strip_prefix("CAP REQ :").expect("prefix");
                    assert!(payload.len() <= 64);
                }
            }
            other => panic!("expected Send, got {other:?}"),
        }
    }

    #[test]
    fn server_without_cap_falls_back_on_421() {
        let mut cap = CapNegotiator::default();
        cap.start();
        assert_eq!(cap.handle_unknown_command("CAP"), CapAction::Unsupported);
        assert_eq!(cap.state(), CapState::Unsupported);
    }

    #[test]
    fn handles_cap_new_and_del() {
        let mut cap = CapNegotiator::default();
        cap.start();
        let _ = cap.handle_cap("LS", false, "cap-notify");
        let _ = cap.handle_cap("ACK", false, "cap-notify");
        assert!(cap.is_enabled("cap-notify"));

        let new_action = cap.handle_cap("NEW", false, "chathistory foo-bar");
        assert_eq!(
            new_action,
            CapAction::Send(vec!["CAP REQ :chathistory".to_string()])
        );
        let _ = cap.handle_cap("ACK", false, "chathistory");
        assert!(cap.is_enabled("chathistory"));

        let del_action = cap.handle_cap("DEL", false, "chathistory");
        assert_eq!(del_action, CapAction::None);
        assert!(!cap.is_enabled("chathistory"));
    }
}
