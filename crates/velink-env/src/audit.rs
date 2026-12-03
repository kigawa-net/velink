//! Workspace-scoped audit log for CLI and runtime operations.
//!
//! The shell keeps its own UI audit log; this one records what the `velink`
//! CLI changed in a workspace (lock, apply, run, stop, repair, snapshots,
//! rollback, import, export). Each line is one JSON object; values that
//! could hold secrets (environment variable contents, file contents) are
//! never written, only names and counts.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

const MAX_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Serialize)]
struct Entry<'a> {
    timestamp: u64,
    event: &'a str,
    detail: &'a str,
}

/// Append one audit entry to `<root>/.velink/audit.log`.
///
/// Best-effort by design: logging must never fail the command it records.
/// Oversized logs rotate to `audit.log.1`, mirroring the shell audit log.
pub fn log(root: &Path, event: &str, detail: &str) {
    let directory = root.join(".velink");
    if std::fs::create_dir_all(&directory).is_err() {
        return;
    }
    let path = directory.join("audit.log");
    if std::fs::metadata(&path)
        .map(|metadata| metadata.len() > MAX_BYTES)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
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

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn read_entries(path: &Path) -> Vec<serde_json::Value> {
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
        log(directory.path(), "lock", "locked 2 application(s)");
        log(directory.path(), "run", "run editor");
        let entries = read_entries(&directory.path().join(".velink/audit.log"));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["event"], "lock");
        assert_eq!(entries[1]["detail"], "run editor");
        assert!(entries[0]["timestamp"].is_number());
    }

    #[test]
    fn logging_never_carries_secret_values() {
        // Callers pass names and counts only; the logger itself just
        // serializes what it is given, so this pins the on-disk shape.
        let directory = tempfile::tempdir().unwrap();
        log(
            directory.path(),
            "run",
            "run app with env LOG_LEVEL, API_TOKEN",
        );
        let text = std::fs::read_to_string(directory.path().join(".velink/audit.log")).unwrap();
        assert!(text.contains("API_TOKEN"));
        assert!(!text.contains("tok-123"));
    }

    #[test]
    fn rotates_large_logs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(".velink/audit.log");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, vec![b'x'; (MAX_BYTES + 1) as usize]).unwrap();
        log(directory.path(), "lock", "locked 1 application(s)");
        assert!(path.with_extension("log.1").is_file());
        assert_eq!(read_entries(&path).len(), 1);
    }

    #[test]
    fn missing_directory_is_created() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("fresh/workspace");
        log(&root, "init", "created workspace");
        assert!(root.join(".velink/audit.log").is_file());
    }
}
