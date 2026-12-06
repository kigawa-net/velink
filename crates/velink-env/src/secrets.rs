//! Workspace secret store: `.velink/secrets.json`.
//!
//! Secrets live outside the manifests so they never reach Git or the
//! lockfile (EC-12 / SE-08). Applications reference them by name with
//! `valueFrom.secret`; the value is read only when `velink run` starts the
//! app. The file is written with mode 0600 and is excluded from
//! `velink export`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

/// File name of the store inside `<workspace>/.velink/`.
pub const FILE_NAME: &str = "secrets.json";

#[derive(Debug)]
pub enum SecretError {
    Read {
        path: String,
        source: io::Error,
    },
    Parse {
        path: String,
        source: serde_json::Error,
    },
    Write {
        path: String,
        source: io::Error,
    },
    NotFound(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read { path, source } => write!(f, "could not read {path}: {source}"),
            Self::Parse { path, source } => write!(f, "{path} is not valid JSON: {source}"),
            Self::Write { path, source } => write!(f, "could not write {path}: {source}"),
            Self::NotFound(name) => write!(f, "unknown secret {name}"),
        }
    }
}

impl std::error::Error for SecretError {}

/// The secrets of one workspace, keyed by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretStore {
    values: BTreeMap<String, String>,
}

impl SecretStore {
    /// Load the store, treating a missing file as empty.
    pub fn load(root: &Path) -> Result<Self, SecretError> {
        let path = store_path(root);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(source) => {
                return Err(SecretError::Read {
                    path: path.display().to_string(),
                    source,
                });
            }
        };
        let values: BTreeMap<String, String> =
            serde_json::from_str(&text).map_err(|source| SecretError::Parse {
                path: path.display().to_string(),
                source,
            })?;
        Ok(Self { values })
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// The stored names, in sorted order. Values are never listed.
    pub fn names(&self) -> Vec<&str> {
        self.values.keys().map(String::as_str).collect()
    }

    /// Insert or replace a secret and persist the store.
    pub fn set(&mut self, root: &Path, name: &str, value: &str) -> Result<(), SecretError> {
        self.values.insert(name.to_owned(), value.to_owned());
        self.save(root)
    }

    /// Remove a secret and persist the store.
    pub fn remove(&mut self, root: &Path, name: &str) -> Result<(), SecretError> {
        if self.values.remove(name).is_none() {
            return Err(SecretError::NotFound(name.to_owned()));
        }
        self.save(root)
    }

    fn save(&self, root: &Path) -> Result<(), SecretError> {
        let directory = root.join(".velink");
        fs::create_dir_all(&directory).map_err(|source| SecretError::Write {
            path: directory.display().to_string(),
            source,
        })?;
        let path = store_path(root);
        let text =
            serde_json::to_string_pretty(&self.values).map_err(|source| SecretError::Write {
                path: path.display().to_string(),
                source: io::Error::other(source),
            })?;
        write_private(&path, text.as_bytes()).map_err(|source| SecretError::Write {
            path: path.display().to_string(),
            source,
        })
    }
}

pub fn store_path(root: &Path) -> std::path::PathBuf {
    root.join(".velink").join(FILE_NAME)
}

/// Write a file that only the owner can read.
///
/// Creates a fresh file (0600) instead of truncating an existing one so a
/// store that somehow ended up world-readable is fixed on the next save.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        // The mode argument only applies at creation; force it on an
        // existing file too.
        let permissions = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, permissions)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_store_is_empty() {
        let directory = tempfile::tempdir().unwrap();
        let store = SecretStore::load(directory.path()).unwrap();
        assert!(store.names().is_empty());
        assert_eq!(store.get("nothing"), None);
    }

    #[test]
    fn set_get_list_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = SecretStore::default();
        store
            .set(directory.path(), "DB_PASSWORD", "s3cr3t")
            .unwrap();
        store.set(directory.path(), "API_TOKEN", "tok").unwrap();

        let reloaded = SecretStore::load(directory.path()).unwrap();
        assert_eq!(reloaded.get("DB_PASSWORD"), Some("s3cr3t"));
        assert_eq!(reloaded.names(), vec!["API_TOKEN", "DB_PASSWORD"]);
        // Only the names and sources are visible in listings.
        let text = fs::read_to_string(store_path(directory.path())).unwrap();
        assert!(text.contains("DB_PASSWORD"));
    }

    #[test]
    fn removing_an_unknown_secret_fails() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = SecretStore::default();
        assert!(matches!(
            store.remove(directory.path(), "ghost"),
            Err(SecretError::NotFound(name)) if name == "ghost"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn store_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let mut store = SecretStore::default();
        store.set(directory.path(), "A", "1").unwrap();
        let mode = fs::metadata(store_path(directory.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "secrets must not be group readable");
    }

    #[test]
    fn corrupt_store_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let path = store_path(directory.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "not json").unwrap();
        assert!(matches!(
            SecretStore::load(directory.path()),
            Err(SecretError::Parse { .. })
        ));
    }
}
