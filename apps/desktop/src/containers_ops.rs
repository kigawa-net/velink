//! Headless container-platform operations backing the desktop Containers window.
//!
//! The behavior mirrors the `velink` CLI (same environments, same audit
//! trail) but only depends on `velink-env` and `velink-runtime`. Depending on
//! the CLI crate is not an option: it pulls in the Unix-socket IPC crate,
//! which does not build on Windows.
use std::path::{Path, PathBuf};

use velink_env::{Environment, RuntimePlacement};

pub use velink_env::{NewAppKind, NewApplication};
use velink_runtime::{
    ContainerConfig, ContainerRuntime, LaunchSpec, LocalNativeRuntime, MountSpec, NetworkPolicy,
    RuntimeProvider,
};

pub type OpsResult<T> = Result<T, String>;

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppStatus {
    pub name: String,
    pub runtime: String,
    /// Declared browser engine, when the app is browser-backed.
    pub browser: Option<String>,
    /// Whether the app declares a host GUI program (`spec.gui`).
    pub gui: bool,
    /// Declared exkes endpoint (`runtime.remote.endpoint`), if remote.
    pub remote: Option<String>,
    /// Declared display mode (`spec.display.mode`): `vnc` marks a
    /// containerized desktop app.
    pub display_mode: String,
    /// Address to connect to, when the app is reachable from the desktop app.
    pub target: Option<String>,
    pub drifted: bool,
    pub running: Vec<String>,
    pub running_known: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContainersStatus {
    pub workspace: String,
    pub locked: bool,
    pub applications: Vec<AppStatus>,
    pub stray: Vec<String>,
}

/// Desired state, lockfile state and running containers side by side.
pub fn load_status(dir: &Path) -> OpsResult<ContainersStatus> {
    let environment = Environment::load(dir).map_err(message)?;
    let config = ContainerConfig::from_env();
    let running = if velink_runtime::container::cli_available(&config) {
        ContainerRuntime::new(config).list().ok()
    } else {
        None
    };
    let committed = environment.read_lock().ok();
    let differences: Option<Vec<velink_env::Difference>> = committed
        .as_ref()
        .map(|lock| environment.verify(lock, false))
        .transpose()
        .map_err(message)?;
    let drifted: std::collections::HashSet<&str> = differences
        .as_ref()
        .map(|items| items.iter().map(|item| item.application.as_str()).collect())
        .unwrap_or_default();
    let mut applications = Vec::new();
    for name in environment.application_names() {
        let resolved = environment.resolve(name).map_err(message)?;
        let is_remote = matches!(resolved.runtime, RuntimePlacement::Remote);
        let running_names: Vec<String> = if is_remote {
            Vec::new()
        } else {
            running
                .as_ref()
                .map(|containers| {
                    containers
                        .iter()
                        .filter(|container| container.application == name)
                        .map(|container| format!("{} ({})", container.name, container.id))
                        .collect()
                })
                .unwrap_or_default()
        };
        applications.push(AppStatus {
            name: name.to_owned(),
            runtime: resolved.runtime.as_str().to_owned(),
            browser: resolved.browser.clone(),
            gui: resolved.gui.is_some(),
            remote: resolved
                .remote
                .as_ref()
                .map(|remote| remote.endpoint.clone()),
            display_mode: resolved.display.mode.clone(),
            target: connect_target(&resolved),
            drifted: drifted.contains(name),
            running: running_names,
            running_known: running.is_some() && !is_remote,
        });
    }
    applications.sort_by(|left, right| left.name.cmp(&right.name));
    let mut stray: Vec<String> = running
        .as_ref()
        .map(|containers| {
            containers
                .iter()
                .filter(|container| environment.application(&container.application).is_none())
                .map(|container| format!("{} ({})", container.name, container.application))
                .collect()
        })
        .unwrap_or_default();
    stray.sort();
    let workspace = environment.workspace().metadata.name.clone();
    Ok(ContainersStatus {
        workspace,
        locked: committed.is_some(),
        applications,
        stray,
    })
}

/// Where the desktop app can connect for an application:
///
/// - browser apps open their declared `url`;
/// - containerized desktop apps (`display.mode: vnc`) are reached over VNC at
///   the declared address (the port is published on loopback by `run`);
/// - remote apps use their declared `url`, or `VELINK_REMOTE_DISPLAY_HOST`;
/// - headless containers and host GUI apps have no address.
fn connect_target(resolved: &velink_env::ResolvedApp) -> Option<String> {
    let web = |url: &str| {
        (url.starts_with("http://") || url.starts_with("https://")).then(|| url.to_owned())
    };
    if resolved.browser.is_some() {
        return web(&resolved.url);
    }
    if resolved.gui.is_some() {
        return None;
    }
    if resolved.display.mode == "vnc" {
        if resolved.url.starts_with("vnc://") {
            return Some(resolved.url.clone());
        }
        let port = std::env::var("VELINK_CONTAINER_VNC_PORT")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .filter(|port| *port > 0)
            .unwrap_or(5900);
        return Some(format!("vnc://127.0.0.1:{port}"));
    }
    match resolved.runtime {
        RuntimePlacement::Remote => web(&resolved.url).or_else(|| {
            std::env::var("VELINK_REMOTE_DISPLAY_HOST")
                .ok()
                .filter(|host| !host.is_empty())
                .map(|host| format!("vnc://{host}"))
        }),
        RuntimePlacement::LocalContainer | RuntimePlacement::LocalNative => None,
    }
}

/// Resolve manifests and write velink.lock. Container images registered
/// without a digest are pinned first (best effort: a missing CLI or an
/// unreachable registry is reported in the outcome, not as a failure).
pub fn lock(dir: &Path) -> OpsResult<String> {
    let environment = Environment::load(dir).map_err(message)?;
    let runtime = ContainerRuntime::from_env();
    let report = environment
        .pin_missing_images(|repository| {
            runtime
                .resolve_image_digest(repository)
                .map_err(|error| error.to_string())
        })
        .map_err(message)?;
    let environment = Environment::load(dir).map_err(message)?;
    let lock = environment.computed_lock().map_err(message)?;
    let count = lock.applications.len();
    let path = environment.write_lock(&lock).map_err(message)?;
    velink_env::audit_log(dir, "lock", &format!("locked {count} application(s)"));
    let mut outcome = format!("locked {count} application(s) -> {}", path.display());
    if !report.pinned.is_empty() {
        outcome.push_str(&format!("; pinned {}", report.pinned.join(", ")));
    }
    for (name, reason) in &report.failed {
        outcome.push_str(&format!("; {name} unpinned: {reason}"));
    }
    Ok(outcome)
}

/// Create the environment directories.
pub fn apply(dir: &Path) -> OpsResult<String> {
    let environment = Environment::load(dir).map_err(message)?;
    let plan = environment.apply().map_err(message)?;
    velink_env::audit_log(
        dir,
        "apply",
        &format!("applied {} application(s)", plan.applications.len()),
    );
    Ok(format!(
        "environment is ready ({} application(s))",
        plan.applications.len()
    ))
}

/// Register a new application in the workspace: writes
/// `applications/<name>.yaml` and adds its `- ref:` to `workspace.yaml`.
/// Container images may omit the digest here; run Lock afterwards to pin it.
pub fn register_application(dir: &Path, app: &NewApplication) -> OpsResult<String> {
    let path = velink_env::register_application(dir, app).map_err(message)?;
    velink_env::audit_log(
        dir,
        "register",
        &format!("registered {} -> {}", app.name.trim(), path.display()),
    );
    Ok(format!(
        "registered {} (run Lock to pin, then Run)",
        app.name.trim()
    ))
}

/// Run an application without waiting for it, so the GUI stays responsive.
/// The container keeps running server-side after the call returns.
pub fn run_detached(dir: &Path, application: &str) -> OpsResult<String> {
    let environment = Environment::load(dir).map_err(message)?;
    environment.apply().map_err(message)?;
    let resolved = environment.resolve(application).map_err(message)?;
    match resolved.runtime {
        RuntimePlacement::LocalNative => {
            if let Some(browser) = resolved.browser.as_deref() {
                let kind = parse_browser(browser).ok_or_else(|| {
                    format!("{application}: unknown browser {browser} (use firefox or chromium)")
                })?;
                let mut spec = LaunchSpec::browser(kind, &resolved.url);
                for (key, value) in environment.resolve_env(application).map_err(message)? {
                    spec = spec.with_env(key, value);
                }
                let mut runtime = LocalNativeRuntime::new();
                let process = runtime.create(&spec).map_err(message)?;
                velink_env::audit_log(dir, "run", &format!("started {application} (local-native)"));
                Ok(format!("started {application} (pid {})", process.id))
            } else if resolved.gui.is_some() {
                Err(format!(
                    "{application}: host GUI needs the compositor; run it from velink-shell"
                ))
            } else {
                Err(format!(
                    "{application}: set spec.browser or spec.gui for local-native applications"
                ))
            }
        }
        RuntimePlacement::LocalContainer => {
            let config = ContainerConfig::from_env();
            if !velink_runtime::container::cli_available(&config) {
                return Err(format!(
                    "{} is not installed; set VELINK_CONTAINER_BIN or install Podman or Docker",
                    config.binary
                ));
            }
            let spec = container_spec(&environment, application)?;
            let mut runtime = ContainerRuntime::new(config);
            let process = runtime.create(&spec).map_err(message)?;
            velink_env::audit_log(
                dir,
                "run",
                &format!("started {application} (local-container)"),
            );
            Ok(format!("started {application} (pid {})", process.id))
        }
        RuntimePlacement::Remote => Err(format!(
            "{application}: remote placement requires exkes, which is not configured"
        )),
    }
}

/// Stop every running container of an application.
pub fn stop_application(dir: &Path, application: &str) -> OpsResult<String> {
    let environment = Environment::load(dir).map_err(message)?;
    let resolved = environment.resolve(application).map_err(message)?;
    if !matches!(resolved.runtime, RuntimePlacement::LocalContainer) {
        return Err(format!("{application} does not use the container runtime"));
    }
    let runtime = ContainerRuntime::from_env();
    if !runtime.cli_available() {
        return Err(format!(
            "{} is not installed; set VELINK_CONTAINER_BIN or install Podman or Docker",
            runtime.binary_name()
        ));
    }
    let stopped = runtime
        .remove_by_application(application)
        .map_err(message)?;
    velink_env::audit_log(
        dir,
        "stop",
        &format!("stopped {} container(s): {application}", stopped.len()),
    );
    if stopped.is_empty() {
        Ok(format!("no running containers for {application}"))
    } else {
        Ok(format!("stopped {}", stopped.join(", ")))
    }
}

/// Fetch `logs` output for an application's running containers.
pub fn fetch_logs(dir: &Path, application: &str, tail: usize) -> OpsResult<String> {
    let environment = Environment::load(dir).map_err(message)?;
    let resolved = environment.resolve(application).map_err(message)?;
    if !matches!(resolved.runtime, RuntimePlacement::LocalContainer) {
        return Err(format!("{application} does not use the container runtime"));
    }
    let runtime = ContainerRuntime::from_env();
    if !runtime.cli_available() {
        return Err(format!(
            "{} is not installed; set VELINK_CONTAINER_BIN or install Podman or Docker",
            runtime.binary_name()
        ));
    }
    let entries = runtime
        .logs_by_application(application, Some(tail))
        .map_err(message)?;
    if entries.is_empty() {
        return Ok(format!("no running containers for {application}"));
    }
    Ok(entries
        .iter()
        .map(|(name, output)| format!("== {name} ==\n{output}"))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn parse_browser(value: &str) -> Option<velink_core::BrowserKind> {
    match value.to_ascii_lowercase().as_str() {
        "firefox" => Some(velink_core::BrowserKind::Firefox),
        "chromium" | "chrome" => Some(velink_core::BrowserKind::Chromium),
        _ => None,
    }
}

fn with_wayland(spec: LaunchSpec) -> LaunchSpec {
    let (Ok(runtime_dir), Ok(display)) = (
        std::env::var("XDG_RUNTIME_DIR"),
        std::env::var("WAYLAND_DISPLAY"),
    ) else {
        return spec;
    };
    let socket = PathBuf::from(runtime_dir).join(&display);
    if !socket.exists() {
        return spec;
    }
    let target = PathBuf::from(format!("/run/velink/{display}"));
    spec.with_env("WAYLAND_DISPLAY", &display)
        .with_env("XDG_RUNTIME_DIR", "/run/velink")
        .with_mount(MountSpec::new(socket, target).read_only(false))
}

/// Build the container launch described by an application manifest.
fn container_spec(environment: &Environment, application: &str) -> OpsResult<LaunchSpec> {
    let resolved = environment.resolve(application).map_err(message)?;
    let image = resolved.image.clone().ok_or_else(|| {
        format!("{application}: image is not pinned; set spec.image.digest and run velink lock")
    })?;
    let mut spec = LaunchSpec::oci(application, image, resolved.command.clone())
        .with_read_only_root(resolved.read_only_root)
        .with_network(match resolved.network.as_str() {
            "restricted" => NetworkPolicy::None,
            "bridge" => NetworkPolicy::Bridge,
            _ => NetworkPolicy::Host,
        });
    for mount in &resolved.mounts {
        spec = spec.with_mount(MountSpec::new(&mount.host, &mount.container));
    }
    for (key, value) in environment.resolve_env(application).map_err(message)? {
        spec = spec.with_env(key, value);
    }
    // A containerized desktop app declares its VNC address; publish that port
    // on loopback so the viewer can connect with `vnc://127.0.0.1:<port>`.
    if resolved.display.mode == "vnc" {
        if let Some(port) = resolved
            .url
            .strip_prefix("vnc://")
            .and_then(|rest| rest.rsplit(':').next())
            .and_then(|port| port.parse::<u16>().ok())
            .filter(|port| *port > 0)
        {
            spec = spec.with_published_port(port, port);
        }
    }
    Ok(with_wayland(spec))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace_with_term(root: &Path) {
        std::fs::create_dir_all(root.join("applications")).unwrap();
        std::fs::write(
            root.join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: ops\nspec:\n  applications:\n    - ref: applications/term.yaml\n    - ref: applications/desk.yaml\n",
        )
        .unwrap();
        std::fs::write(
            root.join("applications/term.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: term\nspec:\n  runtime:\n    placement: local-native\n  browser: firefox\n  url: https://example.com\n",
        )
        .unwrap();
        std::fs::write(
            root.join("applications/desk.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: desk\nspec:\n  runtime:\n    placement: local-container\n  image:\n    repository: docker.io/library/alpine\n    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n  display:\n    mode: vnc\n  url: vnc://127.0.0.1:5901\n",
        )
        .unwrap();
    }

    #[test]
    fn status_reflects_lock_and_missing_cli() {
        let dir = tempfile::tempdir().unwrap();
        workspace_with_term(dir.path());
        let status = load_status(dir.path()).unwrap();
        assert_eq!(status.workspace, "ops");
        assert!(!status.locked);
        assert_eq!(status.applications.len(), 2);
        let term = status
            .applications
            .iter()
            .find(|app| app.name == "term")
            .unwrap();
        assert_eq!(term.runtime, "local-native");
        assert!(!term.drifted);
        assert_eq!(term.browser.as_deref(), Some("firefox"));
        assert_eq!(term.target.as_deref(), Some("https://example.com"));
        let desk = status
            .applications
            .iter()
            .find(|app| app.name == "desk")
            .unwrap();
        assert_eq!(desk.display_mode, "vnc");
        lock(dir.path()).unwrap();
        let status = load_status(dir.path()).unwrap();
        assert!(status.locked);
    }

    #[test]
    fn container_desktop_apps_expose_a_vnc_target() {
        let dir = tempfile::tempdir().unwrap();
        workspace_with_term(dir.path());
        let status = load_status(dir.path()).unwrap();
        let desk = status
            .applications
            .iter()
            .find(|app| app.name == "desk")
            .unwrap();
        assert_eq!(desk.runtime, "local-container");
        assert_eq!(desk.display_mode, "vnc");
        assert_eq!(desk.target.as_deref(), Some("vnc://127.0.0.1:5901"));
    }

    #[test]
    fn headless_containers_have_no_connect_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("applications")).unwrap();
        std::fs::write(
            root.join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: ops\nspec:\n  applications:\n    - ref: applications/job.yaml\n",
        )
        .unwrap();
        std::fs::write(
            root.join("applications/job.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: job\nspec:\n  runtime:\n    placement: local-container\n  image:\n    repository: docker.io/library/alpine\n    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n",
        )
        .unwrap();
        let status = load_status(root).unwrap();
        let job = status
            .applications
            .iter()
            .find(|app| app.name == "job")
            .unwrap();
        assert_eq!(job.display_mode, "window");
        assert_eq!(job.target, None);
    }

    #[test]
    fn container_actions_need_a_cli() {
        let dir = tempfile::tempdir().unwrap();
        workspace_with_term(dir.path());
        // A native app is not a container app.
        let error = stop_application(dir.path(), "term").unwrap_err();
        assert!(error.contains("does not use the container runtime"));
        let error = fetch_logs(dir.path(), "term", 50).unwrap_err();
        assert!(error.contains("does not use the container runtime"));
    }

    #[test]
    fn missing_workspace_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_status(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn registered_browser_app_opens_its_url() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("applications")).unwrap();
        std::fs::write(
            root.join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: ops\nspec:\n  applications: []\n",
        )
        .unwrap();
        register_application(
            root,
            &NewApplication {
                name: "docs".into(),
                kind: NewAppKind::Browser {
                    browser: "chromium".into(),
                    url: "https://example.org/docs".into(),
                },
            },
        )
        .unwrap();
        let status = load_status(root).unwrap();
        let docs = status
            .applications
            .iter()
            .find(|app| app.name == "docs")
            .unwrap();
        assert_eq!(docs.target.as_deref(), Some("https://example.org/docs"));
        assert_eq!(docs.browser.as_deref(), Some("chromium"));
    }

    #[test]
    fn registers_then_lists_the_new_application() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("applications")).unwrap();
        std::fs::write(
            root.join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: ops\nspec:\n  applications: []\n",
        )
        .unwrap();
        let message = register_application(
            root,
            &NewApplication {
                name: "docs".into(),
                kind: NewAppKind::Browser {
                    browser: "chromium".into(),
                    url: "https://example.org".into(),
                },
            },
        )
        .unwrap();
        assert!(message.contains("docs"));
        let status = load_status(root).unwrap();
        assert_eq!(status.applications.len(), 1);
        assert_eq!(status.applications[0].name, "docs");
        // A duplicate registration is an error, not a second entry.
        assert!(
            register_application(
                root,
                &NewApplication {
                    name: "docs".into(),
                    kind: NewAppKind::Browser {
                        browser: "firefox".into(),
                        url: "https://example.net".into(),
                    },
                }
            )
            .is_err()
        );
    }
}
