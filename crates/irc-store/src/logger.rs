//! Threaded background chat logger with daily/size rotation, pure-`std` UTC date
//! conversion (Howard Hinnant algorithm), and path-traversal sanitization.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{LogRecord, StoreError};

/// Default maximum log file size before size-based rotation (10 MiB).
pub const DEFAULT_MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;

/// UTC calendar date computed without external crates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcDate {
    /// Full Gregorian year (e.g. 2024).
    pub year: i32,
    /// Month in `1..=12`.
    pub month: u8,
    /// Day of month in `1..=31`.
    pub day: u8,
}

/// Converts days since Unix epoch (`1970-01-01`) to a Gregorian UTC date using
/// Howard Hinnant's civil-from-days algorithm.
#[must_use]
pub fn civil_from_days(z: i64) -> UtcDate {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    UtcDate {
        year: year as i32,
        month: m as u8,
        day: d as u8,
    }
}

/// Formats a Unix timestamp (seconds) as `YYYY-MM-DD` in UTC.
#[must_use]
pub fn format_utc_date(timestamp_secs: u64) -> String {
    let days = (timestamp_secs / 86_400) as i64;
    let d = civil_from_days(days);
    format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
}

/// Formats a Unix timestamp (seconds) as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_rfc3339_utc(timestamp_secs: u64) -> String {
    let days = (timestamp_secs / 86_400) as i64;
    let secs_of_day = timestamp_secs % 86_400;
    let hour = secs_of_day / 3600;
    let min = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;
    let d = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{hour:02}:{min:02}:{sec:02}Z",
        d.year, d.month, d.day
    )
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses the leading `YYYY-MM-DD` date prefix of a log file name into days
/// since the Unix epoch. Returns `None` for non-date file names.
fn parse_log_file_date(name: &str) -> Option<i64> {
    let bytes = name.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let mut value = 0i64;
        for &byte in bytes.get(range)? {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + i64::from(byte - b'0');
        }
        Some(value)
    };
    let year = digits(0..4)?;
    let month = digits(5..7)?;
    let day = digits(8..10)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let civil = civil_from_days(days);
    if i64::from(civil.year) != year
        || i64::from(civil.month) != month
        || i64::from(civil.day) != day
    {
        return None;
    }
    Some(days)
}

fn file_mtime_secs(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

/// Removes chat log files older than `retention_days` from `logs_dir`.
///
/// Files are matched by the leading `YYYY-MM-DD` UTC date in their name; files
/// without a date prefix fall back to their modification time. A retention
/// value of `0` disables pruning (unlimited retention). Only regular files
/// nested under two directory levels inside `logs_dir` are considered; symlinks
/// and directories are never removed, and nothing outside `logs_dir` is touched.
///
/// Returns the number of removed files. A missing `logs_dir` yields `Ok(0)`.
pub fn prune_logs(logs_dir: &Path, retention_days: u32) -> Result<usize, StoreError> {
    if retention_days == 0 {
        return Ok(0);
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let cutoff_secs = now_secs.saturating_sub(u64::from(retention_days).saturating_mul(86_400));
    let cutoff_day = (cutoff_secs / 86_400) as i64;

    let root = match fs::read_dir(logs_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };

    let mut removed = 0usize;
    for network_entry in root {
        let network_entry = network_entry?;
        if !network_entry.file_type()?.is_dir() {
            continue;
        }
        let targets = match fs::read_dir(network_entry.path()) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        for target_entry in targets {
            let target_entry = target_entry?;
            if !target_entry.file_type()?.is_dir() {
                continue;
            }
            let files = match fs::read_dir(target_entry.path()) {
                Ok(entries) => entries,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            for file_entry in files {
                let file_entry = file_entry?;
                if !file_entry.file_type()?.is_file() {
                    continue;
                }
                let path = file_entry.path();
                let name = file_entry.file_name().to_string_lossy().into_owned();
                let expired = match parse_log_file_date(&name) {
                    Some(day) => day < cutoff_day,
                    None => file_mtime_secs(&path).is_some_and(|mtime| mtime < cutoff_secs),
                };
                if !expired {
                    continue;
                }
                match fs::remove_file(&path) {
                    Ok(()) => removed = removed.saturating_add(1),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
    }
    Ok(removed)
}

/// Validates and sanitizes a network or channel name for use as a single path component.
///
/// Rejects empty strings, `.`, `..`, path separators (`/`, `\`), null bytes,
/// control characters, and Windows-forbidden characters (`<>:"/\|?*`).
pub fn sanitize_path_component(input: &str) -> Result<String, StoreError> {
    if input.is_empty() || input == "." || input == ".." {
        return Err(StoreError::UnsafePathComponent(input.to_string()));
    }
    if input.contains("..") {
        return Err(StoreError::UnsafePathComponent(input.to_string()));
    }

    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch == '/' || ch == '\\' || ch == '\0' || ch.is_control() {
            return Err(StoreError::UnsafePathComponent(input.to_string()));
        }
        if matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            return Err(StoreError::UnsafePathComponent(input.to_string()));
        }
        out.push(ch);
    }

    if out.is_empty() || out == "." || out == ".." {
        return Err(StoreError::UnsafePathComponent(input.to_string()));
    }
    Ok(out)
}

/// Handle to a dedicated background log writer thread.
#[derive(Debug)]
pub struct LogWriter {
    tx: Option<SyncSender<LogRecord>>,
    dropped: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl LogWriter {
    /// Spawns a background log writer writing under `logs_dir` with a bounded channel.
    pub fn spawn(
        logs_dir: PathBuf,
        queue_capacity: usize,
        max_file_bytes: u64,
    ) -> Result<Self, StoreError> {
        fs::create_dir_all(&logs_dir)?;
        let cap = queue_capacity.max(1);
        let (tx, rx) = mpsc::sync_channel::<LogRecord>(cap);
        let dropped = Arc::new(AtomicU64::new(0));

        let handle = thread::Builder::new()
            .name("zirc-logger".to_string())
            .spawn(move || {
                while let Ok(record) = rx.recv() {
                    let _ = write_record(&logs_dir, &record, max_file_bytes);
                }
            })?;

        Ok(Self {
            tx: Some(tx),
            dropped,
            handle: Some(handle),
        })
    }

    /// Enqueues a log record without blocking. Returns `false` and increments
    /// [`Self::dropped_count`] if the bounded channel is full or closed.
    pub fn try_log(&self, record: LogRecord) -> bool {
        let Some(ref tx) = self.tx else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        match tx.try_send(record) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// Returns the number of log records dropped due to backpressure or shutdown.
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Closes the channel and waits for the background thread to finish writing queued records.
    pub fn shutdown(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        self.finish();
    }
}

fn write_record(
    logs_dir: &Path,
    record: &LogRecord,
    max_file_bytes: u64,
) -> Result<(), StoreError> {
    let network = sanitize_path_component(&record.network)?;
    let target = sanitize_path_component(&record.target)?;
    let date = format_utc_date(record.timestamp_secs);

    let dir = logs_dir.join(network).join(target);
    fs::create_dir_all(&dir)?;

    let log_path = dir.join(format!("{date}.log"));
    let line_bytes = record.line.len() as u64 + 1;

    if max_file_bytes > 0 {
        if let Ok(meta) = fs::metadata(&log_path) {
            if meta.len().saturating_add(line_bytes) > max_file_bytes {
                rotate_file(&dir, &date)?;
            }
        }
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    writeln!(file, "{}", record.line)?;
    Ok(())
}

fn rotate_file(dir: &Path, date: &str) -> Result<(), StoreError> {
    let base = dir.join(format!("{date}.log"));
    let mut index: u32 = 1;
    loop {
        let candidate = dir.join(format!("{date}.log.{index}"));
        if !candidate.exists() {
            fs::rename(&base, &candidate)?;
            return Ok(());
        }
        index = index.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zirc_logger_test_{name}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn utc_date_handles_leap_years() {
        // 1970-01-01
        assert_eq!(format_utc_date(0), "1970-01-01");
        // 2000-02-29 (leap year divisible by 400)
        assert_eq!(format_utc_date(951_782_400), "2000-02-29");
        // 2024-02-29 (leap year)
        assert_eq!(format_utc_date(1_709_164_800), "2024-02-29");
        // 2100-03-01 (2100 is NOT a leap year; 2100-02-28 + 1 day)
        assert_eq!(format_utc_date(4_107_542_400), "2100-03-01");
        assert_eq!(
            format_rfc3339_utc(951_782_400 + 3661),
            "2000-02-29T01:01:01Z"
        );
    }

    #[test]
    fn sanitize_rejects_path_traversal_and_forbidden_chars() {
        assert_eq!(sanitize_path_component("#rust").unwrap(), "#rust");
        assert_eq!(sanitize_path_component("libera").unwrap(), "libera");

        for bad in [
            "",
            ".",
            "..",
            "../../etc/passwd",
            "foo/bar",
            "foo\\bar",
            "bad:name",
            "bad*name",
            "bad?name",
            "bad<name>",
            "bad|name",
            "bad\"name",
            "bad\0name",
        ] {
            assert!(
                sanitize_path_component(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn logger_writes_and_rotates_by_size() {
        let dir = test_dir("rotate");
        let writer = LogWriter::spawn(dir.clone(), 16, 20).unwrap();

        let ts = 1_709_164_800; // 2024-02-29
        assert!(writer.try_log(LogRecord {
            network: "libera".to_string(),
            target: "#rust".to_string(),
            timestamp_secs: ts,
            line: "0123456789abcdef".to_string(),
        }));
        assert!(writer.try_log(LogRecord {
            network: "libera".to_string(),
            target: "#rust".to_string(),
            timestamp_secs: ts,
            line: "second-line".to_string(),
        }));
        writer.shutdown();

        let target_dir = dir.join("libera").join("#rust");
        assert!(target_dir.join("2024-02-29.log").exists());
        assert!(target_dir.join("2024-02-29.log.1").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
