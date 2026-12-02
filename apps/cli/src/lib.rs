use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use velink_core::BrowserKind;
use velink_env::{Difference, DifferenceKind, Environment, RuntimePlacement, digest::sha256_hex};
use velink_runtime::container::cli_available;
use velink_runtime::{
    ContainerRuntime, LaunchSpec, LocalNativeRuntime, MountSpec, NetworkPolicy, RuntimeProvider,
};

#[derive(Debug, Parser)]
#[command(
    name = "velink",
    version,
    about = "Reproducible computing environments",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Workspace directory containing workspace.yaml.
    #[arg(long, global = true, default_value = ".")]
    pub dir: PathBuf,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a new workspace definition.
    Init {
        /// Workspace name. Defaults to the directory name.
        name: Option<String>,
    },
    /// Resolve manifests and write velink.lock.
    Lock,
    /// Create the environment directories and show the plan.
    Apply {
        /// Show the plan without creating directories.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show differences between velink.lock and the manifests.
    Diff,
    /// Verify manifests, lockfile, and optionally user data.
    Verify {
        /// Also verify the data layer digest.
        #[arg(long)]
        data: bool,
    },
    /// Run an application in the foreground.
    Run {
        application: String,
        /// Return immediately instead of waiting for the application.
        #[arg(long)]
        detach: bool,
    },
    /// Create, restore or list environment snapshots.
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// Restore a previous velink.lock from history.
    Rollback {
        /// History entry (file stem). Defaults to the newest.
        #[arg(long)]
        to: Option<String>,
    },
    /// Export manifests and lockfile as a tar archive.
    Export { file: PathBuf },
    /// Import a tar archive created by `velink export`.
    Import {
        file: PathBuf,
        #[arg(long)]
        force: bool,
    },
    /// Reconnect to an existing session (not implemented yet).
    Attach { application: String },
    /// Place the environment on another node (requires exkes).
    Deploy {
        #[arg(long)]
        node: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SnapshotCommand {
    Create { name: Option<String> },
    Restore { name: String },
    List,
}

#[derive(Debug)]
pub enum CliError {
    Env(velink_env::environment::EnvError),
    Runtime(velink_runtime::RuntimeError),
    Io(io::Error),
    Message(String),
    Unsupported(String),
    VerificationFailed(usize),
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Env(error) => write!(f, "{error}"),
            Self::Runtime(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Message(message) => write!(f, "{message}"),
            Self::Unsupported(message) => write!(f, "{message}"),
            Self::VerificationFailed(count) => write!(f, "{count} difference(s)"),
        }
    }
}

impl std::error::Error for CliError {}

impl From<velink_env::environment::EnvError> for CliError {
    fn from(error: velink_env::environment::EnvError) -> Self {
        Self::Env(error)
    }
}

impl From<velink_runtime::RuntimeError> for CliError {
    fn from(error: velink_runtime::RuntimeError) -> Self {
        Self::Runtime(error)
    }
}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn main_entry() -> i32 {
    let cli = Cli::parse();
    match execute(cli) {
        Ok(()) => 0,
        Err(CliError::VerificationFailed(count)) => {
            eprintln!("velink: {count} difference(s)");
            1
        }
        Err(CliError::Unsupported(message)) => {
            eprintln!("velink: {message}");
            2
        }
        Err(error) => {
            eprintln!("velink: {error}");
            3
        }
    }
}

pub fn execute(cli: Cli) -> Result<(), CliError> {
    match cli.command {
        Command::Init { name } => init(&cli.dir, name),
        Command::Lock => lock(&cli.dir),
        Command::Apply { dry_run } => apply(&cli.dir, dry_run),
        Command::Diff => diff(&cli.dir),
        Command::Verify { data } => verify(&cli.dir, data),
        Command::Run {
            application,
            detach,
        } => run(&cli.dir, &application, detach),
        Command::Snapshot { command } => snapshot(&cli.dir, command),
        Command::Rollback { to } => rollback(&cli.dir, to),
        Command::Export { file } => export(&cli.dir, &file),
        Command::Import { file, force } => import(&cli.dir, &file, force),
        Command::Attach { application } => Err(CliError::Unsupported(format!(
            "attach is not implemented yet: no session backend is configured for {application}"
        ))),
        Command::Deploy { node } => Err(CliError::Unsupported(format!(
            "deploy --node {node} requires the exkes remote runtime, which is not configured"
        ))),
    }
}

fn init(dir: &Path, name: Option<String>) -> Result<(), CliError> {
    fs::create_dir_all(dir)?;
    let workspace_path = dir.join("workspace.yaml");
    if workspace_path.exists() {
        return Err(CliError::Message(format!(
            "{} already exists",
            workspace_path.display()
        )));
    }
    for subdirectory in [
        "applications",
        "configurations",
        "policies",
        "layouts",
        "snapshots",
        "data",
    ] {
        fs::create_dir_all(dir.join(subdirectory))?;
    }
    let name = name.unwrap_or_else(|| {
        dir.file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "workspace".to_owned())
    });
    fs::write(
        &workspace_path,
        WORKSPACE_TEMPLATE.replace("__NAME__", &name),
    )?;
    fs::write(dir.join("applications/browser.yaml"), APPLICATION_BROWSER)?;
    fs::write(dir.join("applications/editor.yaml"), APPLICATION_EDITOR)?;
    println!("created {}", workspace_path.display());
    println!("next: velink --dir {} lock", dir.display());
    println!("      velink --dir {} apply", dir.display());
    Ok(())
}

fn lock(dir: &Path) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let lock = environment.computed_lock()?;
    let path = environment.write_lock(&lock)?;
    println!(
        "locked {} application(s) -> {}",
        lock.applications.len(),
        path.display()
    );
    Ok(())
}

fn verify(dir: &Path, data: bool) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let lock = environment.read_lock()?;
    let differences = environment.verify(&lock, data)?;
    if differences.is_empty() {
        println!(
            "verified {} application(s) against {}",
            lock.applications.len(),
            environment.lock_path().display()
        );
        return Ok(());
    }
    render_differences(&differences);
    Err(CliError::VerificationFailed(differences.len()))
}

fn diff(dir: &Path) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let lock = environment.read_lock()?;
    let differences = environment.verify(&lock, false)?;
    if differences.is_empty() {
        println!("no differences");
        return Ok(());
    }
    render_differences(&differences);
    Ok(())
}

fn render_differences(differences: &[Difference]) {
    for difference in differences {
        match difference.kind {
            DifferenceKind::MissingInLock => {
                println!("+ {} is not in velink.lock", difference.application);
            }
            DifferenceKind::MissingInWorkspace => {
                println!("- {} is not in workspace.yaml", difference.application);
            }
            DifferenceKind::UnpinnedImage => {
                println!(
                    "! {}: image digest is not pinned (set spec.image.digest)",
                    difference.application
                );
            }
            DifferenceKind::InvalidDigest => {
                println!(
                    "! {}: invalid image digest {:?}",
                    difference.application, difference.actual
                );
            }
            DifferenceKind::Changed => {
                println!(
                    "~ {}.{}: {} -> {}",
                    difference.application,
                    difference.field,
                    difference.expected.as_deref().unwrap_or("<none>"),
                    difference.actual.as_deref().unwrap_or("<none>")
                );
            }
        }
    }
}

fn apply(dir: &Path, dry_run: bool) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let plan = if dry_run {
        environment.plan()?
    } else {
        environment.apply()?
    };
    println!("root: {}", plan.root.display());
    for application in &plan.applications {
        println!(
            "{} [{}]",
            application.application,
            application.runtime.as_str()
        );
        for mount in &application.mounts {
            println!("  {} -> {}", mount.host.display(), mount.container);
        }
    }
    if dry_run {
        println!("dry run: no directories were created");
    } else {
        println!("environment is ready");
    }
    Ok(())
}

fn run(dir: &Path, application: &str, detach: bool) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    environment.apply()?;
    let resolved = environment.resolve(application)?;

    match resolved.runtime {
        RuntimePlacement::LocalNative => {
            let browser = resolved
                .browser
                .as_deref()
                .ok_or_else(|| CliError::Message(format!("{application}: browser is not set")))?;
            let kind = parse_browser(browser).ok_or_else(|| {
                CliError::Message(format!(
                    "{application}: unknown browser {browser} (use firefox or chromium)"
                ))
            })?;
            let spec = LaunchSpec::browser(kind, &resolved.url);
            let mut runtime = LocalNativeRuntime::new();
            let process = runtime.create(&spec)?;
            println!("started {application} (pid {})", process.id);
            if !detach {
                wait_for_exit(&mut runtime);
            }
        }
        RuntimePlacement::LocalContainer => {
            let image = resolved.image.clone().ok_or_else(|| {
                CliError::Message(format!(
                    "{application}: image is not pinned; set spec.image.digest and run velink lock"
                ))
            })?;
            let config = velink_runtime::ContainerConfig::from_env();
            if !cli_available(&config) {
                return Err(CliError::Message(format!(
                    "{} is not installed; set VELINK_CONTAINER_BIN or install Rootless Podman",
                    config.binary
                )));
            }
            let mut spec = LaunchSpec::oci(application, image, resolved.command.clone())
                .with_read_only_root(resolved.read_only_root)
                .with_network(if resolved.network == "restricted" {
                    NetworkPolicy::None
                } else {
                    NetworkPolicy::Host
                });
            for mount in &resolved.mounts {
                spec = spec.with_mount(MountSpec::new(&mount.host, &mount.container));
            }
            spec = with_wayland(spec);
            let mut runtime = ContainerRuntime::new(config);
            let process = runtime.create(&spec)?;
            println!("started {application} (pid {})", process.id);
            if !detach {
                wait_for_exit(&mut runtime);
            }
        }
        RuntimePlacement::Remote => {
            return Err(CliError::Unsupported(format!(
                "{application}: remote placement requires exkes, which is not configured"
            )));
        }
    }
    Ok(())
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

fn wait_for_exit(runtime: &mut dyn RuntimeProvider) {
    loop {
        let exits = runtime.reap();
        if !exits.is_empty() {
            for exit in exits {
                if exit.success {
                    println!("process {} exited", exit.process.id);
                } else {
                    println!("process {} failed", exit.process.id);
                }
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn snapshot(dir: &Path, command: SnapshotCommand) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    match command {
        SnapshotCommand::Create { name } => {
            let name = name.unwrap_or_else(|| format!("snapshot-{}", now_millis()));
            let snapshot = environment.create_snapshot(&name)?;
            println!("created {} ({})", snapshot.name, snapshot.path.display());
        }
        SnapshotCommand::Restore { name } => {
            let snapshot = environment.restore_snapshot(&name)?;
            println!("restored {} from {}", name, snapshot.path.display());
        }
        SnapshotCommand::List => {
            let snapshots = environment.list_snapshots()?;
            if snapshots.is_empty() {
                println!("no snapshots");
            }
            for snapshot in snapshots {
                println!(
                    "{} {} {}",
                    snapshot.created,
                    snapshot.name,
                    snapshot.path.display()
                );
            }
        }
    }
    Ok(())
}

fn rollback(dir: &Path, to: Option<String>) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let path = environment.rollback_lock(to.as_deref())?;
    println!("restored lockfile from {}", path.display());
    Ok(())
}

fn export(dir: &Path, file: &Path) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    if !environment.lock_path().exists() {
        return Err(CliError::Message(
            "velink.lock is missing; run `velink lock` first".to_owned(),
        ));
    }
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut builder = tar::Builder::new(fs::File::create(file)?);
    builder.append_path_with_name(environment.lock_path(), "velink.lock")?;
    builder.append_path_with_name(environment.root().join("workspace.yaml"), "workspace.yaml")?;
    for directory in ["applications", "configurations", "policies", "layouts"] {
        let path = environment.root().join(directory);
        if path.is_dir() {
            builder.append_dir_all(directory, path)?;
        }
    }
    builder.finish()?;
    println!("exported to {}", file.display());
    Ok(())
}

fn import(dir: &Path, file: &Path, force: bool) -> Result<(), CliError> {
    fs::create_dir_all(dir)?;
    if dir.join("workspace.yaml").exists() && !force {
        return Err(CliError::Message(format!(
            "{} already contains a workspace; pass --force to overwrite",
            dir.display()
        )));
    }
    let mut archive = tar::Archive::new(fs::File::open(file)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.unpack_in(dir)? {
            return Err(CliError::Message(format!(
                "archive entry {} escapes the destination",
                entry.path()?.display()
            )));
        }
    }
    println!("imported into {}", dir.display());
    Ok(())
}

fn parse_browser(value: &str) -> Option<BrowserKind> {
    match value.to_ascii_lowercase().as_str() {
        "firefox" => Some(BrowserKind::Firefox),
        "chromium" | "chrome" => Some(BrowserKind::Chromium),
        _ => None,
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

const WORKSPACE_TEMPLATE: &str = r#"apiVersion: velink.io/v1alpha1
kind: Workspace
metadata:
  name: __NAME__
spec:
  applications:
    - ref: applications/browser.yaml
    - ref: applications/editor.yaml
  runtime:
    placement: auto
  network:
    isolation: workspace
  volumes:
    - name: workspace
      persistent: true
  layout:
    tabs:
      - application: browser
      - application: editor
"#;

const APPLICATION_BROWSER: &str = r#"apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: browser
spec:
  runtime:
    placement: local-native
  browser: firefox
  url: https://example.com
  storage:
    - name: config
      mountPath: /config
      type: versioned
"#;

const APPLICATION_EDITOR: &str = r#"apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: editor
spec:
  runtime:
    placement: local-container
    readOnlyRootFilesystem: true
  image:
    repository: docker.io/library/alpine
    # Pin a digest before `velink verify` can pass:
    # digest: sha256:<64 hex characters>
  command: ["/bin/sh"]
  platform:
    os: linux
    architecture: amd64
  resources:
    cpu: "2"
    memory: 2Gi
  display:
    protocol: wayland
    mode: window
  storage:
    - name: workspace
      mountPath: /workspace
      type: persistent
    - name: config
      mountPath: /config
      type: versioned
    - name: cache
      mountPath: /cache
      type: ephemeral
  permissions:
    network: restricted
    clipboard: ask
    microphone: deny
    camera: deny
    hostFilesystem: deny
  session:
    persistent: true
    detachOnClose: true
  recovery:
    strategy: recreate
"#;

/// A stable digest for generated files, useful in diagnostics.
pub fn file_digest(path: &Path) -> Result<String, CliError> {
    Ok(velink_env::digest_file(path)?)
}

/// A stable digest for strings, used by tests and diagnostics.
pub fn text_digest(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use velink_env::Environment;

    #[test]
    fn cli_parses_core_commands() {
        let cli = Cli::try_parse_from(["velink", "--dir", "/tmp/x", "verify", "--data"]).unwrap();
        assert_eq!(cli.dir, PathBuf::from("/tmp/x"));
        assert!(matches!(cli.command, Command::Verify { data: true }));
        let cli = Cli::try_parse_from(["velink", "snapshot", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Snapshot {
                command: SnapshotCommand::List
            }
        ));
    }

    #[test]
    fn init_creates_a_loadable_workspace() {
        let directory = tempfile::tempdir().unwrap();
        init(directory.path(), Some("test".to_owned())).unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        assert_eq!(environment.workspace().metadata.name, "test");
        assert_eq!(environment.application_names().count(), 2);
        assert!(
            environment
                .computed_lock()
                .unwrap()
                .applications
                .contains_key("editor")
        );
    }

    #[test]
    fn lock_verify_and_diff_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        init(directory.path(), Some("test".to_owned())).unwrap();
        let editor = directory.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
        )
        .unwrap();
        lock(directory.path()).unwrap();
        verify(directory.path(), false).unwrap();
        diff(directory.path()).unwrap();
    }

    #[test]
    fn export_import_round_trip() {
        let source = tempfile::tempdir().unwrap();
        init(source.path(), Some("exported".to_owned())).unwrap();
        lock(source.path()).unwrap();
        let archive = source.path().join("environment.tar");
        export(source.path(), &archive).unwrap();

        let target = tempfile::tempdir().unwrap();
        import(target.path(), &archive, false).unwrap();
        let environment = Environment::load(target.path()).unwrap();
        assert_eq!(environment.workspace().metadata.name, "exported");
        assert!(target.path().join("velink.lock").exists());
    }

    #[test]
    fn import_refuses_to_overwrite_without_force() {
        let source = tempfile::tempdir().unwrap();
        init(source.path(), None).unwrap();
        lock(source.path()).unwrap();
        let archive = source.path().join("environment.tar");
        export(source.path(), &archive).unwrap();
        assert!(import(source.path(), &archive, false).is_err());
        import(source.path(), &archive, true).unwrap();
    }

    #[test]
    fn browser_names_are_parsed() {
        assert_eq!(parse_browser("Firefox"), Some(BrowserKind::Firefox));
        assert_eq!(parse_browser("chromium"), Some(BrowserKind::Chromium));
        assert_eq!(parse_browser("webkit"), None);
    }
}
