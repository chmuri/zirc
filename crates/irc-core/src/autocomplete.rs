//! Composer autocomplete engine for `@nick`, `#channel`, `/command`, and `:emoji:`.

/// Kind of token currently being completed at the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    /// `@nick` mention completion.
    Nick,
    /// `#channel` completion.
    Channel,
    /// `/command` completion.
    Command,
    /// `:emoji:` shortcode completion.
    Emoji,
}

/// Active token extracted around the cursor position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveToken<'a> {
    /// Trigger kind.
    pub kind: CompletionKind,
    /// Byte offset where the token starts (including trigger character).
    pub start: usize,
    /// Byte offset where the token ends (typically the cursor).
    pub end: usize,
    /// Query text after the trigger character.
    pub prefix: &'a str,
}

/// Single autocomplete suggestion returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    /// Text to display in the popup list.
    pub label: String,
    /// Text to insert replacing `[start..end]`.
    pub insert_text: String,
    /// Optional short hint (e.g. emoji name or command description).
    pub detail: Option<String>,
}

/// Built-in compact emoji table mapping ASCII shortcodes to Unicode glyphs.
const EMOJI_TABLE: &[(&str, &str)] = &[
    ("smile", "😄"),
    ("grin", "😁"),
    ("joy", "😂"),
    ("wink", "😉"),
    ("heart", "❤️"),
    ("thumbsup", "👍"),
    ("thumbsdown", "👎"),
    ("ok_hand", "👌"),
    ("clap", "👏"),
    ("fire", "🔥"),
    ("rocket", "🚀"),
    ("tada", "🎉"),
    ("wave", "👋"),
    ("thinking", "🤔"),
    ("eyes", "👀"),
    ("check", "✅"),
    ("x", "❌"),
    ("warning", "⚠️"),
    ("star", "⭐"),
    ("sparkles", "✨"),
    ("bug", "🐛"),
    ("coffee", "☕"),
    ("crab", "🦀"),
    ("penguin", "🐧"),
    ("lock", "🔒"),
];

/// Built-in slash command list for `/command` completion.
const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/join", "Join a channel"),
    ("/part", "Leave current channel"),
    ("/nick", "Change nickname"),
    ("/me", "Send an action message"),
    ("/msg", "Send a private message"),
    ("/topic", "View or set channel topic"),
    ("/whois", "Query user information"),
    ("/away", "Set away status"),
    ("/quit", "Disconnect from server"),
    ("/clear", "Clear local scrollback"),
    ("/search", "Search channel history"),
    ("/help", "Show available commands"),
];

/// Detects the active autocomplete token immediately before `cursor_byte`.
///
/// If `cursor_byte` is out of bounds or not on a char boundary, returns `None`.
#[must_use]
pub fn detect_token(input: &str, cursor_byte: usize) -> Option<ActiveToken<'_>> {
    if cursor_byte > input.len() || !input.is_char_boundary(cursor_byte) {
        return None;
    }

    let before = &input[..cursor_byte];
    let token_start = before
        .rfind(char::is_whitespace)
        .map(|idx| idx + 1)
        .unwrap_or(0);
    let token = &before[token_start..];
    if token.is_empty() {
        return None;
    }

    if let Some(prefix) = token.strip_prefix('@') {
        return Some(ActiveToken {
            kind: CompletionKind::Nick,
            start: token_start,
            end: cursor_byte,
            prefix,
        });
    }
    if let Some(prefix) = token.strip_prefix('#') {
        return Some(ActiveToken {
            kind: CompletionKind::Channel,
            start: token_start,
            end: cursor_byte,
            prefix,
        });
    }
    if token_start == 0 {
        if let Some(prefix) = token.strip_prefix('/') {
            return Some(ActiveToken {
                kind: CompletionKind::Command,
                start: token_start,
                end: cursor_byte,
                prefix,
            });
        }
    }
    if let Some(prefix) = token.strip_prefix(':') {
        if !prefix.is_empty() && !prefix.contains(':') {
            return Some(ActiveToken {
                kind: CompletionKind::Emoji,
                start: token_start,
                end: cursor_byte,
                prefix,
            });
        }
    }

    None
}

/// Computes autocomplete suggestions for the active token at `cursor_byte`.
///
/// `recent_nicks` should be ordered from most recent speaker to oldest so
/// `@nick` suggestions naturally prioritize active participants.
#[must_use]
pub fn complete<'a>(
    input: &'a str,
    cursor_byte: usize,
    recent_nicks: &[String],
    channels: &[String],
    limit: usize,
) -> Option<(ActiveToken<'a>, Vec<CompletionItem>)> {
    if limit == 0 {
        return None;
    }

    let token = detect_token(input, cursor_byte)?;
    let prefix_lower = token.prefix.to_ascii_lowercase();

    let mut items = Vec::new();
    match token.kind {
        CompletionKind::Nick => {
            for nick in recent_nicks {
                if items.len() >= limit {
                    break;
                }
                if nick.to_ascii_lowercase().starts_with(&prefix_lower) {
                    items.push(CompletionItem {
                        label: nick.clone(),
                        insert_text: format!("@{nick} "),
                        detail: None,
                    });
                }
            }
        }
        CompletionKind::Channel => {
            for ch in channels {
                if items.len() >= limit {
                    break;
                }
                let bare = ch.strip_prefix('#').unwrap_or(ch);
                if bare.to_ascii_lowercase().starts_with(&prefix_lower) {
                    items.push(CompletionItem {
                        label: ch.clone(),
                        insert_text: format!("{ch} "),
                        detail: None,
                    });
                }
            }
        }
        CompletionKind::Command => {
            for &(cmd, desc) in SLASH_COMMANDS {
                if items.len() >= limit {
                    break;
                }
                let bare = cmd.strip_prefix('/').unwrap_or(cmd);
                if bare.starts_with(&prefix_lower) {
                    items.push(CompletionItem {
                        label: cmd.to_string(),
                        insert_text: format!("{cmd} "),
                        detail: Some(desc.to_string()),
                    });
                }
            }
        }
        CompletionKind::Emoji => {
            for &(name, glyph) in EMOJI_TABLE {
                if items.len() >= limit {
                    break;
                }
                if name.starts_with(&prefix_lower) {
                    items.push(CompletionItem {
                        label: format!("{glyph} :{name}:"),
                        insert_text: glyph.to_string(),
                        detail: Some(format!(":{name}:")),
                    });
                }
            }
        }
    }

    Some((token, items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_tokens_and_handles_cursor_edges() {
        assert!(detect_token("", 0).is_none());
        assert!(detect_token("hello", 99).is_none());

        let t = detect_token("hi @al", 6);
        assert_eq!(
            t.map(|x| (x.kind, x.prefix)),
            Some((CompletionKind::Nick, "al"))
        );

        let c = detect_token("join #ru", 8);
        assert_eq!(
            c.map(|x| (x.kind, x.prefix)),
            Some((CompletionKind::Channel, "ru"))
        );

        let cmd = detect_token("/jo", 3);
        assert_eq!(
            cmd.map(|x| (x.kind, x.prefix)),
            Some((CompletionKind::Command, "jo"))
        );

        // Slash mid-sentence is not a command.
        assert!(detect_token("see /tmp", 8).is_none());

        let emo = detect_token("nice :ro", 8);
        assert_eq!(
            emo.map(|x| (x.kind, x.prefix)),
            Some((CompletionKind::Emoji, "ro"))
        );
    }

    #[test]
    fn prioritizes_recent_speakers_and_completes_emoji() {
        let nicks = vec![
            "alice_new".to_string(),
            "alice_old".to_string(),
            "bob".to_string(),
        ];
        let channels = vec!["#rust-pl".to_string(), "#debian".to_string()];

        let (_, items) = match complete("hey @ali", 8, &nicks, &channels, 5) {
            Some(res) => res,
            None => panic!("expected nick completions"),
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "alice_new");

        let (_, emoji_items) = match complete(":roc", 4, &nicks, &channels, 5) {
            Some(res) => res,
            None => panic!("expected emoji completions"),
        };
        assert_eq!(emoji_items.len(), 1);
        assert_eq!(emoji_items[0].insert_text, "🚀");
    }
}
