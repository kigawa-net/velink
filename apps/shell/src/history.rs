//! Persistent URL history.
//!
//! External browsers own their internal history; Velink records the URLs it
//! opens or navigates to so they can be reopened from the command palette.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const MAX_ENTRIES: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub visited_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct History {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            version: VERSION,
            entries: Vec::new(),
        }
    }
}

impl History {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(history) if history.version == VERSION => history,
            _ => Self::default(),
        }
    }

    pub fn recent(&self, limit: usize) -> impl Iterator<Item = &Entry> {
        self.entries.iter().take(limit)
    }

    pub fn record(&mut self, title: &str, url: &str) {
        let url = url.trim();
        if url.is_empty() || url == "about:blank" || url == "velink://start" {
            return;
        }
        self.version = VERSION;
        self.entries.retain(|entry| entry.url != url);
        self.entries.insert(
            0,
            Entry {
                title: title.trim().to_owned(),
                url: url.to_owned(),
                visited_at: unix_time(),
            },
        );
        self.entries.truncate(MAX_ENTRIES);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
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
}

pub fn path() -> PathBuf {
    config_directory().join("history.json")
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

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_deduplicates_and_moves_to_front() {
        let mut history = History::default();
        history.record("A", "https://a.example");
        history.record("B", "https://b.example");
        history.record("A again", "https://a.example");
        assert_eq!(history.entries.len(), 2);
        assert_eq!(history.entries[0].title, "A again");
        assert_eq!(history.entries[1].url, "https://b.example");
    }

    #[test]
    fn special_pages_are_not_recorded() {
        let mut history = History::default();
        history.record("Start", "velink://start");
        history.record("Blank", "about:blank");
        assert!(history.entries.is_empty());
    }

    #[test]
    fn entries_are_capped() {
        let mut history = History::default();
        for index in 0..(MAX_ENTRIES + 10) {
            history.record("Page", &format!("https://example.com/{index}"));
        }
        assert_eq!(history.entries.len(), MAX_ENTRIES);
        assert_eq!(
            history.entries[0].url,
            format!("https://example.com/{}", MAX_ENTRIES + 9)
        );
    }

    #[test]
    fn save_and_load_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.json");
        let mut history = History::default();
        history.record("Example", "https://example.com");
        history.save(&path).unwrap();
        assert_eq!(History::load(&path), history);
    }

    #[test]
    fn corrupt_files_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(History::load(&path).entries.is_empty());
    }
}
