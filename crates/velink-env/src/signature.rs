//! Cosign signature verification for pinned images.
//!
//! Signature requirements are declared per application in the manifest
//! (`spec.image.signatures`). Verification shells out to Cosign, so the
//! cryptography stays in the dedicated tool instead of this crate. A stub
//! binary via `VELINK_COSIGN_BIN` makes the whole path testable without a
//! registry.

use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Cosign binary. Override with `$VELINK_COSIGN_BIN` for tests.
pub fn cosign_binary() -> String {
    std::env::var("VELINK_COSIGN_BIN").unwrap_or_else(|_| "cosign".to_owned())
}

/// Whether Cosign can be executed at all.
pub fn cli_available() -> bool {
    cli_available_for(&cosign_binary())
}

pub fn cli_available_for(binary: &str) -> bool {
    let path = Path::new(binary);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|directory| directory.join(path).is_file()))
        .unwrap_or(false)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureRequirement {
    pub application: String,
    /// Fully pinned `repository@sha256:<hex>` image reference.
    pub image: String,
    /// Absolute key path, resolved inside the workspace root.
    pub key: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureOutcome {
    pub application: String,
    pub verified: bool,
    /// Cosign's stderr on failure, empty on success.
    pub detail: String,
}

#[derive(Debug)]
pub enum SignatureError {
    /// Cosign itself is not installed.
    Unavailable(String),
    /// The declared key path escapes the workspace or is not a file.
    InvalidKey {
        application: String,
        key: String,
    },
    /// Cosign ran but could not verify (also covers daemon/registry errors).
    /// The caller decides whether this is fatal; the detail is preserved.
    Unverified {
        application: String,
        detail: String,
    },
    Io(std::io::Error),
}

impl std::fmt::Display for SignatureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(binary) => write!(
                f,
                "{binary} is not installed; set VELINK_COSIGN_BIN or install Cosign"
            ),
            Self::InvalidKey { application, key } => write!(
                f,
                "{application}: signature key {key:?} must be a file inside the workspace"
            ),
            Self::Unverified {
                application,
                detail,
            } => {
                write!(f, "{application}: signature verification failed: {detail}")
            }
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SignatureError {}

/// Resolve a declared key path against the workspace root, refusing anything
/// that escapes it.
pub fn resolve_key(root: &Path, key: &str) -> Option<PathBuf> {
    let relative = Path::new(key);
    if relative.is_absolute() || key.is_empty() {
        return None;
    }
    if relative
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return None;
    }
    let joined = root.join(relative);
    joined.is_file().then_some(joined)
}

/// Run `cosign verify --key <key> <image>`. Transient `ETXTBSY` exec
/// failures under parallel spawn load are retried; anything else returns
/// immediately.
pub fn verify_one(binary: &str, key: &Path, image: &str) -> Result<(), SignatureError> {
    let mut tries = 0;
    let output = loop {
        let mut command = std::process::Command::new(binary);
        command
            .arg("verify")
            .arg("--key")
            .arg(key)
            .arg(image)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::null());
        match command.output() {
            Err(error) if error.raw_os_error() == Some(26) && tries < 5 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(SignatureError::Io(error)),
            Ok(output) => break output,
        }
    };
    if output.status.success() {
        Ok(())
    } else {
        Err(SignatureError::Unverified {
            application: String::new(),
            detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stub_cosign(exit: i32, stderr: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("cosign-stub");
        let log = directory.path().join("calls.log");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\nprintf '%s' '{stderr}' >&2\nexit {exit}\n",
                log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::File::open(&stub).unwrap().sync_all().unwrap();
        (directory, stub, log)
    }

    #[test]
    fn successful_verification_passes_arguments_through() {
        let (_directory, stub, log) = stub_cosign(0, "");
        verify_one(
            &stub.to_string_lossy(),
            Path::new("/workspace/keys/app.pub"),
            "example.com/app@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        )
        .unwrap();
        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(recorded.contains("verify"), "{recorded}");
        assert!(recorded.contains("/workspace/keys/app.pub"), "{recorded}");
    }

    #[test]
    fn failing_verification_preserves_the_detail() {
        let (_directory, stub, _log) = stub_cosign(1, "no matching signatures");
        let result = verify_one(
            &stub.to_string_lossy(),
            Path::new("/k.pub"),
            "img@sha256:abc",
        );
        match result {
            Err(SignatureError::Unverified { detail, .. }) => {
                assert!(detail.contains("no matching signatures"), "{detail}")
            }
            other => panic!("expected unverified, got {other:?}"),
        }
    }

    #[test]
    fn missing_binary_is_an_io_error_not_a_verdict() {
        let result = verify_one("/nonexistent-cosign", Path::new("/k.pub"), "img");
        assert!(matches!(result, Err(SignatureError::Io(_))));
    }

    #[test]
    fn key_paths_must_stay_inside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("keys")).unwrap();
        std::fs::write(root.path().join("keys/app.pub"), "k").unwrap();
        assert!(resolve_key(root.path(), "keys/app.pub").is_some());
        assert!(resolve_key(root.path(), "/etc/passwd").is_none());
        assert!(resolve_key(root.path(), "../outside.pub").is_none());
        assert!(resolve_key(root.path(), "").is_none());
        assert!(resolve_key(root.path(), "keys/missing.pub").is_none());
    }

    #[test]
    fn availability_follows_the_binary() {
        assert!(!cli_available_for("/nonexistent-cosign-xyz"));
    }
}
