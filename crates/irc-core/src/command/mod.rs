//! Slash command (`/`) parser and dispatcher for `irc-core`.

/// Parsed user slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    /// `/join <channel> [key]`
    Join {
        /// Target channel name.
        channel: String,
        /// Optional channel key.
        key: Option<String>,
    },
    /// `/part [channel] [reason]`
    Part {
        /// Optional channel name (defaults to active channel).
        channel: Option<String>,
        /// Optional part reason.
        reason: Option<String>,
    },
    /// `/msg <target> <text>`
    Msg {
        /// Target nick or channel.
        target: String,
        /// Message text.
        text: String,
    },
    /// `/me <action>`
    Me {
        /// Action text.
        action: String,
    },
    /// `/nick <new_nick>`
    Nick {
        /// Requested nickname.
        new_nick: String,
    },
    /// `/topic [new_topic]`
    Topic {
        /// `None` queries the current topic; `Some` sets it.
        new_topic: Option<String>,
    },
    /// `/away [message]`
    Away {
        /// Optional away message.
        message: Option<String>,
    },
    /// `/back`
    Back,
    /// `/whois <nick>`
    Whois {
        /// Target nickname.
        nick: String,
    },
    /// `/kick <nick> [reason]`
    Kick {
        /// Target nickname.
        nick: String,
        /// Optional kick reason.
        reason: Option<String>,
    },
    /// `/mode <target> <modes>`
    Mode {
        /// Target channel or nick.
        target: String,
        /// Mode string and optional arguments.
        modes: String,
    },
    /// `/quit [reason]`
    Quit {
        /// Optional quit message.
        reason: Option<String>,
    },
    /// `/clear`
    Clear,
    /// `/help [command]`
    Help {
        /// Optional command name to inspect.
        command: Option<String>,
    },
    /// `/query <nick>`
    Query {
        /// Target nickname for the private conversation buffer.
        target: String,
    },
    /// `/ignore <nick>`
    Ignore {
        /// Nickname pattern to ignore.
        nick: String,
    },
    /// `/unignore <nick>`
    Unignore {
        /// Nickname pattern to remove from the ignore list.
        nick: String,
    },
    /// `/ban <target> [mask]`
    Ban {
        /// Target channel or nickname.
        target: String,
        /// Optional ban mask (defaults to the target nickname in the active channel).
        mask: Option<String>,
    },
    /// `/list [filter]`
    List {
        /// Optional channel-list filter.
        filter: Option<String>,
    },
    /// `/raw <line>`
    Raw {
        /// Raw IRC line to send to the server.
        line: String,
    },
    /// `/quote <line>`
    Quote {
        /// Raw IRC line to send to the server.
        line: String,
    },
    /// `/notice <target> <text>`
    Notice {
        /// Target nick or channel.
        target: String,
        /// Notice text.
        text: String,
    },
}

/// Errors produced when parsing a slash command input line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommandError {
    /// Input did not start with `/`.
    NotACommand,
    /// Input was just `/` with no command name.
    EmptyCommand,
    /// Command name is not recognized.
    UnknownCommand(String),
    /// A required argument was missing.
    MissingArgument {
        /// Command name (without leading `/`).
        command: String,
        /// Name of the missing argument.
        arg: &'static str,
    },
}

/// Parses a raw slash command line into a strongly typed [`SlashCommand`].
pub fn parse_slash_command(input: &str) -> Result<SlashCommand, SlashCommandError> {
    let trimmed = input.trim();
    let Some(without_slash) = trimmed.strip_prefix('/') else {
        return Err(SlashCommandError::NotACommand);
    };

    if without_slash.is_empty() {
        return Err(SlashCommandError::EmptyCommand);
    }

    let (raw_cmd, rest) = split_first_word(without_slash);
    let cmd = raw_cmd.to_ascii_lowercase();

    match cmd.as_str() {
        "join" => {
            if rest.is_empty() {
                return Err(missing("join", "channel"));
            }
            let (channel, key_raw) = split_first_word(rest);
            let key = if key_raw.is_empty() {
                None
            } else {
                Some(key_raw.to_string())
            };
            Ok(SlashCommand::Join {
                channel: channel.to_string(),
                key,
            })
        }
        "part" => {
            if rest.is_empty() {
                return Ok(SlashCommand::Part {
                    channel: None,
                    reason: None,
                });
            }
            let (first, tail) = split_first_word(rest);
            let reason = if tail.is_empty() {
                None
            } else {
                Some(tail.to_string())
            };
            Ok(SlashCommand::Part {
                channel: Some(first.to_string()),
                reason,
            })
        }
        "msg" => {
            if rest.is_empty() {
                return Err(missing("msg", "target"));
            }
            let (target, text) = split_first_word(rest);
            if text.is_empty() {
                return Err(missing("msg", "text"));
            }
            Ok(SlashCommand::Msg {
                target: target.to_string(),
                text: text.to_string(),
            })
        }
        "me" => {
            if rest.is_empty() {
                return Err(missing("me", "action"));
            }
            Ok(SlashCommand::Me {
                action: rest.to_string(),
            })
        }
        "nick" => {
            if rest.is_empty() {
                return Err(missing("nick", "new_nick"));
            }
            let (nick, _) = split_first_word(rest);
            Ok(SlashCommand::Nick {
                new_nick: nick.to_string(),
            })
        }
        "topic" => Ok(SlashCommand::Topic {
            new_topic: (!rest.is_empty()).then(|| rest.to_string()),
        }),
        "away" => Ok(SlashCommand::Away {
            message: (!rest.is_empty()).then(|| rest.to_string()),
        }),
        "back" => Ok(SlashCommand::Back),
        "whois" => {
            if rest.is_empty() {
                return Err(missing("whois", "nick"));
            }
            let (nick, _) = split_first_word(rest);
            Ok(SlashCommand::Whois {
                nick: nick.to_string(),
            })
        }
        "kick" => {
            if rest.is_empty() {
                return Err(missing("kick", "nick"));
            }
            let (nick, tail) = split_first_word(rest);
            let reason = (!tail.is_empty()).then(|| tail.to_string());
            Ok(SlashCommand::Kick {
                nick: nick.to_string(),
                reason,
            })
        }
        "mode" => {
            if rest.is_empty() {
                return Err(missing("mode", "target"));
            }
            let (target, modes) = split_first_word(rest);
            if modes.is_empty() {
                return Err(missing("mode", "modes"));
            }
            Ok(SlashCommand::Mode {
                target: target.to_string(),
                modes: modes.to_string(),
            })
        }
        "quit" => Ok(SlashCommand::Quit {
            reason: (!rest.is_empty()).then(|| rest.to_string()),
        }),
        "clear" => Ok(SlashCommand::Clear),
        "help" => Ok(SlashCommand::Help {
            command: (!rest.is_empty()).then(|| {
                let (first, _) = split_first_word(rest);
                first.to_ascii_lowercase()
            }),
        }),
        "query" => {
            if rest.is_empty() {
                return Err(missing("query", "target"));
            }
            let (target, _) = split_first_word(rest);
            Ok(SlashCommand::Query {
                target: target.to_string(),
            })
        }
        "ignore" => {
            if rest.is_empty() {
                return Err(missing("ignore", "nick"));
            }
            let (nick, _) = split_first_word(rest);
            Ok(SlashCommand::Ignore {
                nick: nick.to_string(),
            })
        }
        "unignore" => {
            if rest.is_empty() {
                return Err(missing("unignore", "nick"));
            }
            let (nick, _) = split_first_word(rest);
            Ok(SlashCommand::Unignore {
                nick: nick.to_string(),
            })
        }
        "ban" => {
            if rest.is_empty() {
                return Err(missing("ban", "target"));
            }
            let (target, tail) = split_first_word(rest);
            Ok(SlashCommand::Ban {
                target: target.to_string(),
                mask: (!tail.is_empty()).then(|| tail.to_string()),
            })
        }
        "list" => Ok(SlashCommand::List {
            filter: (!rest.is_empty()).then(|| rest.to_string()),
        }),
        "raw" => {
            if rest.is_empty() {
                return Err(missing("raw", "line"));
            }
            Ok(SlashCommand::Raw {
                line: rest.to_string(),
            })
        }
        "quote" => {
            if rest.is_empty() {
                return Err(missing("quote", "line"));
            }
            Ok(SlashCommand::Quote {
                line: rest.to_string(),
            })
        }
        "notice" => {
            if rest.is_empty() {
                return Err(missing("notice", "target"));
            }
            let (target, text) = split_first_word(rest);
            if text.is_empty() {
                return Err(missing("notice", "text"));
            }
            Ok(SlashCommand::Notice {
                target: target.to_string(),
                text: text.to_string(),
            })
        }
        _ => Err(SlashCommandError::UnknownCommand(cmd)),
    }
}

/// Returns concise usage help lines for all supported slash commands.
#[must_use]
pub fn help_lines() -> &'static [&'static str] {
    &[
        "/join <channel> [key]",
        "/part [channel] [reason]",
        "/msg <target> <text>",
        "/query <nick>",
        "/me <action>",
        "/nick <new_nick>",
        "/topic [new_topic]",
        "/away [message]",
        "/back",
        "/whois <nick>",
        "/kick <nick> [reason]",
        "/ban <target> [mask]",
        "/mode <target> <modes>",
        "/list [filter]",
        "/notice <target> <text>",
        "/raw <line>",
        "/quote <line>",
        "/quit [reason]",
        "/clear",
        "/ignore <nick>",
        "/unignore <nick>",
        "/help [command]",
    ]
}

/// Returns detailed usage help for a single slash command, if known.
///
/// The command name is matched case-insensitively and may include a leading `/`.
#[must_use]
pub fn help_detail(command: &str) -> Option<&'static str> {
    let normalized = command.trim().trim_start_matches('/').to_ascii_lowercase();
    match normalized.as_str() {
        "join" => Some("/join <channel> [key] — Join a channel, optionally supplying a key."),
        "part" => Some("/part [channel] [reason] — Leave a channel or close a private buffer."),
        "msg" => Some("/msg <target> <text> — Send a private message to a nick or channel."),
        "query" => Some("/query <nick> — Open a private conversation buffer with a user."),
        "me" => Some("/me <action> — Send a CTCP ACTION in the active channel."),
        "nick" => Some("/nick <new_nick> — Request a new nickname."),
        "topic" => Some("/topic [new_topic] — Show or change the active channel topic."),
        "away" => Some("/away [message] — Mark yourself away with an optional message."),
        "back" => Some("/back — Clear your away status."),
        "whois" => Some("/whois <nick> — Request WHOIS information for a user."),
        "kick" => Some("/kick <nick> [reason] — Kick a user from the active channel."),
        "ban" => Some("/ban <target> [mask] — Set a channel ban mask (requires operator status)."),
        "mode" => Some("/mode <target> <modes> — Change channel or user modes."),
        "list" => Some("/list [filter] — Request the server channel list, optionally filtered."),
        "notice" => Some("/notice <target> <text> — Send a NOTICE to a nick or channel."),
        "raw" => Some("/raw <line> — Send a raw IRC line directly to the server (use with care)."),
        "quote" => Some("/quote <line> — Alias for /raw; send a raw IRC line to the server."),
        "quit" => Some("/quit [reason] — Disconnect from the server with an optional reason."),
        "clear" => Some("/clear — Clear the active buffer scrollback."),
        "ignore" => Some("/ignore <nick> — Hide messages from a nick or wildcard pattern."),
        "unignore" => Some("/unignore <nick> — Stop hiding messages from a nick or pattern."),
        "help" => Some("/help [command] — List commands or show detailed help for one command."),
        _ => None,
    }
}

fn split_first_word(input: &str) -> (&str, &str) {
    let trimmed = input.trim_start();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => {
            let first = &trimmed[..idx];
            let rest = trimmed[idx..].trim_start();
            (first, rest)
        }
        None => (trimmed, ""),
    }
}

fn missing(command: &str, arg: &'static str) -> SlashCommandError {
    SlashCommandError::MissingArgument {
        command: command.to_string(),
        arg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_core_slash_commands() {
        assert_eq!(
            parse_slash_command("/join #rust-pl secret"),
            Ok(SlashCommand::Join {
                channel: "#rust-pl".to_string(),
                key: Some("secret".to_string()),
            })
        );
        assert_eq!(
            parse_slash_command("/msg alice hello world"),
            Ok(SlashCommand::Msg {
                target: "alice".to_string(),
                text: "hello world".to_string(),
            })
        );
        assert_eq!(
            parse_slash_command("/ME waves"),
            Ok(SlashCommand::Me {
                action: "waves".to_string(),
            })
        );
        assert_eq!(parse_slash_command("/back"), Ok(SlashCommand::Back));
        assert_eq!(parse_slash_command("/clear"), Ok(SlashCommand::Clear));
        assert_eq!(
            parse_slash_command("/help join"),
            Ok(SlashCommand::Help {
                command: Some("join".to_string()),
            })
        );
    }

    #[test]
    fn rejects_invalid_and_unknown_commands() {
        assert_eq!(
            parse_slash_command("hello"),
            Err(SlashCommandError::NotACommand)
        );
        assert_eq!(
            parse_slash_command("/"),
            Err(SlashCommandError::EmptyCommand)
        );
        assert_eq!(
            parse_slash_command("/bogus"),
            Err(SlashCommandError::UnknownCommand("bogus".to_string()))
        );
        assert_eq!(
            parse_slash_command("/join"),
            Err(SlashCommandError::MissingArgument {
                command: "join".to_string(),
                arg: "channel",
            })
        );
    }

    #[test]
    fn parses_extended_slash_commands_case_insensitively() {
        assert_eq!(
            parse_slash_command("/QUERY Bob"),
            Ok(SlashCommand::Query {
                target: "Bob".to_string(),
            })
        );
        assert_eq!(
            parse_slash_command("/ignore Alice"),
            Ok(SlashCommand::Ignore {
                nick: "Alice".to_string(),
            })
        );
        assert_eq!(
            parse_slash_command("/UnIgnore Alice"),
            Ok(SlashCommand::Unignore {
                nick: "Alice".to_string(),
            })
        );
        assert_eq!(
            parse_slash_command("/ban #rust *!*@spam.example"),
            Ok(SlashCommand::Ban {
                target: "#rust".to_string(),
                mask: Some("*!*@spam.example".to_string()),
            })
        );
        assert_eq!(
            parse_slash_command("/ban bob"),
            Ok(SlashCommand::Ban {
                target: "bob".to_string(),
                mask: None,
            })
        );
        assert_eq!(
            parse_slash_command("/list"),
            Ok(SlashCommand::List { filter: None })
        );
        assert_eq!(
            parse_slash_command("/LIST rust"),
            Ok(SlashCommand::List {
                filter: Some("rust".to_string()),
            })
        );
        assert_eq!(
            parse_slash_command("/raw PRIVMSG #rust :hello world"),
            Ok(SlashCommand::Raw {
                line: "PRIVMSG #rust :hello world".to_string(),
            })
        );
        assert_eq!(
            parse_slash_command("/quote WHOIS bob"),
            Ok(SlashCommand::Quote {
                line: "WHOIS bob".to_string(),
            })
        );
        assert_eq!(
            parse_slash_command("/notice bob hello there"),
            Ok(SlashCommand::Notice {
                target: "bob".to_string(),
                text: "hello there".to_string(),
            })
        );
    }

    #[test]
    fn extended_commands_require_arguments() {
        for (input, command, arg) in [
            ("/query", "query", "target"),
            ("/ignore", "ignore", "nick"),
            ("/unignore", "unignore", "nick"),
            ("/ban", "ban", "target"),
            ("/raw", "raw", "line"),
            ("/quote", "quote", "line"),
            ("/notice", "notice", "target"),
            ("/notice bob", "notice", "text"),
        ] {
            assert_eq!(
                parse_slash_command(input),
                Err(SlashCommandError::MissingArgument {
                    command: command.to_string(),
                    arg,
                }),
                "input: {input}"
            );
        }
    }

    #[test]
    fn help_lists_all_commands_and_provides_details() {
        let lines = help_lines();
        for expected in [
            "/query",
            "/ignore",
            "/unignore",
            "/ban",
            "/list",
            "/raw",
            "/quote",
            "/notice",
            "/join",
            "/help",
        ] {
            assert!(
                lines.iter().any(|line| line.starts_with(expected)),
                "help_lines missing {expected}"
            );
        }
        for line in lines {
            let name = line
                .strip_prefix('/')
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("");
            let detail = help_detail(name);
            assert!(detail.is_some(), "missing help_detail for /{name}");
            assert!(
                detail.is_some_and(|text| text.starts_with(&format!("/{name}"))),
                "help_detail for /{name} should start with its usage"
            );
        }
        assert!(help_detail("/JOIN").is_some_and(|text| text.contains("Join a channel")));
        assert_eq!(help_detail("bogus"), None);
    }
}
