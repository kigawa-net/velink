//! Pin container images that were registered without a digest.
//!
//! `spec.image.digest` is what makes a container application reproducible:
//! without it [`super::environment::Environment::resolve`] cannot name an
//! image and `velink run` refuses to start. `velink lock` (CLI and GUI)
//! resolves the missing digests through the container CLI, so the documented
//! "register, then Lock, then run" flow actually works.

/// Outcome of [`super::environment::Environment::pin_missing_images`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinReport {
    /// Applications whose manifest now carries `spec.image.digest`.
    pub pinned: Vec<String>,
    /// Applications that stayed unpinned: `(name, reason)`. Pinning is a
    /// convenience on top of locking, so a failing resolver must not abort
    /// the lock itself.
    pub failed: Vec<(String, String)>,
}

/// Insert or replace `spec.image.digest` in application manifest YAML.
///
/// Only the digest line changes: comments, key order and formatting in the
/// rest of the file stay byte-for-byte.
pub fn insert_image_digest(text: &str, digest: &str) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    // The `image:` mapping key. An Application manifest has no other one.
    let image_index = lines
        .iter()
        .position(|line| {
            line.trim_start()
                .strip_prefix("image:")
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' ') || rest.starts_with('{'))
        })
        .ok_or_else(|| "no spec.image block found; set spec.image.digest manually".to_owned())?;
    let image_indent = indent_of(lines[image_index]);
    let inline = lines[image_index].trim_start()["image:".len()..].trim();
    if !inline.is_empty() && inline != "{}" {
        return Err("spec.image is written inline; set spec.image.digest manually".to_owned());
    }

    // The block runs until the next key at the same or lower indent.
    let mut block_end = image_index + 1;
    while block_end < lines.len() {
        let line = lines[block_end];
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            block_end += 1;
        } else if indent_of(line) > image_indent {
            block_end += 1;
        } else {
            break;
        }
    }
    // Content lines of the block, in file order.
    let content: Vec<usize> = (image_index + 1..block_end)
        .filter(|index| {
            let line = lines[*index];
            !line.trim().is_empty() && !line.trim_start().starts_with('#')
        })
        .collect();

    let mut updated: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    if let Some(index) = content
        .iter()
        .find(|index| lines[**index].trim_start().starts_with("digest:"))
    {
        let indent = " ".repeat(indent_of(lines[*index]));
        updated[*index] = format!("{indent}digest: {digest}{}", comment_suffix(lines[*index]));
    } else {
        // Insert after the last content line at a sibling's indent, or
        // right below `image:` when the block is empty.
        let (at, indent) = match content.first() {
            Some(first) => (
                content.last().unwrap() + 1,
                " ".repeat(indent_of(lines[*first])),
            ),
            None => (image_index + 1, " ".repeat(image_indent + 2)),
        };
        updated.insert(at, format!("{indent}digest: {digest}"));
    }

    let mut out = updated.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The trailing `# comment` of a line, kept when a digest is replaced.
fn comment_suffix(line: &str) -> String {
    match line.find('#') {
        Some(hash) => format!(" {}", &line[hash..]),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    const MANIFEST: &str = r#"apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: discord
spec:
  runtime:
    placement: local-container
  image:
    repository: harbor.kigawa.net/library/velink-discord
    # Pin a digest before `velink verify` can pass:
    # digest: sha256:<64 hex characters>
  command: []
"#;

    #[test]
    fn inserts_a_digest_below_the_repository() {
        let out = insert_image_digest(MANIFEST, DIGEST).unwrap();
        assert!(out.contains(&format!(
            "    repository: harbor.kigawa.net/library/velink-discord\n    digest: {DIGEST}\n"
        )));
        // Comments and everything else stay untouched.
        assert!(out.contains("# Pin a digest before"));
        assert!(out.starts_with("apiVersion: velink.io/v1alpha1"));
        assert!(out.ends_with("  command: []\n"));
    }

    #[test]
    fn replaces_an_existing_digest_and_keeps_its_comment() {
        let text = MANIFEST.replace(
            "    # digest: sha256:<64 hex characters>",
            &format!("    digest: sha256:{0} # pinned\n", "a".repeat(64)),
        );
        let out = insert_image_digest(&text, DIGEST).unwrap();
        assert!(out.contains(&format!("    digest: {DIGEST} # pinned\n")));
        assert!(!out.contains(&format!("sha256:{}", "a".repeat(64))));
        assert_eq!(out.matches("digest:").count(), 1);
    }

    #[test]
    fn inserts_into_an_empty_image_block() {
        let text = "spec:\n  image:\n  display:\n    mode: vnc\n";
        let out = insert_image_digest(text, DIGEST).unwrap();
        assert!(out.contains(&format!("  image:\n    digest: {DIGEST}\n  display:")));
    }

    #[test]
    fn refuses_manifests_without_an_image_block() {
        let error = insert_image_digest("kind: Application\n", DIGEST).unwrap_err();
        assert!(error.contains("no spec.image"), "unexpected: {error}");
    }
}
