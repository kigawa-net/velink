//! Persistent bookmarks.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmarks {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<Bookmark>,
}

impl Default for Bookmarks {
    fn default() -> Self {
        Self {
            version: VERSION,
            entries: Vec::new(),
        }
    }
}

impl Bookmarks {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(bookmarks) if bookmarks.version == VERSION => bookmarks,
            _ => Self::default(),
        }
    }

    pub fn recent(&self, limit: usize) -> impl Iterator<Item = &Bookmark> {
        self.entries.iter().take(limit)
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.entries.iter().any(|entry| entry.url == url)
    }

    /// Add or remove a bookmark. Returns `true` when it was added.
    pub fn toggle(&mut self, title: &str, url: &str) -> bool {
        let url = url.trim();
        if url.is_empty() || url == "about:blank" || url == "velink://start" {
            return false;
        }
        if self.is_bookmarked(url) {
            self.entries.retain(|entry| entry.url != url);
            return false;
        }
        self.version = VERSION;
        self.entries.insert(
            0,
            Bookmark {
                title: title.trim().to_owned(),
                url: url.to_owned(),
                created_at: unix_time(),
            },
        );
        true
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
    config_directory().join("bookmarks.json")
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
    fn toggling_adds_then_removes() {
        let mut bookmarks = Bookmarks::default();
        assert!(bookmarks.toggle("Example", "https://example.com"));
        assert!(bookmarks.is_bookmarked("https://example.com"));
        assert!(!bookmarks.toggle("Example", "https://example.com"));
        assert!(!bookmarks.is_bookmarked("https://example.com"));
    }

    #[test]
    fn new_bookmarks_are_first() {
        let mut bookmarks = Bookmarks::default();
        bookmarks.toggle("A", "https://a.example");
        bookmarks.toggle("B", "https://b.example");
        assert_eq!(bookmarks.entries[0].url, "https://b.example");
    }

    #[test]
    fn special_pages_are_ignored() {
        let mut bookmarks = Bookmarks::default();
        assert!(!bookmarks.toggle("Start", "velink://start"));
        assert!(!bookmarks.toggle("Blank", "about:blank"));
        assert!(bookmarks.entries.is_empty());
    }

    #[test]
    fn save_and_load_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("bookmarks.json");
        let mut bookmarks = Bookmarks::default();
        bookmarks.toggle("Example", "https://example.com");
        bookmarks.save(&path).unwrap();
        assert_eq!(Bookmarks::load(&path), bookmarks);
    }

    #[test]
    fn corrupt_files_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("bookmarks.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(Bookmarks::load(&path).entries.is_empty());
    }
}
