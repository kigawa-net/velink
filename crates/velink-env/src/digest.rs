//! SHA-256 digests for manifests, configuration directories and data.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};
use walkdir::WalkDir;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{}", hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

pub fn validate_digest(digest: &str) -> bool {
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn empty_digest() -> String {
    sha256_hex(&[])
}

pub fn digest_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("sha256:{}", hex(&hasher.finalize())))
}

/// Digest a directory tree by hashing `(relative path, file bytes)` in sorted
/// order. Returns `None` when the directory does not exist or contains no files,
/// so creating empty storage directories does not change the digest.
pub fn digest_dir(path: &Path) -> io::Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    if !path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", path.display()),
        ));
    }

    let mut files = Vec::new();
    for entry in WalkDir::new(path).follow_links(false) {
        let entry = entry.map_err(io::Error::other)?;
        if entry.file_type().is_file() {
            let relative = entry
                .path()
                .strip_prefix(path)
                .map_err(io::Error::other)?
                .to_string_lossy()
                .into_owned();
            files.push((relative, entry.path().to_path_buf()));
        }
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    // An empty directory carries no information and is treated like a
    // missing one, so `apply` (which creates the directories) does not
    // invalidate a lockfile taken before it.
    if files.is_empty() {
        return Ok(None);
    }

    let mut hasher = Sha256::new();
    hasher.update(b"velink-dir-v1\0");
    for (relative, file) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0_u8]);
        let bytes = fs::read(file)?;
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(&bytes);
    }
    Ok(Some(format!("sha256:{}", hex(&hasher.finalize()))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_digest_is_the_sha256_of_empty_input() {
        assert_eq!(
            empty_digest(),
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn digest_format_is_checked() {
        assert!(validate_digest(&empty_digest()));
        assert!(validate_digest(&format!("sha256:{}", "A".repeat(64))));
        assert!(!validate_digest("sha256:abc"));
        assert!(!validate_digest("md5:abc"));
        assert!(!validate_digest(&format!("sha256:{}", "g".repeat(64))));
    }

    #[test]
    fn directory_digest_is_order_independent_but_content_sensitive() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("nested")).unwrap();
        fs::write(root.path().join("b.txt"), "b").unwrap();
        fs::write(root.path().join("nested/a.txt"), "a").unwrap();
        let first = digest_dir(root.path()).unwrap().unwrap();
        let second = digest_dir(root.path()).unwrap().unwrap();
        assert_eq!(first, second);

        fs::write(root.path().join("b.txt"), "changed").unwrap();
        let changed = digest_dir(root.path()).unwrap().unwrap();
        assert_ne!(first, changed);
    }

    #[test]
    fn missing_directory_has_no_digest() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(digest_dir(&root.path().join("missing")).unwrap(), None);
    }

    #[test]
    fn empty_directory_has_no_digest() {
        let root = tempfile::tempdir().unwrap();
        let empty = root.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(digest_dir(&empty).unwrap(), None);
    }
}
