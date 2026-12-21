//! OS-specific and XDG directory resolution for `zirc`.

use std::path::{Path, PathBuf};

use crate::StorePaths;

impl StorePaths {
    /// Resolves platform-standard directories using environment variables.
    ///
    /// - Linux: `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_STATE_HOME`
    /// - macOS: `~/Library/Application Support/zirc` and `~/Library/Caches/zirc`
    /// - Windows: `%APPDATA%\zirc` and `%LOCALAPPDATA%\zirc`
    #[must_use]
    pub fn resolve() -> Self {
        Self::resolve_from_env(|key| std::env::var_os(key).map(PathBuf::from))
    }

    /// Resolves all directories under a single override base directory
    /// (useful for `--config-dir` and isolated tests).
    #[must_use]
    pub fn from_base_dir(base: impl AsRef<Path>) -> Self {
        let base = base.as_ref();
        Self {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
            cache_dir: base.join("cache"),
            state_dir: base.join("state"),
        }
    }

    /// Default path to the main configuration file (`config.conf`).
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.conf")
    }

    /// Default path to the persisted UI state file (`state_dir/ui-state.conf`).
    #[must_use]
    pub fn ui_state_file(&self) -> PathBuf {
        self.state_dir.join("ui-state.conf")
    }

    /// Default directory for chat log files.
    #[must_use]
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// Internal resolver accepting an environment lookup function for deterministic testing.
    #[must_use]
    pub fn resolve_from_env<F>(get_var: F) -> Self
    where
        F: Fn(&str) -> Option<PathBuf>,
    {
        let non_empty = |key: &str| get_var(key).filter(|p| !p.as_os_str().is_empty());

        #[cfg(target_os = "windows")]
        {
            let app_data = non_empty("APPDATA")
                .or_else(|| non_empty("USERPROFILE").map(|h| h.join("AppData").join("Roaming")))
                .unwrap_or_else(|| PathBuf::from("."));
            let local_app_data = non_empty("LOCALAPPDATA")
                .or_else(|| non_empty("USERPROFILE").map(|h| h.join("AppData").join("Local")))
                .unwrap_or_else(|| app_data.clone());
            Self {
                config_dir: app_data.join("zirc"),
                data_dir: local_app_data.join("zirc"),
                cache_dir: local_app_data.join("zirc").join("cache"),
                state_dir: local_app_data.join("zirc").join("state"),
            }
        }

        #[cfg(target_os = "macos")]
        {
            let home = non_empty("HOME").unwrap_or_else(|| PathBuf::from("."));
            let app_support = home
                .join("Library")
                .join("Application Support")
                .join("zirc");
            let caches = home.join("Library").join("Caches").join("zirc");
            Self {
                config_dir: app_support.clone(),
                data_dir: app_support.clone(),
                cache_dir: caches,
                state_dir: app_support.join("state"),
            }
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let home = non_empty("HOME").unwrap_or_else(|| PathBuf::from("."));
            let config_base = non_empty("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
            let data_base =
                non_empty("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"));
            let cache_base = non_empty("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));
            let state_base =
                non_empty("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local").join("state"));
            Self {
                config_dir: config_base.join("zirc"),
                data_dir: data_base.join("zirc"),
                cache_dir: cache_base.join("zirc"),
                state_dir: state_base.join("zirc"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_base_dir_puts_all_dirs_under_base() {
        let paths = StorePaths::from_base_dir("/tmp/custom-zirc");
        assert_eq!(paths.config_dir, PathBuf::from("/tmp/custom-zirc/config"));
        assert_eq!(paths.data_dir, PathBuf::from("/tmp/custom-zirc/data"));
        assert_eq!(paths.cache_dir, PathBuf::from("/tmp/custom-zirc/cache"));
        assert_eq!(paths.state_dir, PathBuf::from("/tmp/custom-zirc/state"));
        assert_eq!(
            paths.config_file(),
            PathBuf::from("/tmp/custom-zirc/config/config.conf")
        );
        assert_eq!(
            paths.ui_state_file(),
            PathBuf::from("/tmp/custom-zirc/state/ui-state.conf")
        );
        assert_eq!(
            paths.logs_dir(),
            PathBuf::from("/tmp/custom-zirc/data/logs")
        );
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    #[test]
    fn xdg_vars_override_home_defaults() {
        let paths = StorePaths::resolve_from_env(|key| match key {
            "HOME" => Some(PathBuf::from("/home/alice")),
            "XDG_CONFIG_HOME" => Some(PathBuf::from("/custom/cfg")),
            "XDG_DATA_HOME" => Some(PathBuf::from("/custom/data")),
            "XDG_CACHE_HOME" => Some(PathBuf::from("/custom/cache")),
            "XDG_STATE_HOME" => Some(PathBuf::from("/custom/state")),
            _ => None,
        });
        assert_eq!(paths.config_dir, PathBuf::from("/custom/cfg/zirc"));
        assert_eq!(paths.data_dir, PathBuf::from("/custom/data/zirc"));
        assert_eq!(paths.cache_dir, PathBuf::from("/custom/cache/zirc"));
        assert_eq!(paths.state_dir, PathBuf::from("/custom/state/zirc"));
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    #[test]
    fn xdg_falls_back_to_home_when_unset() {
        let paths = StorePaths::resolve_from_env(|key| match key {
            "HOME" => Some(PathBuf::from("/home/bob")),
            _ => None,
        });
        assert_eq!(paths.config_dir, PathBuf::from("/home/bob/.config/zirc"));
        assert_eq!(paths.data_dir, PathBuf::from("/home/bob/.local/share/zirc"));
        assert_eq!(paths.cache_dir, PathBuf::from("/home/bob/.cache/zirc"));
        assert_eq!(
            paths.state_dir,
            PathBuf::from("/home/bob/.local/state/zirc")
        );
    }
}
