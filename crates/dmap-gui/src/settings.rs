//! Persistent user preferences stored in a local JSON configuration file.
//!
//! Location:
//! - Windows: `%APPDATA%\dmap\settings.json`
//! - macOS: `~/Library/Application Support/dmap/settings.json`
//! - Linux / Unix: `$XDG_CONFIG_HOME/dmap/settings.json` or `~/.config/dmap/settings.json`

use std::path::PathBuf;

use dmap_core::{SizeMetric, SizeUnit};
use dmap_treemap::{CushionParams, TreemapPalettePreset};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::colors::ThemeMode;

/// All user-customizable preferences persisted across application restarts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme_mode: ThemeMode,
    pub size_unit: SizeUnit,
    pub size_metric: SizeMetric,
    pub palette_preset: TreemapPalettePreset,
    pub cushion_params: CushionParams,
    pub exclude_patterns: Vec<String>,
    pub show_free_space: bool,
    pub show_unknown_space: bool,
    /// Check GitHub Releases for a newer version when the app starts.
    pub check_updates_on_startup: bool,
    /// Release version the user chose to skip in the update banner.
    pub skipped_update_version: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::System,
            size_unit: SizeUnit::BinaryIec,
            size_metric: SizeMetric::Allocated,
            palette_preset: TreemapPalettePreset::Default,
            cushion_params: CushionParams::default(),
            exclude_patterns: Vec::new(),
            show_free_space: false,
            show_unknown_space: false,
            check_updates_on_startup: true,
            skipped_update_version: None,
        }
    }
}

impl AppSettings {
    /// Returns the OS-appropriate configuration file path for `settings.json`.
    pub fn config_path() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .map(|dir| dir.join("dmap").join("settings.json"))
        }
        #[cfg(target_os = "macos")]
        {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join("Library").join("Application Support").join("dmap").join("settings.json"))
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
                && !xdg.is_empty()
            {
                return Some(PathBuf::from(xdg).join("dmap").join("settings.json"));
            }
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".config").join("dmap").join("settings.json"))
        }
    }

    /// Loads persisted settings from disk, falling back cleanly to defaults if missing or invalid.
    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "Failed to parse settings.json; using defaults");
                Self::default()
            }
        }
    }

    /// Saves settings atomically to disk.
    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = Self::config_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        if let Err(err) = std::fs::rename(&tmp, &path) {
            if path.exists() {
                let _ = std::fs::remove_file(&path);
                std::fs::rename(&tmp, &path)?;
            } else {
                let _ = std::fs::remove_file(&tmp);
                return Err(err);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_settings_json() {
        let s = AppSettings {
            theme_mode: ThemeMode::Light,
            size_unit: SizeUnit::WindowsBinary,
            size_metric: SizeMetric::Logical,
            palette_preset: TreemapPalettePreset::ColorblindSafe,
            exclude_patterns: vec!["node_modules".into(), "*.tmp".into()],
            show_free_space: true,
            ..AppSettings::default()
        };
        let json = serde_json::to_string_pretty(&s).unwrap();
        let parsed: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, s);
    }
}
