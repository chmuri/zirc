//! Translates raw IRC error numerics and IRCv3 `FAIL` standard replies into
//! human-friendly [`Event::UserFriendlyNotice`] events with actionable suggestions.

use crate::{Event, NoticeSeverity, ServerId, SuggestedAction};

/// Translates an IRC error numeric or `standard-replies` `FAIL` command into
/// a user-friendly notice event.
///
/// Returns `None` if `code` is not mapped to a specialized human-friendly notice.
#[must_use]
pub fn translate_irc_error(
    server_id: Option<ServerId>,
    code: &str,
    params: &[&str],
) -> Option<Event> {
    match code {
        "433" => {
            let taken = params.first().copied().unwrap_or("your nickname");
            let alt = format!("{taken}_");
            Some(Event::UserFriendlyNotice {
                server_id,
                severity: NoticeSeverity::Warning,
                title: format!("Nickname '{taken}' is already in use"),
                body: "Another user on this network is currently using that nickname. Try switching to an alternative.".to_string(),
                action: Some(SuggestedAction::UseAlternateNick(alt)),
                notice_code: Some("nick_in_use".to_string()),
            })
        }
        "403" => {
            let channel = params.first().copied().unwrap_or("that channel");
            Some(Event::UserFriendlyNotice {
                server_id,
                severity: NoticeSeverity::Error,
                title: format!("Channel '{channel}' does not exist"),
                body: "Check the channel name spelling and prefix (for example #channel).".to_string(),
                action: None,
                notice_code: Some("channel_not_found".to_string()),
            })
        }
        "473" => {
            let channel = params.first().copied().unwrap_or("that channel");
            Some(Event::UserFriendlyNotice {
                server_id,
                severity: NoticeSeverity::Error,
                title: format!("Cannot join '{channel}' (invite only)"),
                body: "This channel requires an invitation from a channel operator before you can join.".to_string(),
                action: None,
                notice_code: Some("invite_only".to_string()),
            })
        }
        "474" => {
            let channel = params.first().copied().unwrap_or("that channel");
            Some(Event::UserFriendlyNotice {
                server_id,
                severity: NoticeSeverity::Error,
                title: format!("Cannot join '{channel}' (banned)"),
                body: "You are currently banned from this channel. Contact a channel operator if this is unexpected.".to_string(),
                action: None,
                notice_code: Some("banned_from_channel".to_string()),
            })
        }
        "904" => Some(Event::UserFriendlyNotice {
            server_id,
            severity: NoticeSeverity::Error,
            title: "SASL authentication failed".to_string(),
            body: "Your username or password was rejected by the server. Update your network credentials and reconnect.".to_string(),
            action: server_id.map(SuggestedAction::EditCredentials),
            notice_code: Some("sasl_failed".to_string()),
        }),
        "FAIL" => {
            let cmd = params.first().copied().unwrap_or("COMMAND");
            let err_code = params.get(1).copied().unwrap_or("ERROR");
            let description = params
                .last()
                .copied()
                .filter(|_| params.len() >= 3)
                .unwrap_or("The server reported a failure.");
            Some(Event::UserFriendlyNotice {
                server_id,
                severity: NoticeSeverity::Error,
                title: format!("{cmd} failed ({err_code})"),
                body: description.to_string(),
                action: None,
                notice_code: Some("server_fail".to_string()),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_433_to_alternate_nick_action() {
        let ev = translate_irc_error(Some(ServerId(1)), "433", &["alice"]);
        assert_eq!(
            ev,
            Some(Event::UserFriendlyNotice {
                server_id: Some(ServerId(1)),
                severity: NoticeSeverity::Warning,
                title: "Nickname 'alice' is already in use".to_string(),
                body: "Another user on this network is currently using that nickname. Try switching to an alternative.".to_string(),
                action: Some(SuggestedAction::UseAlternateNick("alice_".to_string())),
                notice_code: Some("nick_in_use".to_string()),
            })
        );
    }

    #[test]
    fn maps_904_to_edit_credentials_action() {
        let ev = translate_irc_error(Some(ServerId(2)), "904", &[]);
        match ev {
            Some(Event::UserFriendlyNotice {
                severity,
                action,
                title,
                notice_code,
                ..
            }) => {
                assert_eq!(severity, NoticeSeverity::Error);
                assert_eq!(action, Some(SuggestedAction::EditCredentials(ServerId(2))));
                assert_eq!(notice_code.as_deref(), Some("sasl_failed"));
                assert!(title.contains("SASL"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn maps_403_473_474_and_fail() {
        for (code, expected_notice_code) in [
            ("403", "channel_not_found"),
            ("473", "invite_only"),
            ("474", "banned_from_channel"),
        ] {
            match translate_irc_error(None, code, &["#chan"]) {
                Some(Event::UserFriendlyNotice { notice_code, .. }) => {
                    assert_eq!(notice_code.as_deref(), Some(expected_notice_code));
                }
                other => panic!("unexpected event for {code}: {other:?}"),
            }
        }
        let fail = translate_irc_error(
            Some(ServerId(1)),
            "FAIL",
            &["CHATHISTORY", "INVALID_PARAMS", "Invalid timestamp"],
        );
        match fail {
            Some(Event::UserFriendlyNotice {
                title,
                body,
                notice_code,
                ..
            }) => {
                assert_eq!(title, "CHATHISTORY failed (INVALID_PARAMS)");
                assert_eq!(body, "Invalid timestamp");
                assert_eq!(notice_code.as_deref(), Some("server_fail"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(translate_irc_error(None, "999", &[]).is_none());
    }
}
