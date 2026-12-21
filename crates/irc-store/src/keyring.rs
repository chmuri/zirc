//! System keyring integration via argv-only `secret-tool` invocations.
//!
//! Secrets are passed exclusively over standard input for `store`, never in
//! process arguments (so they do not appear in `ps`). All external commands
//! are executed without a shell and are bounded by a hard timeout.

use std::fmt;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Secret Service attribute value used for all `zirc` entries.
pub const KEYRING_SERVICE: &str = "zirc";

/// Hard timeout for every `secret-tool` invocation.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum bytes read from a child process stdout (bound against OOM).
const MAX_OUTPUT_BYTES: u64 = 64 * 1024;

/// Polling interval while waiting for a child process to finish.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Error returned by a keyring backend.
///
/// Never contains secret material or command output that could hold a password.
#[derive(Debug)]
pub enum KeyringError {
    /// The keyring backend is unavailable on this system.
    Unavailable,
    /// A `secret-tool` invocation exceeded the timeout and was killed.
    Timeout,
    /// Spawning or interacting with the backend failed.
    Io(std::io::Error),
    /// The backend exited with a non-zero status.
    CommandFailed {
        /// Logical operation name (`store`, `lookup`, `clear`, `probe`).
        operation: &'static str,
        /// Process exit code when available.
        code: Option<i32>,
    },
    /// Backend output could not be decoded as a UTF-8 secret.
    InvalidOutput,
}

impl fmt::Display for KeyringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("system keyring backend is unavailable"),
            Self::Timeout => f.write_str("system keyring command timed out"),
            Self::Io(err) => write!(f, "system keyring I/O error: {err}"),
            Self::CommandFailed { operation, code } => match code {
                Some(status) => write!(
                    f,
                    "system keyring {operation} command failed with exit code {status}"
                ),
                None => write!(f, "system keyring {operation} command failed"),
            },
            Self::InvalidOutput => f.write_str("system keyring returned invalid UTF-8 output"),
        }
    }
}

impl std::error::Error for KeyringError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Unavailable
            | Self::Timeout
            | Self::CommandFailed { .. }
            | Self::InvalidOutput => None,
        }
    }
}

/// Pluggable keyring abstraction so persistence can be tested with an in-memory backend.
pub trait KeyringBackend: Send + Sync {
    /// Returns `true` when the backend can be used on this system right now.
    fn available(&self) -> bool;

    /// Stores or replaces `secret` under `service`/`account`.
    fn store(&self, service: &str, account: &str, secret: &str) -> Result<(), KeyringError>;

    /// Looks up a secret; returns `Ok(None)` when no entry exists.
    fn lookup(&self, service: &str, account: &str) -> Result<Option<String>, KeyringError>;

    /// Removes the entry for `service`/`account`.
    fn clear(&self, service: &str, account: &str) -> Result<(), KeyringError>;
}

/// Account identifier for a server's SASL password (`<server_id>:sasl`).
#[must_use]
pub fn sasl_account(server_id: &str) -> String {
    format!("{server_id}:sasl")
}

/// Account identifier for a server's connection password (`<server_id>:server_password`).
#[must_use]
pub fn server_password_account(server_id: &str) -> String {
    format!("{server_id}:server_password")
}

/// Builds the argv for `secret-tool store` (the secret itself is never an argument).
#[must_use]
pub fn store_args(service: &str, account: &str, label: &str) -> Vec<String> {
    vec![
        "store".to_owned(),
        format!("--label={label}"),
        "service".to_owned(),
        service.to_owned(),
        "account".to_owned(),
        account.to_owned(),
    ]
}

/// Builds the argv for `secret-tool lookup`.
#[must_use]
pub fn lookup_args(service: &str, account: &str) -> Vec<String> {
    vec![
        "lookup".to_owned(),
        "service".to_owned(),
        service.to_owned(),
        "account".to_owned(),
        account.to_owned(),
    ]
}

/// Builds the argv for `secret-tool clear`.
#[must_use]
pub fn clear_args(service: &str, account: &str) -> Vec<String> {
    vec![
        "clear".to_owned(),
        "service".to_owned(),
        service.to_owned(),
        "account".to_owned(),
        account.to_owned(),
    ]
}

/// `secret-tool`-backed keyring implementation (Linux / `libsecret-tools`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgvSecretTool {
    program: String,
}

impl Default for ArgvSecretTool {
    fn default() -> Self {
        Self::new("secret-tool")
    }
}

impl ArgvSecretTool {
    /// Creates a backend invoking the given executable via argv only.
    #[must_use]
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
        }
    }

    fn probe(&self) -> bool {
        let args = ["--version".to_owned()];
        run_tool(&self.program, &args, None, COMMAND_TIMEOUT, "probe").is_ok()
    }
}

impl KeyringBackend for ArgvSecretTool {
    fn available(&self) -> bool {
        self.probe()
    }

    fn store(&self, service: &str, account: &str, secret: &str) -> Result<(), KeyringError> {
        if !self.probe() {
            return Err(KeyringError::Unavailable);
        }
        let label = format!("{service}:{account}");
        let args = store_args(service, account, &label);
        run_tool(&self.program, &args, Some(secret), COMMAND_TIMEOUT, "store").map(|_| ())
    }

    fn lookup(&self, service: &str, account: &str) -> Result<Option<String>, KeyringError> {
        if !self.probe() {
            return Err(KeyringError::Unavailable);
        }
        let args = lookup_args(service, account);
        let output = run_tool(&self.program, &args, None, COMMAND_TIMEOUT, "lookup")?;
        let text = String::from_utf8(output).map_err(|_| KeyringError::InvalidOutput)?;
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed.to_owned()))
        }
    }

    fn clear(&self, service: &str, account: &str) -> Result<(), KeyringError> {
        if !self.probe() {
            return Err(KeyringError::Unavailable);
        }
        let args = clear_args(service, account);
        run_tool(&self.program, &args, None, COMMAND_TIMEOUT, "clear").map(|_| ())
    }
}

/// Returns `true` when the default `secret-tool` backend is usable.
#[must_use]
pub fn keyring_available() -> bool {
    ArgvSecretTool::default().available()
}

/// Stores `secret` in the default system keyring.
///
/// # Errors
///
/// Returns a [`KeyringError`] when the backend is unavailable, times out, or fails.
pub fn store_secret(service: &str, account: &str, secret: &str) -> Result<(), KeyringError> {
    ArgvSecretTool::default().store(service, account, secret)
}

/// Looks up a secret in the default system keyring.
///
/// # Errors
///
/// Returns a [`KeyringError`] when the backend is unavailable, times out, or fails.
pub fn lookup_secret(service: &str, account: &str) -> Result<Option<String>, KeyringError> {
    ArgvSecretTool::default().lookup(service, account)
}

/// Removes a secret from the default system keyring.
///
/// # Errors
///
/// Returns a [`KeyringError`] when the backend is unavailable, times out, or fails.
pub fn clear_secret(service: &str, account: &str) -> Result<(), KeyringError> {
    ArgvSecretTool::default().clear(service, account)
}

fn run_tool(
    program: &str,
    args: &[String],
    stdin_data: Option<&str>,
    timeout: Duration,
    operation: &'static str,
) -> Result<Vec<u8>, KeyringError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = command.spawn().map_err(KeyringError::Io)?;

    let writer = if let Some(data) = stdin_data {
        let mut stdin_pipe = child.stdin.take();
        let bytes = data.as_bytes().to_vec();
        Some(std::thread::spawn(move || {
            if let Some(pipe) = stdin_pipe.as_mut() {
                let _ = pipe.write_all(&bytes);
                let _ = pipe.flush();
            }
        }))
    } else {
        None
    };

    let reader = child.stdout.take().map(|pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut limited = pipe.take(MAX_OUTPUT_BYTES);
            let _ = limited.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(handle) = writer {
                        let _ = handle.join();
                    }
                    if let Some(handle) = reader {
                        let _ = handle.join();
                    }
                    return Err(KeyringError::Timeout);
                }
                std::thread::sleep(WAIT_POLL_INTERVAL);
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(handle) = writer {
                    let _ = handle.join();
                }
                if let Some(handle) = reader {
                    let _ = handle.join();
                }
                return Err(KeyringError::Io(err));
            }
        }
    };

    if let Some(handle) = writer {
        let _ = handle.join();
    }
    let output = match reader {
        Some(handle) => handle.join().unwrap_or_default(),
        None => Vec::new(),
    };

    if !status.success() {
        return Err(KeyringError::CommandFailed {
            operation,
            code: status.code(),
        });
    }
    Ok(output)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn run_tool_kills_child_after_timeout() {
        let dir = std::env::temp_dir().join(format!("zirc_keyring_timeout_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        let script = dir.join("hang.sh");
        fs::write(&script, "#!/bin/sh\nexec sleep 5\n").expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))
            .expect("set executable permission");
        let path = script.to_str().expect("utf-8 temp path");
        let started = Instant::now();
        let result = run_tool(path, &[], None, Duration::from_millis(100), "probe");
        assert!(matches!(result, Err(KeyringError::Timeout)));
        assert!(started.elapsed() < Duration::from_secs(2));
        let _ = fs::remove_dir_all(&dir);
    }
}
