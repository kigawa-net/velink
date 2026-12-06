//! User settings.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::navigation::SearchEngine;
use crate::shortcuts;

pub const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub firefox_bin: Option<String>,
    #[serde(default)]
    pub chromium_bin: Option<String>,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default)]
    pub search_engine: SearchEngine,
    /// Shortcut overrides keyed by action id. Missing or invalid entries
    /// fall back to the defaults in [`crate::shortcuts`].
    #[serde(default)]
    pub shortcuts: std::collections::BTreeMap<String, String>,
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(settings) if settings.version == VERSION => settings.normalized(),
            _ => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        std::fs::write(&temporary, json)?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    }

    pub fn normalized(mut self) -> Self {
        self.version = VERSION;
        self.firefox_bin = normalize(self.firefox_bin);
        self.chromium_bin = normalize(self.chromium_bin);
        self.shortcuts = shortcuts::sanitize(&self.shortcuts);
        self
    }
}

fn normalize(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim().to_owned();
        (!value.is_empty()).then_some(value)
    })
}

pub fn path() -> PathBuf {
    config_directory().join("settings.json")
}

fn config_directory() -> PathBuf {
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(config).join("velink");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config/velink");
    }
    std::env::temp_dir().join("velink")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let settings = Settings {
            version: VERSION,
            firefox_bin: Some("/opt/firefox/firefox".into()),
            chromium_bin: None,
            theme: Theme::Light,
            search_engine: SearchEngine::Google,
            shortcuts: Default::default(),
        };
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
    }

    #[test]
    fn blank_paths_are_normalized_away() {
        let settings = Settings {
            version: VERSION,
            firefox_bin: Some("   ".into()),
            chromium_bin: Some(" /usr/bin/google-chrome ".into()),
            theme: Theme::Dark,
            search_engine: SearchEngine::DuckDuckGo,
            shortcuts: Default::default(),
        }
        .normalized();
        assert_eq!(settings.firefox_bin, None);
        assert_eq!(
            settings.chromium_bin.as_deref(),
            Some("/usr/bin/google-chrome")
        );
    }

    #[test]
    fn corrupt_files_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }
}
