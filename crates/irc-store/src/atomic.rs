//! Atomic file writes with optional restrictive Unix permissions (`0600`).

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::StoreError;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `bytes` to `path` by writing to a sibling temporary file,
/// flushing it with `sync_all()`, optionally restricting permissions to `0600` on Unix,
/// renaming it into place, and best-effort fsyncing the parent directory on Unix.
pub fn write_atomic(
    path: &Path,
    bytes: &[u8],
    restrict_permissions: bool,
) -> Result<(), StoreError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let temp_path = unique_temp_path(parent, path);

    let write_result = (|| -> Result<(), StoreError> {
        let mut file = create_temp_file(&temp_path, restrict_permissions)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);

        #[cfg(unix)]
        if restrict_permissions {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&temp_path, perms)?;
        }

        fs::rename(&temp_path, path)?;
        sync_parent_dir(parent);
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }

    write_result
}

fn unique_temp_path(parent: &Path, target: &Path) -> PathBuf {
    let pid = std::process::id();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("zirc");
    parent.join(format!(".{base_name}.{pid}.{seq}.tmp"))
}

fn create_temp_file(path: &Path, restrict_permissions: bool) -> Result<File, StoreError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);

    #[cfg(unix)]
    if restrict_permissions {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    #[cfg(not(unix))]
    let _ = restrict_permissions;

    Ok(opts.open(path)?)
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}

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
            "zirc_atomic_test_{name}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn write_atomic_creates_and_replaces_file() {
        let dir = test_dir("replace");
        let path = dir.join("config.txt");

        write_atomic(&path, b"first version\n", false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first version\n");

        write_atomic(&path, b"second version\n", false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second version\n");

        // No stray temp files should remain.
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().filter_map(Result::ok).collect();
        assert_eq!(entries.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_restricts_permissions_to_0600() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("perms");
        let path = dir.join("secret.conf");

        write_atomic(&path, b"secret=1\n", true).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let _ = fs::remove_dir_all(&dir);
    }
}
