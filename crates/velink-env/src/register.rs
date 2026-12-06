//! Register a new application in a workspace: write
//! `applications/<name>.yaml` and add its `- ref:` to `workspace.yaml`.
//!
//! UI-independent so the CLI, the desktop browser window and a future
//! reconciliation engine share the same behavior.

use std::{
    fs,
    path::{Path, PathBuf},
};

use super::environment::EnvError;
use super::manifest::{
    API_VERSION, AppRef, ApplicationManifest, ApplicationSpec, ImageSpec, Metadata, RuntimeSpec,
    StorageSpec, WorkspaceManifest,
};

/// What kind of application to register.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewAppKind {
    /// Host browser (`local-native` placement). The engine is `firefox` or
    /// `chromium`; the URL must start with `http://` or `https://`.
    Browser { browser: String, url: String },
    /// OCI container (`local-container` placement). The repository may omit
    /// the digest; `velink lock` pins it afterwards. `vnc_port` marks a
    /// containerized desktop app: the image serves VNC on that port, which is
    /// published to 127.0.0.1 so the viewer can connect with `vnc://`.
    Container {
        image: String,
        command: Vec<String>,
        vnc_port: Option<u16>,
    },
}

/// A registration request: the application name plus its kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewApplication {
    pub name: String,
    pub kind: NewAppKind,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.chars().any(|c| {
            c == '/'
                || c == '\\'
                || c.is_control()
                || matches!(c, '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
}

fn validate(app: &NewApplication) -> Result<(), EnvError> {
    let name = app.name.trim();
    if !valid_name(name) {
        return Err(EnvError::Invalid(format!(
            "invalid application name {name:?}: use letters, digits, dots, dashes or underscores"
        )));
    }
    match &app.kind {
        NewAppKind::Browser { browser, url } => {
            let engine = browser.to_ascii_lowercase();
            if engine != "firefox" && engine != "chromium" {
                return Err(EnvError::Invalid(format!(
                    "unknown browser {browser:?} (use firefox or chromium)"
                )));
            }
            let url = url.trim();
            if !(url.starts_with("http://") || url.starts_with("https://"))
                || url.len() <= "https://".len()
            {
                return Err(EnvError::Invalid(format!(
                    "invalid URL {url:?}: use http:// or https://"
                )));
            }
        }
        NewAppKind::Container { image, .. } => {
            if image.trim().is_empty() {
                return Err(EnvError::Invalid(
                    "image repository must not be empty".into(),
                ));
            }
        }
    }
    Ok(())
}

fn build_manifest(app: &NewApplication) -> ApplicationManifest {
    let name = app.name.trim().to_owned();
    let mut spec = ApplicationSpec::default();
    match &app.kind {
        NewAppKind::Browser { browser, url } => {
            spec.runtime = RuntimeSpec {
                placement: "local-native".into(),
                read_only_root_filesystem: false,
                remote: None,
            };
            spec.browser = Some(browser.to_ascii_lowercase());
            spec.url = Some(url.trim().to_owned());
        }
        NewAppKind::Container {
            image,
            command,
            vnc_port,
        } => {
            spec.runtime = RuntimeSpec {
                placement: "local-container".into(),
                read_only_root_filesystem: false,
                remote: None,
            };
            spec.image = Some(ImageSpec {
                repository: image.trim().to_owned(),
                digest: None,
                signatures: Vec::new(),
            });
            spec.command = command
                .iter()
                .map(|part| part.trim())
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect();
            // A desktop app needs outbound network (its VNC server is
            // reached through the loopback-only published port) and a
            // declared VNC address so the viewer can connect to it.
            // Bridge keeps the port mapping working on Docker Desktop,
            // where `--network=host` discards published ports.
            if let Some(port) = vnc_port {
                spec.permissions.network = "bridge".into();
                spec.display.mode = "vnc".into();
                spec.url = Some(format!("vnc://127.0.0.1:{port}"));
                // Desktop-app images keep user data (login state, settings)
                // under `/home/velink`, which their HOME points at; persist
                // it so the app survives container removal.
                spec.storage.push(StorageSpec {
                    name: "home".into(),
                    mount_path: "/home/velink".into(),
                    storage_type: "persistent".into(),
                });
            }
        }
    }
    ApplicationManifest {
        api_version: API_VERSION.into(),
        kind: "Application".into(),
        metadata: Metadata { name },
        spec,
    }
}

/// Insert `- ref: <reference>` into workspace YAML, preserving comments and
/// layout. Returns `None` when the reference is already listed or when there
/// is no `- ref:` list to extend (the caller then falls back to rewriting
/// the parsed manifest).
fn insert_ref(text: &str, reference: &str) -> Option<String> {
    let mut last: Option<(usize, String)> = None;
    let mut already = false;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("- ref:") {
            let current = rest.trim().trim_matches('"').trim().to_owned();
            if current == reference {
                already = true;
            }
            let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
            last = Some((index, indent));
        }
    }
    if already {
        return None;
    }
    let (index, indent) = last?;
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    lines.insert(index + 1, format!("{indent}- ref: {reference}"));
    let mut out = lines.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
}

/// Register `app` in the workspace at `root`. Writes
/// `applications/<name>.yaml`, adds its `- ref:` to `workspace.yaml` and
/// verifies the result loads. Returns the manifest path.
pub fn register_application(root: &Path, app: &NewApplication) -> Result<PathBuf, EnvError> {
    validate(app)?;
    let name = app.name.trim().to_owned();
    let workspace_path = root.join("workspace.yaml");
    if !workspace_path.is_file() {
        return Err(EnvError::NotFound(format!(
            "no workspace.yaml in {}: pick a workspace folder first",
            root.display()
        )));
    }
    let relative = format!("applications/{name}.yaml");
    let manifest_path = root.join(&relative);
    if manifest_path.exists() {
        return Err(EnvError::Invalid(format!("{relative} already exists")));
    }
    // Fail early on duplicates instead of writing an unloadable workspace.
    if let Ok(text) = fs::read_to_string(&workspace_path) {
        let parsed: Result<WorkspaceManifest, _> = serde_yaml::from_str(&text);
        if let Ok(workspace) = parsed {
            if workspace
                .spec
                .applications
                .iter()
                .any(|item| item.reference == relative)
            {
                return Err(EnvError::Invalid(format!(
                    "{name} is already registered in workspace.yaml"
                )));
            }
        }
    }

    let manifest = build_manifest(app);
    let text =
        serde_yaml::to_string(&manifest).map_err(|error| EnvError::Invalid(error.to_string()))?;
    if let Some(parent) = manifest_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&manifest_path, text)?;

    let previous = fs::read_to_string(&workspace_path)?;
    let updated = match insert_ref(&previous, &relative) {
        Some(text) => text,
        None => {
            let mut workspace: WorkspaceManifest =
                serde_yaml::from_str(&previous).map_err(|error| {
                    EnvError::Invalid(format!("could not parse workspace.yaml: {error}"))
                })?;
            workspace.spec.applications.push(AppRef {
                reference: relative.clone(),
            });
            serde_yaml::to_string(&workspace)
                .map_err(|error| EnvError::Invalid(error.to_string()))?
        }
    };
    fs::write(&workspace_path, &updated)?;

    // Confirm the edited workspace still loads; roll back on failure.
    if let Err(error) = super::environment::Environment::load(root) {
        let _ = fs::remove_file(&manifest_path);
        let _ = fs::write(&workspace_path, &previous);
        return Err(error);
    }
    Ok(manifest_path)
}

#[cfg(test)]
mod tests {
    use super::super::environment::Environment;
    use super::*;

    fn workspace_with_header(root: &Path, extra: &str) {
        fs::create_dir_all(root.join("applications")).unwrap();
        fs::write(
            root.join("workspace.yaml"),
            format!(
                "# keep this comment\napiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: ws\nspec:\n  applications:\n{extra}"
            ),
        )
        .unwrap();
    }

    #[test]
    fn registers_browser_and_container_apps() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        workspace_with_header(root, "    - ref: applications/term.yaml\n");
        fs::write(
            root.join("applications/term.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: term\nspec:\n  runtime:\n    placement: local-native\n  browser: firefox\n  url: https://example.com\n",
        )
        .unwrap();

        let path = register_application(
            root,
            &NewApplication {
                name: "docs".into(),
                kind: NewAppKind::Browser {
                    browser: "Firefox".into(),
                    url: "https://example.org/docs".into(),
                },
            },
        )
        .unwrap();
        assert_eq!(path, root.join("applications/docs.yaml"));

        let path = register_application(
            root,
            &NewApplication {
                name: "worker".into(),
                kind: NewAppKind::Container {
                    image: "docker.io/library/alpine".into(),
                    command: vec!["/bin/sh".into(), "-c".into(), "echo hi".into()],
                    vnc_port: None,
                },
            },
        )
        .unwrap();
        assert_eq!(path, root.join("applications/worker.yaml"));

        // Comments survive; refs are appended in order.
        let text = fs::read_to_string(root.join("workspace.yaml")).unwrap();
        assert!(text.starts_with("# keep this comment\n"));
        let refs: Vec<&str> = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- ref:"))
            .map(str::trim)
            .collect();
        assert_eq!(
            refs,
            [
                "applications/term.yaml",
                "applications/docs.yaml",
                "applications/worker.yaml"
            ]
        );

        let environment = Environment::load(root).unwrap();
        let names: Vec<&str> = environment.application_names().collect();
        assert!(names.contains(&"docs"));
        assert!(names.contains(&"worker"));
        let resolved = environment.resolve("docs").unwrap();
        assert_eq!(resolved.browser.as_deref(), Some("firefox"));
    }

    #[test]
    fn desktop_apps_declare_vnc_display() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        workspace_with_header(root, "");
        register_application(
            root,
            &NewApplication {
                name: "desk".into(),
                kind: NewAppKind::Container {
                    image: "docker.io/library/debian:bookworm".into(),
                    command: vec!["x11vnc".into(), "-forever".into()],
                    vnc_port: Some(5901),
                },
            },
        )
        .unwrap();
        let environment = Environment::load(root).unwrap();
        let resolved = environment.resolve("desk").unwrap();
        assert_eq!(resolved.display.mode, "vnc");
        assert_eq!(resolved.url, "vnc://127.0.0.1:5901");
        assert_eq!(resolved.network, "bridge");
        assert!(
            resolved
                .mounts
                .iter()
                .any(|mount| mount.container == PathBuf::from("/home/velink")),
            "desktop apps persist /home/velink: {:?}",
            resolved.mounts
        );
    }

    #[test]
    fn rejects_duplicates_and_bad_input() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        workspace_with_header(root, "");
        let browser = |name: &str| NewApplication {
            name: name.into(),
            kind: NewAppKind::Browser {
                browser: "firefox".into(),
                url: "https://example.com".into(),
            },
        };
        register_application(root, &browser("docs")).unwrap();
        assert!(register_application(root, &browser("docs")).is_err());
        assert!(register_application(root, &browser("../evil")).is_err());
        assert!(register_application(root, &browser("")).is_err());
        assert!(
            register_application(
                root,
                &NewApplication {
                    name: "bad".into(),
                    kind: NewAppKind::Browser {
                        browser: "firefox".into(),
                        url: "ftp://example.com".into(),
                    },
                }
            )
            .is_err()
        );
        assert!(
            register_application(
                root,
                &NewApplication {
                    name: "nocli".into(),
                    kind: NewAppKind::Container {
                        image: "  ".into(),
                        command: Vec::new(),
                        vnc_port: None,
                    },
                }
            )
            .is_err()
        );
    }

    #[test]
    fn needs_a_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let error = register_application(
            dir.path(),
            &NewApplication {
                name: "docs".into(),
                kind: NewAppKind::Browser {
                    browser: "firefox".into(),
                    url: "https://example.com".into(),
                },
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("no workspace.yaml"));
    }
}
