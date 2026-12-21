//! Offline tests for chat log retention and non-blocking log writing.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use irc_store::{DEFAULT_MAX_LOG_BYTES, LogRecord, LogWriter, format_utc_date, prune_logs};

fn test_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "zirc_logging_test_{name}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn days_ago_date(days: u64) -> String {
    format_utc_date(now_secs().saturating_sub(days.saturating_mul(86_400)))
}

fn write_log(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create log parent dir");
    }
    fs::write(path, content).expect("write log fixture");
}

#[test]
fn prune_logs_removes_old_and_keeps_recent_plus_rotated() {
    let dir = test_dir("prune");
    let target = dir.join("libera").join("#rust");
    let old_date = days_ago_date(30);
    let recent_date = days_ago_date(1);
    let old_file = target.join(format!("{old_date}.log"));
    let old_rotated = target.join(format!("{old_date}.log.1"));
    let recent_file = target.join(format!("{recent_date}.log"));
    let recent_rotated = target.join(format!("{recent_date}.log.2"));
    write_log(&old_file, "old\n");
    write_log(&old_rotated, "old rotated\n");
    write_log(&recent_file, "recent\n");
    write_log(&recent_rotated, "recent rotated\n");

    let other_network = dir.join("oftc").join("alice");
    let other_old = other_network.join(format!("{old_date}.log"));
    write_log(&other_old, "old dm\n");

    let removed = prune_logs(&dir, 7).expect("prune should succeed");
    assert_eq!(removed, 3);
    assert!(!old_file.exists());
    assert!(!old_rotated.exists());
    assert!(!other_old.exists());
    assert!(recent_file.exists());
    assert!(recent_rotated.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prune_logs_zero_retention_disables_pruning() {
    let dir = test_dir("unlimited");
    let old_file = dir
        .join("libera")
        .join("#rust")
        .join(format!("{}.log", days_ago_date(3_000)));
    write_log(&old_file, "ancient\n");

    let removed = prune_logs(&dir, 0).expect("zero retention should be a no-op");
    assert_eq!(removed, 0);
    assert!(old_file.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prune_logs_missing_directory_is_ok() {
    let dir = test_dir("missing");
    let removed = prune_logs(&dir, 30).expect("missing dir should not error");
    assert_eq!(removed, 0);
}

#[test]
fn prune_logs_only_touches_files_inside_logs_dir() {
    let dir = test_dir("scope");
    let logs = dir.join("logs");
    let outside = dir.join("outside.log");
    write_log(&outside, "keep\n");
    let old_inside = logs
        .join("libera")
        .join("#rust")
        .join(format!("{}.log", days_ago_date(90)));
    write_log(&old_inside, "old\n");

    let removed = prune_logs(&logs, 10).expect("prune should succeed");
    assert_eq!(removed, 1);
    assert!(!old_inside.exists());
    assert!(outside.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn log_writer_flood_is_non_blocking_and_accounts_for_dropped_records() {
    let dir = test_dir("flood");
    let writer = LogWriter::spawn(dir.clone(), 8, DEFAULT_MAX_LOG_BYTES).expect("spawn writer");

    let total = 50_000u64;
    let started = Instant::now();
    let mut accepted = 0u64;
    for seq in 0..total {
        let ok = writer.try_log(LogRecord {
            network: "libera".to_owned(),
            target: "#rust".to_owned(),
            timestamp_secs: 1_709_164_800,
            line: format!("2024-02-29T00:00:00Z <alice> flood message {seq}"),
        });
        if ok {
            accepted += 1;
        }
    }
    let elapsed = started.elapsed();
    let dropped = writer.dropped_count();

    assert_eq!(accepted + dropped, total);
    assert!(
        dropped > 0,
        "bounded queue should drop records during a tight flood"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "flooding the logger must not block the caller (took {elapsed:?})"
    );

    writer.shutdown();
    let _ = fs::remove_dir_all(&dir);
}
