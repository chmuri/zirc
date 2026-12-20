//! Custom zero-dependency UTF-8 configuration parser and deterministic serializer.
//!
//! Format:
//! ```text
//! # Comment line
//! [general]
//! # reserved for future top-level settings
//!
//! [ui]
//! theme = "dark"
//!
//! [server.libera]
//! name = "Libera.Chat"
//! host = "irc.libera.chat"
//! port = 6697
//! tls = true
//! nick = "zirc_user"
//! sasl_username = "alice"
//! sasl_password = "secret"
//! auto_join = ["#rust", "#debian"]
//! ```

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::atomic::write_atomic;
use crate::{AppConfig, SecretString, ServerConfig, StoreError};

/// Non-fatal validation warning emitted for unknown sections or keys (forward compatibility).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWarning {
    /// 1-based line number where the unknown entry appeared.
    pub line: usize,
    /// Human-readable warning description.
    pub message: String,
}

/// Result of parsing a configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedConfig {
    /// Parsed application configuration.
    pub config: AppConfig,
    /// Non-fatal warnings for unknown keys or sections.
    pub warnings: Vec<ConfigWarning>,
}

/// Loads and parses a configuration file from disk.
pub fn load_config(path: &Path) -> Result<ParsedConfig, StoreError> {
    let text = fs::read_to_string(path)?;
    parse_config(&text)
}

/// Serializes and atomically saves `config` to disk with restrictive `0600` permissions on Unix.
pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), StoreError> {
    let serialized = serialize_config(config);
    write_atomic(path, serialized.as_bytes(), true)
}

/// Deterministically serializes `config` into UTF-8 text.
#[must_use]
pub fn serialize_config(config: &AppConfig) -> String {
    let mut out = String::new();
    out.push_str("# zirc configuration (UTF-8)\n");
    out.push_str("[general]\n\n");

    out.push_str("[ui]\n");
    let _ = writeln!(out, "theme = {}", format_quoted(&config.theme));

    for server in &config.servers {
        out.push('\n');
        let _ = writeln!(out, "[server.{}]", server.id);
        let _ = writeln!(out, "name = {}", format_quoted(&server.name));
        let _ = writeln!(out, "host = {}", format_quoted(&server.host));
        let _ = writeln!(out, "port = {}", server.port);
        let _ = writeln!(out, "tls = {}", server.tls);
        let _ = writeln!(out, "nick = {}", format_quoted(&server.nick));
        if let Some(ref user) = server.sasl_username {
            let _ = writeln!(out, "sasl_username = {}", format_quoted(user));
        }
        if let Some(ref pass) = server.sasl_password {
            let _ = writeln!(out, "sasl_password = {}", format_quoted(pass.expose()));
        }
        out.push_str("auto_join = [");
        for (idx, chan) in server.auto_join.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            out.push_str(&format_quoted(chan));
        }
        out.push_str("]\n");
    }

    out
}

enum Section {
    None,
    General,
    Ui,
    Server(usize),
    Unknown(String),
}

/// Parses a UTF-8 configuration string into [`ParsedConfig`].
pub fn parse_config(input: &str) -> Result<ParsedConfig, StoreError> {
    let mut config = AppConfig::default();
    let mut warnings = Vec::new();
    let mut section = Section::None;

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
                    message: "empty section header".to_string(),
                });
            }
            if header == "general" {
                section = Section::General;
            } else if header == "ui" {
                section = Section::Ui;
            } else if let Some(id) = header.strip_prefix("server.") {
                let id = id.trim();
                if id.is_empty() {
                    return Err(StoreError::Parse {
                        line: line_no,
                        message: "empty server identifier in section header".to_string(),
                    });
                }
                let pos = if let Some(existing) = config.servers.iter().position(|s| s.id == id) {
                    existing
                } else {
                    config.servers.push(ServerConfig {
                        id: id.to_string(),
                        name: id.to_string(),
                        host: String::new(),
                        port: 6697,
                        tls: true,
                        nick: String::new(),
                        sasl_username: None,
                        sasl_password: None,
                        auto_join: Vec::new(),
                    });
                    config.servers.len() - 1
                };
                section = Section::Server(pos);
            } else {
                warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown section [{header}] ignored"),
                });
                section = Section::Unknown(header.to_string());
            }
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            return Err(StoreError::Parse {
                line: line_no,
                message: "expected 'key = value' or '[section]'".to_string(),
            });
        };
        let key = key.trim();
        let value = strip_inline_comment(value.trim());

        match &mut section {
            Section::None => {
                warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("key '{key}' outside of any section ignored"),
                });
            }
            Section::General => {
                warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown key '{key}' in [general] ignored"),
                });
            }
            Section::Ui => match key {
                "theme" => config.theme = parse_string(value, line_no)?,
                _ => warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown key '{key}' in [ui] ignored"),
                }),
            },
            Section::Server(pos) => {
                let server = &mut config.servers[*pos];
                match key {
                    "name" => server.name = parse_string(value, line_no)?,
                    "host" => server.host = parse_string(value, line_no)?,
                    "port" => {
                        server.port = value.parse::<u16>().map_err(|_| StoreError::Parse {
                            line: line_no,
                            message: format!("invalid port number '{value}'"),
                        })?;
                    }
                    "tls" => {
                        server.tls = parse_bool(value, line_no)?;
                    }
                    "nick" => server.nick = parse_string(value, line_no)?,
                    "sasl_username" => server.sasl_username = Some(parse_string(value, line_no)?),
                    "sasl_password" => {
                        server.sasl_password =
                            Some(SecretString::new(parse_string(value, line_no)?));
                    }
                    "auto_join" => server.auto_join = parse_string_list(value, line_no)?,
                    _ => warnings.push(ConfigWarning {
                        line: line_no,
                        message: format!("unknown key '{key}' in [server.{}] ignored", server.id),
                    }),
                }
            }
            Section::Unknown(name) => {
                warnings.push(ConfigWarning {
                    line: line_no,
                    message: format!("unknown key '{key}' in [{name}] ignored"),
                });
            }
        }
    }

    Ok(ParsedConfig { config, warnings })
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

fn parse_string(value: &str, line: usize) -> Result<String, StoreError> {
    if let Some(rest) = value.strip_prefix('"') {
        let (parsed, remaining) = parse_quoted_prefix(rest, line)?;
        if !remaining.trim().is_empty() {
            return Err(StoreError::Parse {
                line,
                message: "unexpected trailing characters after closing quote".to_string(),
            });
        }
        Ok(parsed)
    } else {
        Ok(value.to_string())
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
                    message: "unterminated escape sequence".to_string(),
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
        message: "unterminated quoted string".to_string(),
    })
}

fn parse_string_list(value: &str, line: usize) -> Result<Vec<String>, StoreError> {
    let Some(mut rest) = value.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(StoreError::Parse {
            line,
            message: "expected list syntax '[...]'".to_string(),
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
                Some(pos) => (rest[..pos].trim().to_string(), &rest[pos..]),
                None => (rest.trim().to_string(), ""),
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
                message: "expected ',' between list items".to_string(),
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
    fn round_trip_config_preserves_all_fields() {
        let original = AppConfig {
            theme: "dark-high-contrast".to_string(),
            servers: vec![ServerConfig {
                id: "libera".to_string(),
                name: "Libera \"Chat\" \\ HQ".to_string(),
                host: "irc.libera.chat".to_string(),
                port: 6697,
                tls: true,
                nick: "zirc".to_string(),
                sasl_username: Some("alice".to_string()),
                sasl_password: Some(SecretString::new("p@ss\"word\n1")),
                auto_join: vec!["#rust".to_string(), "#debian".to_string()],
            }],
        };

        let serialized = serialize_config(&original);
        let parsed = parse_config(&serialized).unwrap();
        assert!(parsed.warnings.is_empty());
        assert_eq!(parsed.config, original);
    }

    #[test]
    fn unknown_keys_emit_warnings_without_failing() {
        let input = r#"
[general]
future_flag = true

[ui]
theme = "light"
experimental_blur = true

[future_section]
foo = "bar"
"#;
        let parsed = parse_config(input).unwrap();
        assert_eq!(parsed.config.theme, "light");
        assert_eq!(parsed.warnings.len(), 4);
    }

    #[test]
    fn malformed_lines_return_parse_error() {
        assert!(parse_config("[ui]\nnot_a_pair\n").is_err());
        assert!(parse_config("[server.libera]\nport = 99999\n").is_err());
        assert!(parse_config("[server.libera]\ntls = maybe\n").is_err());
        assert!(parse_config("[ui]\ntheme = \"unterminated\n").is_err());
    }
}
