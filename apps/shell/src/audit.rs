//! Append-only audit log.
//!
//! URLs and action names are logged; clipboard contents and credentials are
//! never written.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

const MAX_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Serialize)]
struct Entry<'a> {
    timestamp: u64,
    event: &'a str,
    detail: &'a str,
}

pub struct AuditLog {
    path: PathBuf,
}

impl AuditLog {
    pub fn new() -> Self {
        Self { path: path() }
    }

    #[cfg(test)]
    fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn log(&self, event: &str, detail: &str) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::metadata(&self.path)
            .map(|metadata| metadata.len() > MAX_BYTES)
            .unwrap_or(false)
        {
            let _ = std::fs::rename(&self.path, self.path.with_extension("jsonl.1"));
        }
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        else {
            return;
        };
        let entry = Entry {
            timestamp: unix_time(),
            event,
            detail,
        };
        if let Ok(mut line) = serde_json::to_string(&entry) {
            line.push('\n');
            let _ = file.write_all(line.as_bytes());
        }
    }
}

pub fn path() -> PathBuf {
    if let Some(state) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(state).join("velink/audit.jsonl");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/state/velink/audit.jsonl");
    }
    std::env::temp_dir().join("velink-state/audit.jsonl")
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Test helper: parse every JSON line in a log file.
#[cfg(test)]
fn read_entries(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_one_json_line_per_event() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("audit.jsonl");
        let log = AuditLog::at(path.clone());
        log.log("browser_launch", "Firefox https://example.com");
        log.log("navigate", "https://example.com/next");
        let entries = read_entries(&path);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["event"], "browser_launch");
        assert_eq!(entries[1]["detail"], "https://example.com/next");
    }

    #[test]
    fn rotates_large_logs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("audit.jsonl");
        std::fs::write(&path, vec![b'x'; (MAX_BYTES + 1) as usize]).unwrap();
        let log = AuditLog::at(path.clone());
        log.log("runtime_start", "local");
        assert!(path.with_extension("jsonl.1").is_file());
        let entries = read_entries(&path);
        assert_eq!(entries.len(), 1);
    }
}
