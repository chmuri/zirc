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
        "/me <action>",
        "/nick <new_nick>",
        "/topic [new_topic]",
        "/away [message]",
        "/back",
        "/whois <nick>",
        "/kick <nick> [reason]",
        "/mode <target> <modes>",
        "/quit [reason]",
        "/clear",
        "/help [command]",
    ]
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
}
