use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use velink_core::BrowserKind;
use velink_env::{
    Difference, DifferenceKind, Environment, LevelState, ReproducibilityLevel, RuntimePlacement,
    digest::sha256_hex,
};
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
        /// Print the reproducibility Level 1–5 report.
        #[arg(long)]
        levels: bool,
    },
    /// Run an application in the foreground.
    Run {
        application: String,
        /// Return immediately instead of waiting for the application.
        #[arg(long)]
        detach: bool,
        /// Print what would launch without spawning anything. Environment
        /// values are never displayed, only names and sources.
        #[arg(long)]
        dry_run: bool,
    },
    /// Stop running containers for an application.
    Stop {
        /// Omitted when `--all` or `--stray` selects the targets.
        application: Option<String>,
        /// Stop containers for every application in the workspace.
        #[arg(long)]
        all: bool,
        /// Only stop running containers that no workspace application owns.
        #[arg(long)]
        stray: bool,
    },
    /// Show container logs for an application.
    Logs {
        application: String,
        /// Show only the last N lines per container.
        #[arg(long)]
        tail: Option<usize>,
    },
    /// Run a command in an application's running containers.
    Exec {
        application: String,
        /// Command and arguments. Put command options after `--`.
        #[arg(required = true, num_args = 1.., trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Freeze running containers for an application (cgroup freezer).
    Suspend {
        /// Omitted when `--all` or `--stray` selects the targets.
        application: Option<String>,
        /// Suspend containers for every application in the workspace.
        #[arg(long)]
        all: bool,
        /// Only suspend running containers that no workspace application owns.
        #[arg(long)]
        stray: bool,
    },
    /// Thaw containers frozen with suspend.
    Resume {
        /// Omitted when `--all` or `--stray` selects the targets.
        application: Option<String>,
        /// Resume containers for every application in the workspace.
        #[arg(long)]
        all: bool,
        /// Only resume running containers that no workspace application owns.
        #[arg(long)]
        stray: bool,
    },
    /// Create, restore or list environment snapshots.
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// Reconcile drift: recreate layer directories and restart missing containers.
    Repair {
        /// Limit repair to one application.
        application: Option<String>,
        /// Show what would change without creating directories or starting apps.
        #[arg(long)]
        dry_run: bool,
        /// Recompute velink.lock from the manifests before repairing.
        #[arg(long)]
        relock: bool,
        /// Stop stray Velink containers that no workspace application owns.
        #[arg(long)]
        strays: bool,
    },
    /// Rebuild a running application from its definition (stop, then start).
    Recreate {
        /// Application to rebuild. Omitted with `--all`.
        application: Option<String>,
        /// Rebuild every container-backed application in the workspace.
        #[arg(long)]
        all: bool,
        /// Show what would be stopped and started without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Copy a file or directory between the host and an application storage mount.
    Cp {
        /// Host path, or `application:/mount/path`.
        source: String,
        /// Host path, or `application:/mount/path`.
        destination: String,
        /// Copy through the running container instead of its declared
        /// storage layer (paths outside the mounts, live apps).
        #[arg(long)]
        live: bool,
    },
    /// Manage workspace secrets referenced by `valueFrom.secret`.
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Restore a previous velink.lock from history.
    Rollback {
        /// History entry (file stem). Defaults to the newest.
        #[arg(long)]
        to: Option<String>,
    },
    /// Export manifests and lockfile as a tar archive.
    Export {
        file: PathBuf,
        /// Include snapshots/ so data and configurations travel with the archive.
        #[arg(long)]
        with_snapshots: bool,
    },
    /// Import a tar archive created by `velink export`.
    Import {
        file: PathBuf,
        #[arg(long)]
        force: bool,
    },
    /// Attach to a running compositor session and list its windows.
    Attach {
        /// Compositor socket. Defaults to $VELINK_COMPOSITOR_SOCKET or
        /// $XDG_RUNTIME_DIR/velink-compositor.sock.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Keep printing the window list while it changes.
        #[arg(long)]
        watch: bool,
    },
    /// Start a trusted host GUI program on the running compositor's display.
    #[command(name = "launch")]
    LaunchHost {
        /// Compositor socket. Defaults to $VELINK_COMPOSITOR_SOCKET or
        /// $XDG_RUNTIME_DIR/velink-compositor.sock.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Label used in diagnostics (default: native).
        #[arg(long, default_value = "native")]
        application: String,
        /// Environment entries (KEY=VALUE) for the spawned process.
        /// Repeatable. Values are resolved by the shell that invokes
        /// velink; never put secrets in shared shell history.
        #[arg(long, value_parser = parse_env_entry)]
        env: Vec<(String, String)>,
        /// Program and arguments. Put program options after `--`.
        #[arg(required = true, num_args = 1.., trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Deploy remote applications to exkes (create workspace/runtime, start).
    #[command(name = "deploy")]
    Deploy {
        /// Application to deploy. Omitted with `--all`.
        application: Option<String>,
        /// Deploy every remote application in the workspace.
        #[arg(long)]
        all: bool,
        /// exkes API base URL. Defaults to runtime.remote.endpoint.
        #[arg(long)]
        node: Option<String>,
        /// Show what would be created without contacting exkes.
        #[arg(long)]
        dry_run: bool,
    },
    /// Inspect or stop runtimes that `velink deploy` created on exkes.
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
    /// Show desired state, lockfile digests and running containers.
    Status {
        /// Emit machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RemoteCommand {
    /// Show the exkes status of deployed remote applications.
    Status {
        /// Application to inspect. Omitted with `--all`.
        application: Option<String>,
        /// Inspect every remote application in the workspace.
        #[arg(long)]
        all: bool,
        /// exkes API base URL. Defaults to runtime.remote.endpoint.
        #[arg(long)]
        node: Option<String>,
    },
    /// Stop a deployed runtime (exkes confirms asynchronously).
    Stop {
        /// Application to stop. Omitted with `--all`.
        application: Option<String>,
        /// Stop every remote application in the workspace.
        #[arg(long)]
        all: bool,
        /// exkes API base URL. Defaults to runtime.remote.endpoint.
        #[arg(long)]
        node: Option<String>,
    },
    /// Stop and delete a deployed runtime.
    Delete {
        /// Application to delete. Omitted with `--all`.
        application: Option<String>,
        /// Delete every remote application in the workspace.
        #[arg(long)]
        all: bool,
        /// exkes API base URL. Defaults to runtime.remote.endpoint.
        #[arg(long)]
        node: Option<String>,
    },
    /// Open an interactive terminal on a deployed runtime.
    Shell {
        /// Application whose runtime to enter. Omitted with `--all` when
        /// exactly one remote application exists.
        application: Option<String>,
        /// exkes API base URL. Defaults to runtime.remote.endpoint.
        #[arg(long)]
        node: Option<String>,
        /// Terminal size.
        #[arg(long, default_value_t = 80)]
        cols: u16,
        #[arg(long, default_value_t = 24)]
        rows: u16,
        /// Connect, run the command, then exit. Reads stdin only if piped.
        #[arg(long)]
        command: Option<String>,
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
    RepairIncomplete(usize),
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
            Self::RepairIncomplete(count) => write!(f, "{count} unresolved item(s)"),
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

impl From<velink_runtime::remote::RemoteError> for CliError {
    fn from(error: velink_runtime::remote::RemoteError) -> Self {
        Self::Message(error.to_string())
    }
}

impl From<velink_runtime::terminal::TerminalError> for CliError {
    fn from(error: velink_runtime::terminal::TerminalError) -> Self {
        Self::Message(error.to_string())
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
        Err(CliError::RepairIncomplete(count)) => {
            eprintln!("velink: repair incomplete: {count} unresolved item(s)");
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
        Command::Verify { data, levels } => verify(&cli.dir, data, levels),
        Command::Run {
            application,
            detach,
            dry_run,
        } => run(&cli.dir, &application, detach, dry_run),
        Command::Stop {
            application,
            all,
            stray,
        } => stop(&cli.dir, application.as_deref(), all, stray),
        Command::Logs { application, tail } => logs(&cli.dir, &application, tail),
        Command::Exec {
            application,
            command,
        } => exec(&cli.dir, &application, &command),
        Command::Suspend {
            application,
            all,
            stray,
        } => suspend(&cli.dir, application.as_deref(), all, stray),
        Command::Resume {
            application,
            all,
            stray,
        } => resume(&cli.dir, application.as_deref(), all, stray),
        Command::Repair {
            application,
            dry_run,
            relock,
            strays,
        } => repair(
            &cli.dir,
            application.as_deref(),
            RepairOptions {
                dry_run,
                relock,
                strays,
            },
        ),
        Command::Snapshot { command } => snapshot(&cli.dir, command),
        Command::Recreate {
            application,
            all,
            dry_run,
        } => recreate(&cli.dir, application.as_deref(), all, dry_run),
        Command::Cp {
            source,
            destination,
            live,
        } => cp(&cli.dir, &source, &destination, live),
        Command::Secret { command } => secret(&cli.dir, command),
        Command::Rollback { to } => rollback(&cli.dir, to),
        Command::Export {
            file,
            with_snapshots,
        } => export(&cli.dir, &file, with_snapshots),
        Command::Import { file, force } => import(&cli.dir, &file, force),
        Command::Attach { socket, watch } => attach(socket.as_deref(), watch),
        Command::LaunchHost {
            socket,
            application,
            env,
            command,
        } => launch_host(&cli.dir, socket.as_deref(), &application, &env, &command),
        Command::Deploy {
            application,
            all,
            node,
            dry_run,
        } => deploy(
            &cli.dir,
            application.as_deref(),
            all,
            node.as_deref(),
            dry_run,
        ),
        Command::Remote { command } => remote(&cli.dir, command),
        Command::Status { json } => status(&cli.dir, json),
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
    velink_env::audit_log(dir, "init", &format!("created workspace {name}"));
    Ok(())
}

/// Resolver that pins missing image digests at lock time. Disabled in
/// tests so `cargo test` never reaches for a container CLI or a registry
/// (CI runners have Podman, dev machines may or may not: pinning must not
/// decide whether a test passes).
fn pin_resolver() -> impl Fn(&str) -> Result<String, String> {
    #[cfg(test)]
    let resolver: fn(&str) -> Result<String, String> =
        |_| Err("image pinning is disabled in tests".to_owned());
    #[cfg(not(test))]
    let resolver = {
        let runtime = ContainerRuntime::from_env();
        move |repository: &str| {
            runtime
                .resolve_image_digest(repository)
                .map_err(|error| error.to_string())
        }
    };
    resolver
}

fn lock(dir: &Path) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    // Pin images registered without a digest first, so the lock records
    // what would actually run ("register, then Lock, then run").
    let report = environment.pin_missing_images(pin_resolver())?;
    for (name, reason) in &report.failed {
        println!("! {name}: image digest not pinned: {reason}");
    }
    if !report.pinned.is_empty() {
        println!("pinned image digest for {}", report.pinned.join(", "));
    }
    let environment = Environment::load(dir)?;
    let lock = environment.computed_lock()?;
    let path = environment.write_lock(&lock)?;
    println!(
        "locked {} application(s) -> {}",
        lock.applications.len(),
        path.display()
    );
    velink_env::audit_log(
        dir,
        "lock",
        &format!("locked {} application(s)", lock.applications.len()),
    );
    Ok(())
}

fn verify(dir: &Path, data: bool, levels: bool) -> Result<(), CliError> {
    verify_inner(dir, data, levels, &velink_env::signature::cosign_binary())
}

#[cfg(test)]
fn verify_with(dir: &Path, data: bool, cosign: &str) -> Result<(), CliError> {
    verify_inner(dir, data, false, cosign)
}

fn verify_inner(dir: &Path, data: bool, show_levels: bool, cosign: &str) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let lock = environment.read_lock()?;
    let differences = environment.verify(&lock, data)?;
    let levels = if show_levels {
        Some(environment.reproducibility(&lock, data)?)
    } else {
        None
    };
    if let Some(levels) = &levels {
        print_reproducibility(levels);
    }
    if !differences.is_empty() {
        render_differences(&differences);
        return Err(CliError::VerificationFailed(differences.len()));
    }
    println!(
        "verified {} application(s) against {}",
        lock.applications.len(),
        environment.lock_path().display()
    );

    // Declared image signatures are verified with Cosign. No declared
    // signatures means nothing to check; a missing Cosign binary fails
    // instead of silently passing.
    let requirements = environment.signature_requirements()?;
    if !requirements.is_empty() {
        let outcomes = environment.verify_signatures(cosign)?;
        let mut failures = 0;
        for outcome in &outcomes {
            if outcome.verified {
                println!("signature ok: {}", outcome.application);
            } else {
                println!(
                    "signature FAILED: {}: {}",
                    outcome.application, outcome.detail
                );
                failures += 1;
            }
        }
        if failures > 0 {
            return Err(CliError::VerificationFailed(failures));
        }
    }

    if let Some(levels) = &levels {
        let failures = levels
            .iter()
            .filter(|level| level.state == LevelState::Fail)
            .count();
        if failures > 0 {
            return Err(CliError::VerificationFailed(failures));
        }
    }
    Ok(())
}

fn print_reproducibility(levels: &[ReproducibilityLevel]) {
    println!("reproducibility:");
    for level in levels {
        println!(
            "  Level {} {:<28} {}",
            level.level,
            level.name,
            level.state.as_str()
        );
        for detail in &level.details {
            println!("    - {detail}");
        }
    }
    let achieved = levels
        .iter()
        .take_while(|level| level.state == LevelState::Pass)
        .count();
    println!("achieved locally: Level {achieved}");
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

fn launch_host(
    dir: &Path,
    socket: Option<&Path>,
    application: &str,
    env: &[(String, String)],
    command: &[String],
) -> Result<(), CliError> {
    let socket = compositor_socket_path(socket)?;
    launch_host_at(&socket, application, command, env)?;
    velink_env::audit_log(dir, "launch", &format!("launched {application}"));
    Ok(())
}

fn launch_host_at(
    socket: &Path,
    application: &str,
    command: &[String],
    env: &[(String, String)],
) -> Result<(), CliError> {
    let program = command
        .first()
        .ok_or_else(|| CliError::Message("launch requires a program".to_owned()))?;
    let mut client = velink_ipc::Client::connect(socket).map_err(|error| {
        CliError::Message(format!(
            "cannot launch on {}: {error} (start velink-shell or velink-compositor first)",
            socket.display()
        ))
    })?;
    let launch = client
        .launch_host(application, program, &command[1..], env)
        .map_err(|error| CliError::Message(format!("launch failed: {error}")))?;
    println!("launched {application} (launch {launch})");
    Ok(())
}

/// Attach to a running compositor session: print its windows once, or keep
/// printing while they change with `--watch`.
fn attach(socket: Option<&Path>, watch: bool) -> Result<(), CliError> {
    let socket = compositor_socket_path(socket)?;
    if !watch {
        let windows = query_windows(&socket)?;
        print!("{}", render_windows(&windows));
        return Ok(());
    }
    let mut previous = String::new();
    let mut last_error = String::new();
    loop {
        match query_windows(&socket) {
            Ok(windows) => {
                last_error.clear();
                let rendered = render_windows(&windows);
                if rendered != previous {
                    print!("{rendered}");
                    use std::io::Write as _;
                    let _ = std::io::stdout().flush();
                    previous = rendered;
                }
            }
            // The compositor may be restarting; keep watching instead of
            // exiting, but only report the change once.
            Err(error) => {
                let message = error.to_string();
                if message != last_error {
                    eprintln!("velink: {message} (retrying)");
                    last_error = message;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Query the window list of the compositor behind `socket`.
fn query_windows(socket: &Path) -> Result<Vec<velink_ipc::WindowInfo>, CliError> {
    let mut client = velink_ipc::Client::connect(socket).map_err(|error| {
        CliError::Message(format!(
            "cannot attach to {}: {error} (is a compositor running there? start one with `velink-compositor --socket PATH`)",
            socket.display()
        ))
    })?;
    client.list_windows().map_err(|error| {
        CliError::Message(format!("lost compositor at {}: {error}", socket.display()))
    })
}

/// Locate the compositor socket: explicit flag, then the shell's
/// `VELINK_COMPOSITOR_SOCKET`, then the conventional runtime directory path.
fn compositor_socket_path(explicit: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    if let Some(path) = std::env::var_os("VELINK_COMPOSITOR_SOCKET") {
        return Ok(PathBuf::from(path));
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let path = PathBuf::from(dir).join("velink-compositor.sock");
        if path.exists() {
            return Ok(path);
        }
    }
    Err(CliError::Message(
        "no compositor socket: pass --socket PATH, set VELINK_COMPOSITOR_SOCKET, or start one with `velink-compositor --socket PATH`".to_owned(),
    ))
}

fn render_windows(windows: &[velink_ipc::WindowInfo]) -> String {
    if windows.is_empty() {
        return "no windows\n".to_owned();
    }
    let mut output = format!(
        "{:<6} {:<8} {:<5} {:<6} {}\n",
        "ID", "SIZE", "GEN", "MAPPED", "TITLE"
    );
    let mut windows: Vec<&velink_ipc::WindowInfo> = windows.iter().collect();
    windows.sort_by_key(|window| window.id);
    for window in windows {
        let size = format!("{}x{}", window.width, window.height);
        let mut title = window.title.clone();
        if window.popup {
            title.push_str(" [popup]");
        } else if window.dialog {
            title.push_str(if window.modal {
                " [dialog, modal]"
            } else {
                " [dialog]"
            });
        }
        output.push_str(&format!(
            "{:<6} {:<8} {:<5} {:<6} {}\n",
            window.id,
            size,
            window.generation,
            if window.mapped { "yes" } else { "no" },
            title
        ));
    }
    output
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
            DifferenceKind::SecretValue => {
                println!(
                    "! {}: {} has an inline value (move it to valueFrom.env or valueFrom.file)",
                    difference.application,
                    difference.expected.as_deref().unwrap_or("env.?")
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
        velink_env::audit_log(
            dir,
            "apply",
            &format!("applied {} application(s)", plan.applications.len()),
        );
    }
    Ok(())
}

fn run(dir: &Path, application: &str, detach: bool, dry_run: bool) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    if dry_run {
        return run_dry(&environment, application);
    }
    environment.apply()?;
    let resolved = environment.resolve(application)?;

    match resolved.runtime {
        RuntimePlacement::LocalNative => {
            if let Some(browser) = resolved.browser.as_deref() {
                let kind = parse_browser(browser).ok_or_else(|| {
                    CliError::Message(format!(
                        "{application}: unknown browser {browser} (use firefox or chromium)"
                    ))
                })?;
                let mut spec = LaunchSpec::browser(kind, &resolved.url);
                for (key, value) in environment.resolve_env(application)? {
                    spec = spec.with_env(key, value);
                }
                let mut runtime = LocalNativeRuntime::new();
                let process = runtime.create(&spec)?;
                println!("started {application} (pid {})", process.id);
                // The audit entry names the application only. Resolved
                // environment values (secrets included) are never recorded.
                velink_env::audit_log(dir, "run", &format!("started {application} (local-native)"));
                if !detach {
                    wait_for_exit(&mut runtime);
                }
                return Ok(());
            }
            let Some(gui) = resolved.gui.clone() else {
                return Err(CliError::Message(format!(
                    "{application}: set spec.browser or spec.gui for local-native applications"
                )));
            };
            // GUI programs run on the compositor's virtual display, so they
            // go through IPC instead of a directly spawned process.
            return run_gui(dir, application, &gui.program, &gui.args, None);
        }
        RuntimePlacement::LocalContainer => {
            let config = velink_runtime::ContainerConfig::from_env();
            if !cli_available(&config) {
                return Err(CliError::Message(format!(
                    "{} is not installed; set VELINK_CONTAINER_BIN or install Podman or Docker",
                    config.binary
                )));
            }
            let spec = container_spec(&environment, application)?;
            let mut runtime = ContainerRuntime::new(config);
            let process = runtime.create(&spec)?;
            println!("started {application} (pid {})", process.id);
            velink_env::audit_log(
                dir,
                "run",
                &format!("started {application} (local-container)"),
            );
            if !detach {
                wait_for_exit(&mut runtime);
            }
        }
        RuntimePlacement::Remote => {
            return Err(CliError::Message(format!(
                "{application}: remote placement is deployed with `velink deploy {application}`; \
                 interactive display (VDSP) is not implemented yet"
            )));
        }
    }
    Ok(())
}

/// Whether a host GUI program resolves on this machine: an existing
/// file for paths, otherwise a `PATH` lookup. Mirrors the container and
/// Cosign CLI availability checks.
fn gui_program_found(program: &str) -> bool {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|directory| directory.join(path).is_file()))
        .unwrap_or(false)
}

/// Print what `velink run` would launch without spawning anything,
/// contacting any daemon, or creating directories. Environment values
/// are never resolved or displayed, only names and sources (EC-12).
fn run_dry(environment: &Environment, application: &str) -> Result<(), CliError> {
    let resolved = environment.resolve(application)?;
    let env = environment.env_declarations(application)?;
    match resolved.runtime {
        RuntimePlacement::LocalNative => {
            if let Some(browser) = resolved.browser.as_deref() {
                parse_browser(browser).ok_or_else(|| {
                    CliError::Message(format!(
                        "{application}: unknown browser {browser} (use firefox or chromium)"
                    ))
                })?;
                println!("would run {application} (local-native browser {browser})");
                println!("  url: {}", resolved.url);
            } else if let Some(gui) = resolved.gui {
                println!("would run {application} (local-native gui)");
                println!("  program: {}", gui.program);
                if !gui.args.is_empty() {
                    println!("  args: {}", gui.args.join(" "));
                }
            } else {
                return Err(CliError::Message(format!(
                    "{application}: set spec.browser or spec.gui for local-native applications"
                )));
            }
        }
        RuntimePlacement::LocalContainer => {
            let image = resolved.image.clone().ok_or_else(|| {
                CliError::Message(format!(
                    "{application}: image is not pinned; set spec.image.digest and run velink lock"
                ))
            })?;
            println!("would run {application} (local-container)");
            println!("  image: {image}");
            if !resolved.command.is_empty() {
                println!("  command: {}", resolved.command.join(" "));
            }
            for mount in &resolved.mounts {
                println!("  mount: {} -> {}", mount.host.display(), mount.container);
            }
        }
        RuntimePlacement::Remote => {
            let remote = resolved.remote.as_ref().ok_or_else(|| {
                CliError::Message(format!(
                    "{application}: runtime placement is remote but runtime.remote is not set"
                ))
            })?;
            println!("would deploy {application} (remote)");
            println!("  endpoint: {}", remote.endpoint);
            println!("  template: {}", remote.template);
            if let Some(workspace) = &remote.workspace {
                println!("  workspace: {workspace}");
            }
            if let Some(ttl) = remote.ttl_seconds {
                println!("  ttl: {ttl}s");
            }
            println!("  next: velink deploy {application}");
        }
    }
    if !env.is_empty() {
        let rendered: Vec<String> = env
            .iter()
            .map(|(name, source)| format!("{name}={source}"))
            .collect();
        println!("  env: {}", rendered.join(", "));
    }
    println!("dry run: nothing was started");
    Ok(())
}
/// Run a manifest-declared host GUI program on the running compositor.
/// Values from `spec.env` are resolved here and travel with the IPC
/// request; the audit entry records only the application name.
fn run_gui(
    dir: &Path,
    application: &str,
    program: &str,
    args: &[String],
    socket: Option<&Path>,
) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let socket = compositor_socket_path(socket)?;
    let env = environment.resolve_env(application)?;
    launch_host_at(
        &socket,
        application,
        &std::iter::once(program.to_owned())
            .chain(args.iter().cloned())
            .collect::<Vec<_>>(),
        &env,
    )?;
    velink_env::audit_log(dir, "run", &format!("started {application} (gui)"));
    Ok(())
}

// ---------------------------------------------------------------------------
// exkes remote placement
// ---------------------------------------------------------------------------

/// One remote application selected for a command.
struct RemoteTarget {
    application: String,
    remote: velink_env::RemoteSpec,
}

/// Resolve `[APP]` / `--all` into remote-placed applications. Naming a
/// non-remote application is an error; `--all` silently skips them, which is
/// what a hybrid workspace needs.
fn remote_targets(
    environment: &Environment,
    application: Option<&str>,
    all: bool,
) -> Result<Vec<RemoteTarget>, CliError> {
    use velink_env::RuntimePlacement;

    if !all && application.is_none() {
        return Err(CliError::Message(
            "specify an application, or select every remote application with --all".to_owned(),
        ));
    }
    let names: Vec<String> = match application {
        Some(name) => vec![name.to_owned()],
        None => environment.application_names().map(str::to_owned).collect(),
    };
    let mut targets = Vec::new();
    for name in names {
        let resolved = environment.resolve(&name)?;
        if resolved.runtime != RuntimePlacement::Remote {
            if application.is_some() {
                return Err(CliError::Message(format!(
                    "{name} does not use the remote runtime (placement: {})",
                    resolved.runtime.as_str()
                )));
            }
            continue;
        }
        let Some(remote) = resolved.remote.clone() else {
            return Err(CliError::Message(format!(
                "{name}: runtime placement is remote but runtime.remote is not set"
            )));
        };
        targets.push(RemoteTarget {
            application: name,
            remote,
        });
    }
    Ok(targets)
}

/// exkes workspace name for an application: its own override, else the
/// Velink workspace name so one Velink workspace maps to one exkes workspace.
fn remote_workspace_name(environment: &Environment, remote: &velink_env::RemoteSpec) -> String {
    remote
        .workspace
        .clone()
        .unwrap_or_else(|| environment.workspace().metadata.name.clone())
}

fn remote_labels(
    environment: &Environment,
    application: &str,
) -> std::collections::BTreeMap<String, String> {
    let mut labels = std::collections::BTreeMap::new();
    labels.insert(
        "velink.workspace".to_owned(),
        environment.workspace().metadata.name.clone(),
    );
    labels.insert("velink.application".to_owned(), application.to_owned());
    labels
}

/// A runtime that still represents the application. STOPPED is reusable
/// (start it again); FAILED/EXPIRED/DELETING/DELETED are not.
fn reusable_runtime<'a>(
    runtimes: &'a [velink_runtime::remote::Runtime],
    application: &str,
) -> Option<&'a velink_runtime::remote::Runtime> {
    runtimes.iter().find(|runtime| {
        runtime
            .labels
            .get("velink.application")
            .is_some_and(|value| value == application)
            && !matches!(
                runtime.status.as_str(),
                "FAILED" | "EXPIRED" | "DELETING" | "DELETED"
            )
    })
}

fn is_running_status(status: &str) -> bool {
    matches!(status, "RUNNING" | "STARTING" | "STOPPING" | "DEGRADED")
}

/// Start a runtime, retrying the CONFLICT that exkes returns while the
/// controller is mid-transition. Velink and the controller both move the row
/// (CREATING -> STARTING) right after creation, so one retry window is
/// normal; anything else is returned immediately.
fn start_runtime_retrying<T: velink_runtime::remote::Transport>(
    client: &velink_runtime::remote::ExkesClient<T>,
    workspace_id: &str,
    runtime: velink_runtime::remote::Runtime,
) -> Result<velink_runtime::remote::Runtime, CliError> {
    const ATTEMPTS: u32 = 10;
    let mut last = runtime.clone();
    for attempt in 0..ATTEMPTS {
        match client.start_runtime(workspace_id, &last.id) {
            Ok(started) => return Ok(started),
            Err(error) if error.is_transition_conflict() => {
                std::thread::sleep(std::time::Duration::from_millis(1000));
                // Re-read: the controller may have completed the transition.
                if let Ok(current) = client.get_runtime(workspace_id, &last.id) {
                    if is_running_status(&current.status) {
                        return Ok(current);
                    }
                    last = current;
                }
                if attempt + 1 == ATTEMPTS {
                    return Err(error.into());
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(last)
}

/// Wait until exkes can attach runtimes to the workspace.
///
/// A fresh workspace is CREATING until the controller verifies its PVC
/// placement; a runtime created before that is rejected. Poll the workspace
/// rather than the runtime so the wait is independent of which application
/// triggers it. Returns the latest observation even on timeout so the caller
/// can report the real status.
fn await_workspace_ready<T: velink_runtime::remote::Transport>(
    client: &velink_runtime::remote::ExkesClient<T>,
    workspace: velink_runtime::remote::Workspace,
    ready_timeout_secs: u64,
) -> Result<velink_runtime::remote::Workspace, CliError> {
    use velink_runtime::remote::Workspace;

    fn attachable(workspace: &Workspace) -> bool {
        workspace.reusable() && workspace.ready()
    }

    if attachable(&workspace) || ready_timeout_secs == 0 {
        return Ok(workspace);
    }
    println!(
        "waiting for exkes workspace {} to be ready (up to {ready_timeout_secs}s)...",
        workspace.name
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(ready_timeout_secs);
    let mut latest = workspace;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(
            WORKSPACE_READY_POLL_MILLIS,
        ));
        let observed = client.find_workspaces(&latest.name)?;
        let Some(observed) = observed
            .into_iter()
            .find(|candidate| candidate.id == latest.id)
        else {
            return Err(CliError::Message(format!(
                "exkes workspace {} disappeared while waiting for it",
                latest.name
            )));
        };
        if attachable(&observed) {
            return Ok(observed);
        }
        latest = observed;
    }
    Err(CliError::Message(format!(
        "exkes workspace {} is still {} after {ready_timeout_secs}s; \
         run `velink deploy` again once it is READY",
        latest.name, latest.status
    )))
}

/// `velink deploy`: ensure the exkes workspace and a runtime per remote app,
/// then start it. Desired state only; exkes owns the pods.
fn deploy(
    dir: &Path,
    application: Option<&str>,
    all: bool,
    node: Option<&str>,
    dry_run: bool,
) -> Result<(), CliError> {
    deploy_with(
        dir,
        application,
        all,
        node,
        dry_run,
        &velink_runtime::remote::CurlTransport::from_env(),
    )
}

/// How long to wait for exkes to finish placing a new Workspace before a
/// runtime may attach. The controller normally takes a few seconds; the
/// bound keeps a broken controller from hanging the command forever.
const WORKSPACE_READY_TIMEOUT_SECS: u64 = 120;
const WORKSPACE_READY_POLL_MILLIS: u64 = 2000;

fn deploy_with<T: velink_runtime::remote::Transport>(
    dir: &Path,
    application: Option<&str>,
    all: bool,
    node: Option<&str>,
    dry_run: bool,
    transport: &T,
) -> Result<(), CliError> {
    deploy_with_waiter(
        dir,
        application,
        all,
        node,
        dry_run,
        transport,
        WORKSPACE_READY_TIMEOUT_SECS,
    )
}

/// [`deploy_with`] with a configurable readiness wait. Tests pass 0 to make
/// the wait a no-op and keep the stub response sequence deterministic.
fn deploy_with_waiter<T: velink_runtime::remote::Transport>(
    dir: &Path,
    application: Option<&str>,
    all: bool,
    node: Option<&str>,
    dry_run: bool,
    transport: &T,
    ready_timeout_secs: u64,
) -> Result<(), CliError> {
    use velink_runtime::remote::{ExkesClient, RemoteConfig, RuntimeRequest};

    let environment = Environment::load(dir)?;
    let mut targets = remote_targets(&environment, application, all)?;
    if targets.is_empty() {
        println!("no remote applications");
        return Ok(());
    }
    if let Some(node) = node {
        for target in &mut targets {
            target.remote.endpoint = node.to_owned();
        }
    }
    // One exkes workspace per (endpoint, workspace name).
    let mut groups: std::collections::BTreeMap<(String, String), Vec<RemoteTarget>> =
        std::collections::BTreeMap::new();
    for target in targets {
        let key = (
            target.remote.endpoint.clone(),
            remote_workspace_name(&environment, &target.remote),
        );
        groups.entry(key).or_default().push(target);
    }

    // Local layers are needed for export/cp even when the app runs remotely.
    if !dry_run {
        environment.apply()?;
    }

    let mut deployed = Vec::new();
    for ((endpoint, workspace_name), group) in groups {
        if dry_run {
            println!("would deploy to {endpoint} (exkes workspace {workspace_name})");
            for target in &group {
                let ttl = target
                    .remote
                    .ttl_seconds
                    .map(|ttl| format!(" ttl={ttl}s"))
                    .unwrap_or_default();
                println!(
                    "  {} template={}{ttl}",
                    target.application, target.remote.template
                );
            }
            continue;
        }
        let client = ExkesClient::new(RemoteConfig::new(&endpoint), transport.clone());
        let mut workspace_labels = std::collections::BTreeMap::new();
        workspace_labels.insert(
            "velink.workspace".to_owned(),
            environment.workspace().metadata.name.clone(),
        );
        let workspace = client.ensure_workspace(&workspace_name, &workspace_labels)?;
        let workspace = await_workspace_ready(&client, workspace, ready_timeout_secs)?;
        println!(
            "exkes workspace {} ({} [{}])",
            workspace.name, workspace.id, workspace.status
        );
        let existing = client.list_runtimes(&workspace.id)?;
        for target in &group {
            let labels = remote_labels(&environment, &target.application);
            let mut runtime = match reusable_runtime(&existing, &target.application) {
                Some(runtime) => {
                    println!(
                        "{}: reusing runtime {} [{}]",
                        target.application, runtime.id, runtime.status
                    );
                    runtime.clone()
                }
                None => {
                    let request = RuntimeRequest {
                        template_id: target.remote.template.clone(),
                        ttl_seconds: target.remote.ttl_seconds,
                        labels,
                    };
                    // No Idempotency-Key: exkes stores keys permanently, so a
                    // later deploy must be able to create a fresh runtime.
                    let runtime = match client.create_runtime(&workspace.id, &request, None) {
                        Ok(runtime) => runtime,
                        Err(error) if error.is_workspace_not_ready() => {
                            return Err(CliError::Message(format!(
                                "{endpoint}: exkes workspace {workspace_name} is still being \
                                 prepared (status {}) — run `velink deploy` again once it is READY",
                                workspace.status
                            )));
                        }
                        Err(error) => return Err(error.into()),
                    };
                    println!(
                        "{}: created runtime {} [{}]",
                        target.application, runtime.id, runtime.status
                    );
                    runtime
                }
            };
            if !is_running_status(&runtime.status) {
                runtime = start_runtime_retrying(&client, &workspace.id, runtime)?;
                println!(
                    "{}: start requested, now [{}]",
                    target.application, runtime.status
                );
            }
            deployed.push((
                endpoint.clone(),
                workspace.name.clone(),
                workspace.id.clone(),
                target.application.clone(),
                runtime.id.clone(),
                runtime.status.clone(),
            ));
        }
    }
    if dry_run {
        println!("dry run: nothing was sent to exkes");
        return Ok(());
    }
    write_remote_record(dir, &deployed)?;
    velink_env::audit_log(
        dir,
        "deploy",
        &format!("deployed {} application(s) to exkes", deployed.len()),
    );
    Ok(())
}

/// Remember the runtimes this workspace deployed so `velink status` can show
/// them without calling exkes. Only ids and statuses are stored.
fn write_remote_record(
    dir: &Path,
    deployed: &[(String, String, String, String, String, String)],
) -> Result<(), CliError> {
    let path = dir.join(".velink").join("remote.json");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut deployments = serde_json::Map::new();
    for (endpoint, workspace_name, workspace_id, application, runtime_id, status) in deployed {
        let key = format!("{endpoint}#{workspace_name}");
        let entry = deployments.entry(key).or_insert_with(|| {
            serde_json::json!({
                "endpoint": endpoint,
                "workspaceName": workspace_name,
                "workspaceId": workspace_id,
                "applications": {},
            })
        });
        entry["applications"][application] = serde_json::json!({
            "runtimeId": runtime_id,
            "status": status,
        });
    }
    let document = serde_json::json!({ "deployments": deployments });
    let text = serde_json::to_string_pretty(&document)
        .map_err(|error| CliError::Message(error.to_string()))?;
    fs::write(&path, format!("{text}\n"))?;
    Ok(())
}

/// `velink remote ...`: inspect and stop what `deploy` created. These are the
/// only commands that talk to exkes, so `status` stays local and fast.
fn remote(dir: &Path, command: RemoteCommand) -> Result<(), CliError> {
    remote_with(
        dir,
        command,
        &velink_runtime::remote::CurlTransport::from_env(),
    )
}

fn remote_with<T: velink_runtime::remote::Transport>(
    dir: &Path,
    command: RemoteCommand,
    transport: &T,
) -> Result<(), CliError> {
    use velink_runtime::remote::{ExkesClient, RemoteConfig};

    let (application, all, node, action) = match command {
        RemoteCommand::Status {
            application,
            all,
            node,
        } => (application, all, node, "status"),
        RemoteCommand::Stop {
            application,
            all,
            node,
        } => (application, all, node, "stop"),
        RemoteCommand::Delete {
            application,
            all,
            node,
        } => (application, all, node, "delete"),
        RemoteCommand::Shell {
            application,
            node,
            cols,
            rows,
            command,
        } => {
            return remote_shell(
                dir,
                application.as_deref(),
                node.as_deref(),
                cols,
                rows,
                command.as_deref(),
            );
        }
    };
    let environment = Environment::load(dir)?;
    let mut targets = remote_targets(&environment, application.as_deref(), all)?;
    if targets.is_empty() {
        println!("no remote applications");
        return Ok(());
    }
    if let Some(node) = node {
        for target in &mut targets {
            target.remote.endpoint = node.clone();
        }
    }
    let mut changed = 0;
    for target in &targets {
        let workspace_name = remote_workspace_name(&environment, &target.remote);
        let client = ExkesClient::new(
            RemoteConfig::new(&target.remote.endpoint),
            transport.clone(),
        );
        let workspaces = client.find_workspaces(&workspace_name)?;
        let Some(workspace) = workspaces
            .into_iter()
            .find(|workspace| workspace.reusable())
        else {
            println!(
                "{}: no exkes workspace {workspace_name} at {}",
                target.application, target.remote.endpoint
            );
            continue;
        };
        let runtimes = client.list_runtimes(&workspace.id)?;
        let Some(runtime) = reusable_runtime(&runtimes, &target.application) else {
            println!(
                "{}: no runtime in exkes workspace {}",
                target.application, workspace.name
            );
            continue;
        };
        match action {
            "status" => println!(
                "{}: {} [{}]{}",
                target.application,
                runtime.id,
                runtime.status,
                runtime
                    .pod_name
                    .as_deref()
                    .map(|pod| format!(" pod={pod}"))
                    .unwrap_or_default()
            ),
            "stop" => {
                if matches!(runtime.status.as_str(), "STOPPED" | "STOPPING") {
                    println!(
                        "{}: already {} [{}]",
                        target.application, runtime.status, runtime.id
                    );
                } else {
                    let stopped = client.stop_runtime(&workspace.id, &runtime.id)?;
                    println!(
                        "{}: stop requested, now [{}] ({})",
                        target.application, stopped.status, stopped.id
                    );
                    changed += 1;
                }
            }
            _ => {
                let deleted = client.delete_runtime(&workspace.id, &runtime.id)?;
                println!(
                    "{}: delete requested, now [{}] ({})",
                    target.application, deleted.status, deleted.id
                );
                changed += 1;
            }
        }
    }
    if changed > 0 {
        let verbs: Vec<&str> = targets
            .iter()
            .map(|target| target.application.as_str())
            .collect();
        velink_env::audit_log(
            dir,
            action,
            &format!("{changed} remote runtime(s): {}", verbs.join(", ")),
        );
    }
    Ok(())
}

/// `velink remote shell`: open a terminal on a deployed runtime.
///
/// exkes issues a single-use token; the gateway relays the WebSocket to the
/// runtime agent. This is the first working path from Velink into a remote
/// runtime (screen transport is still VDSP work).
fn remote_shell(
    dir: &Path,
    application: Option<&str>,
    node: Option<&str>,
    cols: u16,
    rows: u16,
    command: Option<&str>,
) -> Result<(), CliError> {
    use velink_runtime::remote::{ExkesClient, RemoteConfig};
    use velink_runtime::terminal;

    let environment = Environment::load(dir)?;
    let mut targets = remote_targets(&environment, application, false)?;
    if targets.len() != 1 {
        return Err(CliError::Message(
            "specify one remote application to open a shell on".to_owned(),
        ));
    }
    let mut target = targets.remove(0);
    if let Some(node) = node {
        target.remote.endpoint = node.to_owned();
    }
    let workspace_name = remote_workspace_name(&environment, &target.remote);
    let client = ExkesClient::new(
        RemoteConfig::new(&target.remote.endpoint),
        velink_runtime::remote::CurlTransport::from_env(),
    );
    let workspaces = client.find_workspaces(&workspace_name)?;
    let Some(workspace) = workspaces
        .into_iter()
        .find(|workspace| workspace.reusable())
    else {
        return Err(CliError::Message(format!(
            "{}: no exkes workspace {workspace_name} at {}",
            target.application, target.remote.endpoint
        )));
    };
    let runtimes = client.list_runtimes(&workspace.id)?;
    let Some(runtime) = reusable_runtime(&runtimes, &target.application) else {
        return Err(CliError::Message(format!(
            "{}: no runtime in exkes workspace {}; run `velink deploy {}` first",
            target.application, workspace.name, target.application
        )));
    };
    if runtime.status != "RUNNING" {
        return Err(CliError::Message(format!(
            "{}: runtime {} is {}; wait for RUNNING before opening a shell",
            target.application, runtime.id, runtime.status
        )));
    }

    let gateway = velink_runtime::remote::terminal_gateway_url(&target.remote.endpoint);
    // The gateway refuses admission until the controller records a Ready
    // observation for a runtime that just started; that window closes by
    // itself, so mint a new token per attempt instead of failing outright.
    let connection = terminal::connect_admitting(
        || {
            client
                .create_terminal_session(&runtime.id)
                .map(|issued| terminal::TerminalSession {
                    token: issued.token,
                    expires_in_secs: None,
                })
                .map_err(|error| terminal::TerminalError::Connect(error.to_string()))
        },
        &gateway,
        (cols, rows),
        8,
        std::time::Duration::from_secs(2),
    )?;
    let code = terminal::run_once(&connection, command, std::time::Duration::from_millis(10))?;
    velink_env::audit_log(
        dir,
        "remote-shell",
        &format!("{} runtime {}", target.application, runtime.id),
    );
    if code == 0 {
        Ok(())
    } else {
        Err(CliError::Message(format!(
            "{}: remote shell exited with {code}",
            target.application
        )))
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
fn container_spec(environment: &Environment, application: &str) -> Result<LaunchSpec, CliError> {
    let resolved = environment.resolve(application)?;
    let image = resolved.image.clone().ok_or_else(|| {
        CliError::Message(format!(
            "{application}: image is not pinned; set spec.image.digest and run velink lock"
        ))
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
    for (key, value) in environment.resolve_env(application)? {
        spec = spec.with_env(key, value);
    }
    // Containerized desktop apps publish their VNC port on loopback so the
    // viewer can connect with `vnc://127.0.0.1:<port>`.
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

#[derive(Clone, Copy, Debug, Default)]
struct RepairOptions {
    dry_run: bool,
    relock: bool,
    strays: bool,
}

/// Bring the running environment back in line with the definition without
/// touching user data.
///
/// Repairable drift is limited to things the definition can recreate:
/// missing configuration/data/cache directories and containers that are
/// defined but not running. Manifest drift is never adopted silently; pass
/// `--relock` when the changed manifests are the new intended state.
fn repair(dir: &Path, application: Option<&str>, options: RepairOptions) -> Result<(), CliError> {
    repair_with(dir, application, options, &mut ContainerRuntime::from_env())
}

fn repair_with(
    dir: &Path,
    application: Option<&str>,
    options: RepairOptions,
    runtime: &mut ContainerRuntime,
) -> Result<(), CliError> {
    use velink_env::RuntimePlacement;

    let environment = Environment::load(dir)?;
    if let Some(name) = application {
        // Fail precisely on typos before changing anything.
        environment.resolve(name)?;
    }

    if options.relock {
        if options.dry_run {
            println!("would relock {}", environment.lock_path().display());
        } else {
            let lock = environment.computed_lock()?;
            let path = environment.write_lock(&lock)?;
            println!(
                "relocked {} application(s) -> {}",
                lock.applications.len(),
                path.display()
            );
        }
    }

    // Missing layer directories are recreated idempotently. `apply` never
    // removes or rewrites existing data, so user data is preserved.
    let plan = environment.plan()?;
    let missing: Vec<&PathBuf> = plan
        .applications
        .iter()
        .flat_map(|app| app.mounts.iter().map(|mount| &mount.host))
        .filter(|path| !path.exists())
        .collect();
    if !options.dry_run {
        environment.apply()?;
    }
    if options.dry_run {
        if missing.is_empty() {
            println!("environment layers: ready");
        } else {
            println!("would create {} layer director(ies)", missing.len());
        }
    } else if !missing.is_empty() {
        println!("created {} layer director(ies)", missing.len());
    }

    let committed = environment.read_lock().ok();
    let differences = committed
        .as_ref()
        .map(|lock| environment.verify(lock, false))
        .transpose()?;
    let drifted: std::collections::HashSet<&str> = differences
        .as_ref()
        .map(|items| items.iter().map(|item| item.application.as_str()).collect())
        .unwrap_or_default();

    let names: Vec<String> = match application {
        Some(name) => vec![name.to_owned()],
        None => environment.application_names().map(str::to_owned).collect(),
    };
    // Workspace-wide repair covers a hybrid mix: local applications are
    // reconciled here, remote ones are skipped (exkes owns them). An
    // explicitly named remote application is still reported as unresolved
    // so the caller knows nothing was repaired for it.
    let explicit_target = application.is_some();

    // A missing container CLI means "unknown", not "stopped". Never start
    // something without observing whether it is already running.
    let running = if runtime.cli_available() {
        runtime.list().ok()
    } else {
        None
    };

    let mut unresolved = 0usize;
    let mut started = 0usize;
    let mut strays_stopped = 0usize;
    for name in &names {
        let resolved = environment.resolve(name)?;
        if committed.is_none() {
            println!("{name}: blocked (no velink.lock; run velink lock)");
            unresolved += 1;
            continue;
        }
        if drifted.contains(name.as_str()) {
            println!(
                "{name}: blocked (manifest differs from velink.lock; run velink lock or repair --relock)"
            );
            unresolved += 1;
            continue;
        }
        match resolved.runtime {
            RuntimePlacement::LocalNative => {
                if let Some(gui) = resolved.gui {
                    // The program runs on the machine that runs it, and
                    // repair already acts locally, so a missing program is
                    // a typo worth failing on. Managed lifecycle stays out
                    // of scope: gui apps are not daemons repair restarts.
                    if gui_program_found(&gui.program) {
                        println!("{name}: gui {} (not managed by repair)", gui.program);
                    } else {
                        println!("{name}: gui program {} not found", gui.program);
                        unresolved += 1;
                    }
                } else {
                    println!("{name}: local-native (not managed by repair)");
                }
            }
            RuntimePlacement::Remote => {
                if explicit_target {
                    println!("{name}: remote (requires exkes; cannot repair here)");
                    unresolved += 1;
                } else {
                    println!("{name}: remote (skipped; requires exkes)");
                }
            }
            RuntimePlacement::LocalContainer => {
                match running
                    .as_ref()
                    .map(|containers| containers.iter().any(|c| &c.application == name))
                {
                    Some(true) => println!("{name}: running"),
                    Some(false) if options.dry_run => println!("{name}: would start"),
                    Some(false) => {
                        let spec = container_spec(&environment, name)?;
                        let process = runtime.create(&spec)?;
                        println!("{name}: started (pid {})", process.id);
                        started += 1;
                    }
                    None => {
                        println!(
                            "{name}: unknown ({} is not available; set VELINK_CONTAINER_BIN or install Podman or Docker)",
                            runtime.binary_name()
                        );
                        unresolved += 1;
                    }
                }
            }
        }
    }

    if let Some(containers) = &running {
        let mut stray_apps: Vec<&str> = containers
            .iter()
            .filter(|container| environment.application(&container.application).is_none())
            .map(|container| container.application.as_str())
            .collect();
        stray_apps.sort_unstable();
        stray_apps.dedup();
        for stray in stray_apps {
            if !options.strays {
                println!("stray: {stray} (run repair --strays to stop)");
                continue;
            }
            if options.dry_run {
                println!("would stop stray {stray}");
                continue;
            }
            for name in runtime.remove_by_application(stray)? {
                println!("stopped stray {name}");
                strays_stopped += 1;
            }
        }
    }

    if unresolved > 0 {
        if !options.dry_run {
            velink_env::audit_log(
                dir,
                "repair",
                &format!(
                    "incomplete: started {started}, strays stopped {strays_stopped}, unresolved {unresolved}"
                ),
            );
        }
        return Err(CliError::RepairIncomplete(unresolved));
    }
    if !options.dry_run {
        println!("repair complete");
        velink_env::audit_log(
            dir,
            "repair",
            &format!("complete: started {started}, strays stopped {strays_stopped}"),
        );
    }
    Ok(())
}

/// Rebuild containers from the approved definition: stop first, then start
/// again from the same image and mounts. User data lives outside the
/// container, so rebuilding does not remove it (SS-07, RC-05).
fn recreate(
    dir: &Path,
    application: Option<&str>,
    all: bool,
    dry_run: bool,
) -> Result<(), CliError> {
    recreate_with(
        dir,
        application,
        all,
        dry_run,
        &mut ContainerRuntime::from_env(),
    )
}

fn recreate_with(
    dir: &Path,
    application: Option<&str>,
    all: bool,
    dry_run: bool,
    runtime: &mut ContainerRuntime,
) -> Result<(), CliError> {
    use velink_env::RuntimePlacement;

    let environment = Environment::load(dir)?;
    let selected: Vec<String> = if all {
        environment.application_names().map(str::to_owned).collect()
    } else if let Some(name) = application {
        environment.resolve(name)?;
        vec![name.to_owned()]
    } else {
        return Err(CliError::Message(
            "specify an application, or select every container application with --all".to_owned(),
        ));
    };

    // Resolve and validate every target before stopping anything. A
    // manifest that no longer matches the lockfile could otherwise leave a
    // running app destroyed and unrecoverable.
    let committed = environment.read_lock().ok();
    let differences = committed
        .as_ref()
        .map(|lock| environment.verify(lock, false))
        .transpose()?
        .unwrap_or_default();
    let drifted: std::collections::HashSet<&str> = differences
        .iter()
        .map(|difference| difference.application.as_str())
        .collect();

    let mut targets: Vec<String> = Vec::new();
    for name in &selected {
        let resolved = environment.resolve(name)?;
        match resolved.runtime {
            RuntimePlacement::LocalContainer => {
                if committed.is_none() {
                    return Err(CliError::Message(format!(
                        "{name}: no velink.lock; run velink lock first"
                    )));
                }
                if drifted.contains(name.as_str()) {
                    return Err(CliError::Message(format!(
                        "{name}: manifest differs from velink.lock; run velink lock or repair --relock"
                    )));
                }
                targets.push(name.clone());
            }
            RuntimePlacement::LocalNative if all => {
                println!("{name}: local-native (skipped)");
            }
            RuntimePlacement::Remote if all => {
                println!("{name}: remote (skipped; requires exkes)");
            }
            RuntimePlacement::LocalNative => {
                return Err(CliError::Message(format!(
                    "{name} does not use the container runtime"
                )));
            }
            RuntimePlacement::Remote => {
                return Err(CliError::Unsupported(format!(
                    "{name}: remote placement requires exkes, which is not configured"
                )));
            }
        }
    }
    if targets.is_empty() {
        println!("no container applications");
        return Ok(());
    }

    if !runtime.cli_available() {
        return Err(CliError::Message(format!(
            "{} is not installed; set VELINK_CONTAINER_BIN or install Podman or Docker",
            runtime.binary_name()
        )));
    }

    if dry_run {
        for name in &targets {
            println!("would recreate {name}");
        }
        return Ok(());
    }

    // Recreate the layer directories if they went missing while the
    // container was stopped, then replace each container.
    environment.apply()?;
    for name in &targets {
        for stopped in runtime.remove_by_application(name)? {
            println!("stopped {stopped}");
        }
        let spec = container_spec(&environment, name)?;
        let process = runtime.create(&spec)?;
        println!("recreated {name} (pid {})", process.id);
    }
    velink_env::audit_log(
        dir,
        "recreate",
        &format!("recreated {}", targets.join(", ")),
    );
    Ok(())
}

/// Copy a file or directory between the host and an application's declared
/// storage mount. The container path is never interpreted as a host path, so
/// `..` and symlinks cannot escape the mount.
fn cp(dir: &Path, source: &str, destination: &str, live: bool) -> Result<(), CliError> {
    if live {
        return cp_live(dir, source, destination, &ContainerRuntime::from_env());
    }
    cp_layer(dir, source, destination)
}

/// Copy through a running container (`podman cp`), for paths outside the
/// declared storage mounts or when the app is running.
fn cp_live(
    dir: &Path,
    source: &str,
    destination: &str,
    runtime: &ContainerRuntime,
) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let source_app = split_app_path(&environment, source);
    let destination_app = split_app_path(&environment, destination);
    let (application, path, into) = match (source_app, destination_app) {
        (Some((application, container)), None) => (application, container, false),
        (None, Some((application, container))) => (application, container, true),
        (Some(_), Some(_)) => {
            return Err(CliError::Message(
                "copying between applications is not supported".to_owned(),
            ));
        }
        (None, None) => {
            return Err(CliError::Message(
                "one side must be application:/path".to_owned(),
            ));
        }
    };
    let resolved = environment.resolve(&application)?;
    if resolved.runtime != velink_env::RuntimePlacement::LocalContainer {
        return Err(CliError::Message(format!(
            "{application}: --live needs a running container"
        )));
    }
    if !runtime.cli_available() {
        return Err(CliError::Message(format!(
            "{} is not installed; set VELINK_CONTAINER_BIN",
            runtime.binary_name()
        )));
    }
    let path = normalize_container_path(&path);
    let names = if into {
        runtime.copy_into_application(&application, Path::new(source), &path)?
    } else {
        runtime.copy_from_application(&application, &path, Path::new(destination))?
    };
    if names.is_empty() {
        return Err(CliError::Message(format!(
            "{application} has no running container"
        )));
    }
    for name in &names {
        println!("copied {application} ({name}):{path}");
    }
    velink_env::audit_log(dir, "cp", &format!("{source} -> {destination} (live)"));
    Ok(())
}

fn cp_layer(dir: &Path, source: &str, destination: &str) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let source_app = split_app_path(&environment, source);
    let destination_app = split_app_path(&environment, destination);
    let (application, container, incoming) = match (source_app, destination_app) {
        (Some((application, container)), None) => (application, container, false),
        (None, Some((application, container))) => (application, container, true),
        (Some(_), Some(_)) => {
            return Err(CliError::Message(
                "copying between applications is not supported".to_owned(),
            ));
        }
        (None, None) => {
            return Err(CliError::Message(
                "one side must be application:/mount/path".to_owned(),
            ));
        }
    };

    let resolved = environment.resolve(&application)?;
    let path = normalize_container_path(&container);
    let mount = find_storage_mount(&resolved.mounts, &path)?;
    let relative = storage_relative(mount, &path);
    let app_path = join_within(&mount.host, relative)?;
    reject_symlink_components(&mount.host, relative)?;

    if incoming {
        let host_path = PathBuf::from(source);
        copy_path(&host_path, &app_path)?;
        println!("copied {} -> {}:{}", host_path.display(), application, path);
    } else {
        let host_path = PathBuf::from(destination);
        copy_path(&app_path, &host_path)?;
        println!("copied {}:{} -> {}", application, path, host_path.display());
    }
    velink_env::audit_log(dir, "cp", &format!("{source} -> {destination}"));
    Ok(())
}

/// `application:/mount/path` when the prefix names a workspace application.
fn split_app_path(environment: &Environment, value: &str) -> Option<(String, String)> {
    let (application, path) = value.split_once(':')?;
    environment.application(application)?;
    Some((application.to_owned(), path.to_owned()))
}

fn normalize_container_path(path: &str) -> String {
    let mut parts = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            component => parts.push(component),
        }
    }
    format!("/{}", parts.join("/"))
}

fn find_storage_mount<'a>(
    mounts: &'a [velink_env::MountPlan],
    path: &str,
) -> Result<&'a velink_env::MountPlan, CliError> {
    mounts
        .iter()
        .filter(|mount| {
            let base = mount.container.trim_end_matches('/');
            !base.is_empty() && (path == base || path.starts_with(&format!("{base}/")))
        })
        .max_by_key(|mount| mount.container.len())
        .ok_or_else(|| {
            CliError::Message(format!(
                "{path} is not inside a declared storage mount (mounts: {})",
                mounts
                    .iter()
                    .map(|mount| mount.container.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

fn storage_relative<'a>(mount: &velink_env::MountPlan, path: &'a str) -> &'a str {
    let base = mount.container.trim_end_matches('/');
    path.strip_prefix(base)
        .unwrap_or("")
        .trim_start_matches('/')
}

fn join_within(base: &Path, relative: &str) -> Result<PathBuf, CliError> {
    use std::path::Component;

    let mut result = base.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => result.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if result == base || !result.starts_with(base) {
                    return Err(CliError::Message(
                        "path escapes the storage mount".to_owned(),
                    ));
                }
                result.pop();
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(CliError::Message(
                    "path must be relative to the storage mount".to_owned(),
                ));
            }
        }
    }
    Ok(result)
}

/// Refuse to traverse a symlink inside an application mount. This prevents a
/// crafted layer from turning `app:/config/out` into a host path.
fn reject_symlink_components(base: &Path, relative: &str) -> Result<(), CliError> {
    use std::path::Component;

    let mut current = base.to_path_buf();
    for component in Path::new(relative).components() {
        let Component::Normal(part) = component else {
            continue;
        };
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(CliError::Message(format!(
                    "refusing to follow symlink {}",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(CliError::Io(error)),
        }
    }
    Ok(())
}

fn copy_path(source: &Path, destination: &Path) -> Result<(), CliError> {
    let metadata = std::fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err(CliError::Message(format!(
            "refusing to copy symlink {}",
            source.display()
        )));
    }
    if metadata.is_dir() {
        std::fs::create_dir_all(destination)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_path(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else if metadata.is_file() {
        let destination = if destination.is_dir() {
            destination.join(source.file_name().unwrap_or_default())
        } else {
            destination.to_path_buf()
        };
        if let Some(parent) = destination.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::copy(source, &destination)?;
    } else {
        return Err(CliError::Message(format!(
            "unsupported file type: {}",
            source.display()
        )));
    }
    Ok(())
}

fn stop(dir: &Path, application: Option<&str>, all: bool, stray: bool) -> Result<(), CliError> {
    let empty = if stray {
        "no stray containers"
    } else {
        "no running containers"
    };
    control(
        dir,
        application,
        all,
        stray,
        "stopped",
        empty,
        |runtime, target| runtime.remove_by_application(target),
    )
}

/// Print `logs` output for an application's running containers.
/// Read-only like `status`: no audit entry, exit 0 when idle.
fn logs(dir: &Path, application: &str, tail: Option<usize>) -> Result<(), CliError> {
    logs_with(dir, application, tail, &ContainerRuntime::from_env())
}

/// [`logs`] with an injected runtime, so tests do not depend on the
/// process environment or an installed container CLI.
fn logs_with(
    dir: &Path,
    application: &str,
    tail: Option<usize>,
    runtime: &ContainerRuntime,
) -> Result<(), CliError> {
    use velink_env::RuntimePlacement;

    let environment = Environment::load(dir)?;
    let resolved = environment.resolve(application)?;
    if !matches!(resolved.runtime, RuntimePlacement::LocalContainer) {
        return Err(CliError::Message(format!(
            "{application} does not use the container runtime"
        )));
    }
    if !runtime.cli_available() {
        return Err(CliError::Message(format!(
            "{} is not installed; set VELINK_CONTAINER_BIN or install Podman or Docker",
            runtime.binary_name()
        )));
    }
    let entries = runtime.logs_by_application(application, tail)?;
    if entries.is_empty() {
        println!("no running containers for {application}");
        return Ok(());
    }
    for (name, output) in &entries {
        if entries.len() > 1 {
            println!("== {name} ==");
        }
        print!("{output}");
        if !output.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

/// Run a command in an application's running containers. Unlike `logs`,
/// this can change container state, so it is audited (command only,
/// never output).
fn exec(dir: &Path, application: &str, command: &[String]) -> Result<(), CliError> {
    exec_with(dir, application, command, &ContainerRuntime::from_env())
}

/// [`exec`] with an injected runtime, so tests do not depend on the
/// process environment or an installed container CLI.
fn exec_with(
    dir: &Path,
    application: &str,
    command: &[String],
    runtime: &ContainerRuntime,
) -> Result<(), CliError> {
    use velink_env::RuntimePlacement;

    let environment = Environment::load(dir)?;
    let resolved = environment.resolve(application)?;
    if !matches!(resolved.runtime, RuntimePlacement::LocalContainer) {
        return Err(CliError::Message(format!(
            "{application} does not use the container runtime"
        )));
    }
    if !runtime.cli_available() {
        return Err(CliError::Message(format!(
            "{} is not installed; set VELINK_CONTAINER_BIN or install Podman or Docker",
            runtime.binary_name()
        )));
    }
    let entries = runtime.exec_in_application(application, command)?;
    if entries.is_empty() {
        println!("no running containers for {application}");
        return Ok(());
    }
    for (name, output) in &entries {
        if entries.len() > 1 {
            println!("== {name} ==");
        }
        print!("{output}");
        if !output.ends_with('\n') {
            println!();
        }
    }
    velink_env::audit_log(
        dir,
        "exec",
        &format!("{application}: {}", command.join(" ")),
    );
    Ok(())
}

/// Freeze running containers for an application (cgroup freezer).
/// Shared with the desktop GUI.
pub fn suspend(
    dir: &Path,
    application: Option<&str>,
    all: bool,
    stray: bool,
) -> Result<(), CliError> {
    let empty = if stray {
        "no stray containers"
    } else {
        "no running containers"
    };
    control(
        dir,
        application,
        all,
        stray,
        "suspended",
        empty,
        |runtime, target| runtime.suspend_by_application(target),
    )
}

/// Thaw containers frozen with suspend. Shared with the desktop GUI.
pub fn resume(
    dir: &Path,
    application: Option<&str>,
    all: bool,
    stray: bool,
) -> Result<(), CliError> {
    let empty = if stray {
        "no stray containers"
    } else {
        "no suspended containers"
    };
    control(
        dir,
        application,
        all,
        stray,
        "resumed",
        empty,
        |runtime, target| runtime.resume_by_application(target),
    )
}

/// Run a container control operation (`stop`, `suspend`, `resume`) against
/// one application, every container application, or stray containers.
/// Which containers a control command applies to.
struct TargetSel<'a> {
    application: Option<&'a str>,
    all: bool,
    stray: bool,
}

fn control(
    dir: &Path,
    application: Option<&str>,
    all: bool,
    stray: bool,
    past: &str,
    empty: &str,
    act: impl Fn(&ContainerRuntime, &str) -> Result<Vec<String>, velink_runtime::RuntimeError>,
) -> Result<(), CliError> {
    control_with(
        dir,
        TargetSel {
            application,
            all,
            stray,
        },
        past,
        empty,
        &ContainerRuntime::from_env(),
        act,
    )
}

/// [`control`] with an injected runtime, so tests do not depend on the
/// process environment or an installed container CLI.
fn control_with(
    dir: &Path,
    selection: TargetSel<'_>,
    past: &str,
    empty: &str,
    runtime: &ContainerRuntime,
    act: impl Fn(&ContainerRuntime, &str) -> Result<Vec<String>, velink_runtime::RuntimeError>,
) -> Result<(), CliError> {
    let TargetSel {
        application,
        all,
        stray,
    } = selection;
    use velink_env::RuntimePlacement;

    fn missing_cli(runtime: &ContainerRuntime) -> Result<(), CliError> {
        Err(CliError::Message(format!(
            "{} is not installed; set VELINK_CONTAINER_BIN or install Podman or Docker",
            runtime.binary_name()
        )))
    }

    let environment = Environment::load(dir)?;
    // Resolve first so typos fail precisely, before any runtime is touched.
    // The CLI gate comes after selection; listing strays and running
    // actions are the only steps that need it.
    let mut targets: Vec<String> = if stray {
        let _ = application;
        Vec::new()
    } else if all {
        environment.application_names().map(str::to_owned).collect()
    } else if let Some(application) = application {
        let resolved = environment.resolve(application)?;
        if !matches!(resolved.runtime, RuntimePlacement::LocalContainer) {
            return Err(CliError::Message(format!(
                "{application} does not use the container runtime"
            )));
        }
        vec![application.to_owned()]
    } else {
        return Err(CliError::Message(
            "specify an application, or select with --all or --stray".to_owned(),
        ));
    };
    if !runtime.cli_available() {
        return missing_cli(runtime);
    }
    if stray {
        // Stray containers carry Velink labels but belong to no workspace
        // application (orphans from a dead shell, renamed apps, ...).
        // They are containers by construction, so no placement check applies.
        let mut apps: Vec<String> = runtime
            .list()?
            .into_iter()
            .map(|container| container.application)
            .filter(|app| environment.application(app).is_none())
            .collect();
        apps.sort();
        apps.dedup();
        targets = apps;
    }
    let mut affected = 0;
    let mut acted_on: Vec<&str> = Vec::new();
    for target in &targets {
        if !stray {
            let resolved = environment.resolve(target)?;
            if !matches!(resolved.runtime, RuntimePlacement::LocalContainer) {
                // Hybrid workspaces mix container and remote applications;
                // workspace-wide control only touches local containers.
                continue;
            }
            acted_on.push(target.as_str());
        }
        for name in act(runtime, target)? {
            println!("{past} {name}");
            affected += 1;
        }
    }
    if affected == 0 {
        println!("{empty}");
    }
    velink_env::audit_log(
        dir,
        past,
        &format!(
            "{affected} container(s): {}",
            if stray {
                targets.join(", ")
            } else {
                acted_on.join(", ")
            }
        ),
    );
    Ok(())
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
            velink_env::audit_log(dir, "snapshot", &format!("created {}", snapshot.name));
        }
        SnapshotCommand::Restore { name } => {
            let snapshot = environment.restore_snapshot(&name)?;
            println!("restored {} from {}", name, snapshot.path.display());
            velink_env::audit_log(dir, "snapshot", &format!("restored {name}"));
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

#[derive(Subcommand, Debug)]
pub enum SecretCommand {
    /// Store a secret. The value is read from stdin so it never lands in
    /// the shell history or the process list.
    Set {
        /// Name referenced by `valueFrom.secret` in a manifest.
        name: String,
    },
    /// List the stored secret names. Values are never printed.
    List,
    /// Remove a stored secret.
    Rm { name: String },
}

fn secret(dir: &Path, command: SecretCommand) -> Result<(), CliError> {
    let mut store =
        velink_env::SecretStore::load(dir).map_err(|error| CliError::Message(error.to_string()))?;
    match command {
        SecretCommand::Set { name } => {
            let mut value = String::new();
            io::stdin()
                .read_to_string(&mut value)
                .map_err(CliError::Io)?;
            secret_set_with(dir, &mut store, &name, &value)?;
            println!("stored secret {}", name.trim());
        }
        SecretCommand::List => {
            let names = store.names();
            if names.is_empty() {
                println!("no secrets stored");
            } else {
                for name in names {
                    println!("{name}");
                }
            }
        }
        SecretCommand::Rm { name } => {
            store
                .remove(dir, &name)
                .map_err(|error| CliError::Message(error.to_string()))?;
            println!("removed secret {name}");
            velink_env::audit_log(dir, "secret_rm", &name);
        }
    }
    Ok(())
}

/// Validate and persist one secret. The value is trimmed of trailing
/// newlines only; audit records the name, never the value.
fn secret_set_with(
    dir: &Path,
    store: &mut velink_env::SecretStore,
    name: &str,
    value: &str,
) -> Result<(), CliError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CliError::Message(
            "secret name must not be empty".to_owned(),
        ));
    }
    let value = value.trim_end_matches(['\r', '\n']).to_owned();
    if value.is_empty() {
        return Err(CliError::Message(
            "read an empty secret from stdin; nothing stored".to_owned(),
        ));
    }
    store
        .set(dir, name, &value)
        .map_err(|error| CliError::Message(error.to_string()))?;
    velink_env::audit_log(dir, "secret_set", name);
    Ok(())
}

fn rollback(dir: &Path, to: Option<String>) -> Result<(), CliError> {
    let environment = Environment::load(dir)?;
    let path = environment.rollback_lock(to.as_deref())?;
    println!("restored lockfile from {}", path.display());
    velink_env::audit_log(
        dir,
        "rollback",
        &format!(
            "restored lockfile from {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ),
    );
    Ok(())
}

fn export(dir: &Path, file: &Path, with_snapshots: bool) -> Result<(), CliError> {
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
    if with_snapshots {
        let path = environment.root().join("snapshots");
        if path.is_dir() {
            builder.append_dir_all("snapshots", path)?;
        }
    }
    builder.finish()?;
    println!("exported to {}", file.display());
    velink_env::audit_log(
        dir,
        "export",
        &format!(
            "exported to {} (snapshots={with_snapshots})",
            file.display()
        ),
    );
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
    velink_env::audit_log(
        dir,
        "import",
        &format!("imported from {} (force={force})", file.display()),
    );
    Ok(())
}

fn parse_browser(value: &str) -> Option<BrowserKind> {
    match value.to_ascii_lowercase().as_str() {
        "firefox" => Some(BrowserKind::Firefox),
        "chromium" | "chrome" => Some(BrowserKind::Chromium),
        _ => None,
    }
}

/// Parse a `KEY=VALUE` environment entry for `velink launch --env`.
/// The key must be a valid environment variable name; the value may be
/// empty and may itself contain `=`.
fn parse_env_entry(value: &str) -> Result<(String, String), String> {
    let (key, val) = value
        .split_once('=')
        .ok_or_else(|| format!("expected KEY=VALUE, got {value:?}"))?;
    if key.is_empty()
        || !key
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_')
        || key
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_digit())
    {
        return Err(format!("invalid environment variable name {key:?}"));
    }
    Ok((key.to_owned(), val.to_owned()))
}

/// Desired state, lockfile state and running containers side by side.
///
/// Anything running that the workspace does not describe is reported as
/// drift, and anything described but not running is reported as missing.
fn status(dir: &Path, json: bool) -> Result<(), CliError> {
    let report = collect_status(dir)?;
    if json {
        print!("{}", render_status_json(&report));
        return Ok(());
    }

    println!("workspace: {}", report.workspace);
    println!(
        "lockfile: {}",
        if report.locked {
            "present"
        } else {
            "missing (run `velink lock`)"
        }
    );
    for application in &report.applications {
        let state = if !application.verified {
            "drifted"
        } else if application.running_known && application.running.is_empty() {
            match application.runtime.as_str() {
                "local-container" => "stopped",
                _ => "ok",
            }
        } else {
            "ok"
        };
        println!("{} [{}] {}", application.name, application.runtime, state);
        println!("  manifest: {}", short_digest(&application.manifest_digest));
        match &application.image_digest {
            Some(digest) => println!("  image: {}", short_digest(digest)),
            None => println!("  image: unpinned"),
        }
        if !application.env.is_empty() {
            println!("  env: {}", application.env.join(", "));
        }
        if let Some(gui) = &application.gui {
            println!("  gui: {gui}");
        }
        if let Some(remote) = &application.remote {
            println!("  remote: {remote}");
        }
        if application.running_known {
            if application.running.is_empty() {
                println!("  running: none observed");
            } else {
                for name in &application.running {
                    println!("  running: {name}");
                }
            }
        } else if application.runtime == "remote" {
            println!("  running: unknown (remote execution; not observed locally)");
        } else {
            println!("  running: unknown (container CLI not available)");
        }
    }
    for name in &report.stray {
        println!("stray container (not in workspace): {name}");
    }
    match &report.levels {
        Some(levels) => {
            let achieved = achieved_level(levels);
            println!("reproducibility: Level {achieved} locally verified");
            for level in levels
                .iter()
                .filter(|level| level.state == LevelState::Fail)
            {
                for detail in &level.details {
                    println!("  Level {}: {detail}", level.level);
                }
            }
        }
        None => println!("reproducibility: unavailable (no velink.lock)"),
    }
    Ok(())
}

struct StatusReport {
    workspace: String,
    locked: bool,
    applications: Vec<StatusApp>,
    stray: Vec<String>,
    levels: Option<Vec<ReproducibilityLevel>>,
}

fn collect_status(dir: &Path) -> Result<StatusReport, CliError> {
    let environment = Environment::load(dir)?;
    // Running containers, when the container CLI is available. Anything else
    // (missing CLI, daemon down) means "unknown", never an error here.
    let config = velink_runtime::ContainerConfig::from_env();
    let running = if velink_runtime::container::cli_available(&config) {
        ContainerRuntime::from_env().list().ok()
    } else {
        None
    };
    assemble_report(&environment, running)
}

fn assemble_report(
    environment: &Environment,
    running: Option<Vec<velink_runtime::container::RunningContainer>>,
) -> Result<StatusReport, CliError> {
    use velink_env::{LockedApplication, RuntimePlacement};

    let current = environment.computed_lock()?;
    let committed = environment.read_lock().ok();
    let differences = committed
        .as_ref()
        .map(|lock| environment.verify(lock, false))
        .transpose()?;
    let levels = committed
        .as_ref()
        .map(|lock| environment.reproducibility(lock, false))
        .transpose()?;
    let drifted: std::collections::HashSet<&str> = differences
        .as_ref()
        .map(|items| items.iter().map(|item| item.application.as_str()).collect())
        .unwrap_or_default();

    let mut applications: Vec<StatusApp> = Vec::new();
    for name in environment.application_names() {
        let resolved = environment.resolve(name)?;
        let is_remote = matches!(resolved.runtime, RuntimePlacement::Remote);
        let locked = current
            .applications
            .get(name)
            .cloned()
            .unwrap_or(LockedApplication {
                manifest_digest: String::new(),
                image_digest: None,
                config_digest: None,
                data_digest: None,
                env: Vec::new(),
                gui: None,
                remote: None,
            });
        // Remote execution state lives outside this machine (exkes). The
        // local container list says nothing about it, so a hybrid workspace
        // reports it as unknown instead of "none observed".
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
        applications.push(StatusApp {
            name: name.to_owned(),
            runtime: match resolved.runtime {
                RuntimePlacement::LocalNative => "local-native",
                RuntimePlacement::LocalContainer => "local-container",
                RuntimePlacement::Remote => "remote",
            }
            .to_owned(),
            manifest_digest: locked.manifest_digest.clone(),
            image_digest: locked.image_digest.clone(),
            verified: !drifted.contains(name),
            running: running_names,
            running_known: running.is_some() && !is_remote,
            // Names and sources only. Values are resolved at `velink run`
            // time and must never appear in status output (EC-12).
            env: locked
                .env
                .iter()
                .map(|entry| format!("{}={}", entry.name, entry.source))
                .collect(),
            // Declared host GUI program, if any. Program paths are not
            // secrets (values never appear here), so render directly.
            gui: locked.gui.as_ref().map(|gui| {
                let mut rendered = gui.program.clone();
                for arg in &gui.args {
                    rendered.push(' ');
                    rendered.push_str(arg);
                }
                rendered
            }),
            // Declared exkes placement: endpoint + template are not secrets.
            remote: locked.remote.as_ref().map(|remote| {
                let mut rendered = format!("{} template={}", remote.endpoint, remote.template);
                if let Some(workspace) = &remote.workspace {
                    rendered.push_str(&format!(" workspace={workspace}"));
                }
                if let Some(ttl) = remote.ttl_seconds {
                    rendered.push_str(&format!(" ttl={ttl}s"));
                }
                rendered
            }),
        });
    }
    applications.sort_by(|left, right| left.name.cmp(&right.name));

    let stray: Vec<String> = running
        .as_ref()
        .map(|containers| {
            let mut names: Vec<String> = containers
                .iter()
                .filter(|container| environment.application(&container.application).is_none())
                .map(|container| format!("{} ({})", container.name, container.application))
                .collect();
            names.sort();
            names
        })
        .unwrap_or_default();

    Ok(StatusReport {
        workspace: environment.workspace().metadata.name.clone(),
        locked: committed.is_some(),
        applications,
        stray,
        levels,
    })
}

fn render_status_json(report: &StatusReport) -> String {
    let mut output = String::from("{\n");
    output.push_str(&format!("  \"workspace\": \"{}\",\n", report.workspace));
    output.push_str(&format!("  \"locked\": {},\n", report.locked));
    match &report.levels {
        Some(levels) => {
            output.push_str("  \"reproducibility\": {\n");
            output.push_str(&format!("    \"achieved\": {},\n", achieved_level(levels)));
            output.push_str("    \"levels\": [\n");
            for (index, level) in levels.iter().enumerate() {
                output.push_str("      {\n");
                output.push_str(&format!("        \"level\": {},\n", level.level));
                output.push_str(&format!("        \"name\": \"{}\",\n", level.name));
                output.push_str(&format!(
                    "        \"state\": \"{}\",\n",
                    level.state.as_str()
                ));
                output.push_str("        \"details\": [");
                for (detail_index, detail) in level.details.iter().enumerate() {
                    if detail_index > 0 {
                        output.push_str(", ");
                    }
                    output.push_str(&format!("\"{}\"", escape_json(detail)));
                }
                output.push_str("]\n      }");
                if index + 1 < levels.len() {
                    output.push(',');
                }
                output.push('\n');
            }
            output.push_str("    ]\n  },\n");
        }
        None => output.push_str("  \"reproducibility\": null,\n"),
    }
    output.push_str("  \"applications\": [\n");
    for (index, application) in report.applications.iter().enumerate() {
        output.push_str("    {\n");
        output.push_str(&format!("      \"name\": \"{}\",\n", application.name));
        output.push_str(&format!(
            "      \"runtime\": \"{}\",\n",
            application.runtime
        ));
        output.push_str(&format!(
            "      \"manifest_digest\": \"{}\",\n",
            application.manifest_digest
        ));
        output.push_str(&format!(
            "      \"image_digest\": {},\n",
            application
                .image_digest
                .as_deref()
                .map(|digest| format!("\"{digest}\""))
                .unwrap_or_else(|| "null".to_owned())
        ));
        output.push_str(&format!("      \"verified\": {},\n", application.verified));
        output.push_str("      \"env\": [");
        for (env_index, entry) in application.env.iter().enumerate() {
            if env_index > 0 {
                output.push_str(", ");
            }
            output.push_str(&format!("\"{entry}\""));
        }
        output.push_str("],\n");
        output.push_str(&format!(
            "      \"gui\": {},\n",
            application
                .gui
                .as_deref()
                .map(|gui| format!("\"{}\"", escape_json(gui)))
                .unwrap_or_else(|| "null".to_owned())
        ));
        output.push_str(&format!(
            "      \"remote\": {},\n",
            application
                .remote
                .as_deref()
                .map(|remote| format!("\"{}\"", escape_json(remote)))
                .unwrap_or_else(|| "null".to_owned())
        ));
        output.push_str(&format!(
            "      \"running_known\": {},\n",
            application.running_known
        ));
        output.push_str("      \"running\": [");
        for (running_index, name) in application.running.iter().enumerate() {
            if running_index > 0 {
                output.push_str(", ");
            }
            output.push_str(&format!("\"{name}\""));
        }
        output.push_str("]\n    }");
        if index + 1 < report.applications.len() {
            output.push(',');
        }
        output.push('\n');
    }
    output.push_str("  ],\n  \"stray\": [");
    for (index, name) in report.stray.iter().enumerate() {
        if index > 0 {
            output.push_str(", ");
        }
        output.push_str(&format!("\"{name}\""));
    }
    output.push_str("]\n}\n");
    output
}

struct StatusApp {
    name: String,
    runtime: String,
    manifest_digest: String,
    image_digest: Option<String>,
    verified: bool,
    running: Vec<String>,
    running_known: bool,
    /// Environment declarations as `NAME=source`. Never values (EC-12).
    env: Vec<String>,
    /// Declared host GUI program as `program args...`, when present.
    gui: Option<String>,
    /// Declared exkes placement as `endpoint template=... workspace=...`.
    remote: Option<String>,
}

fn short_digest(digest: &str) -> String {
    digest
        .strip_prefix("sha256:")
        .map(|hex| hex.chars().take(12).collect())
        .unwrap_or_else(|| digest.to_owned())
}

/// Highest contiguous level that passed every check.
fn achieved_level(levels: &[ReproducibilityLevel]) -> usize {
    levels
        .iter()
        .take_while(|level| level.state == LevelState::Pass)
        .count()
}

fn escape_json(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped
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
    # Require Cosign signatures with a key inside the workspace:
    # signatures:
    #   - key: keys/editor.pub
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
  # Environment variables injected at `velink run` time. Inline `value` is
  # for non-secrets only; secret-looking names must use valueFrom:
  # env:
  #   - name: LOG_LEVEL
  #     value: debug
  #   - name: API_TOKEN
  #     valueFrom:
  #       env: PROD_API_TOKEN
  #   - name: DB_PASSWORD
  #     valueFrom:
  #       file: secrets/db.txt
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
    use velink_runtime::container::RunningContainer;

    #[test]
    fn cli_parses_core_commands() {
        let cli = Cli::try_parse_from(["velink", "--dir", "/tmp/x", "verify", "--data"]).unwrap();
        assert_eq!(cli.dir, PathBuf::from("/tmp/x"));
        assert!(matches!(
            cli.command,
            Command::Verify {
                data: true,
                levels: false,
            }
        ));
        let cli = Cli::try_parse_from(["velink", "snapshot", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Snapshot {
                command: SnapshotCommand::List
            }
        ));
        let cli = Cli::try_parse_from(["velink", "verify", "--levels"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Verify {
                data: false,
                levels: true,
            }
        ));
    }

    #[test]
    fn stop_parses_application_and_all() {
        let cli = Cli::try_parse_from(["velink", "stop", "editor"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Stop {
                application,
                all: false,
                ..
            } if application.as_deref() == Some("editor")
        ));
        let cli = Cli::try_parse_from(["velink", "stop", "--all", "ignored"]).unwrap();
        assert!(matches!(cli.command, Command::Stop { all: true, .. }));
        let cli = Cli::try_parse_from(["velink", "stop", "--stray"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Stop {
                application: None,
                all: false,
                stray: true,
            }
        ));
    }

    #[test]
    fn stop_rejects_non_container_applications() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let result = stop(workspace.path(), Some("browser"), false, false);
        assert!(matches!(result, Err(CliError::Message(_))));
        let result = stop(workspace.path(), Some("missing"), false, false);
        assert!(matches!(result, Err(CliError::Env(_))));
    }

    #[test]
    fn stop_without_a_container_cli_is_actionable() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let runtime =
            ContainerRuntime::new(velink_runtime::ContainerConfig::new("/nonexistent-podman"));
        assert!(!runtime.cli_available());
        let result = control_with(
            workspace.path(),
            TargetSel {
                application: Some("editor"),
                all: false,
                stray: false,
            },
            "stopped",
            "no running containers",
            &runtime,
            |runtime, target| runtime.remove_by_application(target),
        );
        // Must fail with guidance, not I/O noise, on any machine.
        assert!(matches!(result, Err(CliError::Message(_))));
    }

    fn stub_ps_only(ps: &str) -> (tempfile::TempDir, ContainerRuntime, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        let log = directory.path().join("rm.log");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = ps ]; then printf '%s' '{ps}'; else printf '%s\\n' \"$@\" >> {};\nfi\nexit 0\n",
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
        let runtime =
            ContainerRuntime::new(velink_runtime::ContainerConfig::new(stub.to_string_lossy()));
        (directory, runtime, log)
    }

    #[test]
    fn exec_runs_in_each_container_and_audits() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        let calls = directory.path().join("calls.log");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = ps ]; then printf 'aaa111 velink-editor-1 velink.application=editor\\n'; elif [ \"$1\" = exec ]; then printf '%s\\n' \"$@\" >> {}; printf 'uid=0\\n'; else exit 1; fi\n",
                calls.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let runtime =
            ContainerRuntime::new(velink_runtime::ContainerConfig::new(stub.to_string_lossy()));
        exec_with(
            workspace.path(),
            "editor",
            &["id".to_owned(), "-u".to_owned()],
            &runtime,
        )
        .unwrap();
        let recorded = std::fs::read_to_string(&calls).unwrap();
        assert!(
            recorded.contains("exec\nvelink-editor-1\nid\n-u"),
            "{recorded}"
        );
        // The command is audited; output never is.
        let audit = std::fs::read_to_string(workspace.path().join(".velink/audit.log")).unwrap();
        assert!(audit.contains("\"event\":\"exec\""), "{audit}");
        assert!(audit.contains("editor: id -u"), "{audit}");
    }

    #[test]
    fn exec_reports_idle_and_rejects_non_containers() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let (_directory, runtime, _log) = stub_ps_only("");
        exec_with(workspace.path(), "editor", &["true".to_owned()], &runtime).unwrap();
        let error =
            exec_with(workspace.path(), "browser", &["true".to_owned()], &runtime).unwrap_err();
        assert!(
            matches!(&error, CliError::Message(message) if message.contains("does not use the container runtime")),
            "{error:?}"
        );
    }

    #[test]
    fn exec_parses_command_after_double_dash() {
        let cli =
            Cli::try_parse_from(["velink", "exec", "editor", "--", "ls", "-la", "--all"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Exec { application, command }
                if application == "editor"
                    && command
                        == vec!["ls".to_owned(), "-la".to_owned(), "--all".to_owned()]
        ));
    }

    #[test]
    fn logs_prints_output_per_container_with_tail() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        let calls = directory.path().join("calls.log");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = ps ]; then printf 'aaa111 velink-editor-1 velink.application=editor\\nbbb222 velink-editor-2 velink.application=editor\\n'; elif [ \"$1\" = logs ]; then printf '%s\\n' \"$@\" >> {}; printf 'line1\\nline2\\n'; else exit 1; fi\n",
                calls.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let runtime =
            ContainerRuntime::new(velink_runtime::ContainerConfig::new(stub.to_string_lossy()));
        logs_with(workspace.path(), "editor", Some(50), &runtime).unwrap();
        let recorded = std::fs::read_to_string(&calls).unwrap();
        assert!(
            recorded.contains("logs\n--tail\n50\nvelink-editor-1"),
            "{recorded}"
        );
        assert!(
            recorded.contains("logs\n--tail\n50\nvelink-editor-2"),
            "{recorded}"
        );
    }

    #[test]
    fn logs_reports_idle_and_rejects_non_containers() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let (_directory, runtime, _log) = stub_ps_only("");
        logs_with(workspace.path(), "editor", None, &runtime).unwrap();
        let error = logs_with(workspace.path(), "browser", None, &runtime).unwrap_err();
        assert!(
            matches!(&error, CliError::Message(message) if message.contains("does not use the container runtime")),
            "{error:?}"
        );
        let error = logs_with(workspace.path(), "missing", None, &runtime).unwrap_err();
        assert!(matches!(&error, CliError::Env(_)), "{error:?}");
    }

    #[test]
    fn stray_stop_only_touches_orphans() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let (_directory, runtime, log) = stub_ps_only(
            "abc123 velink-editor-9 velink.application=editor\n\
             zzz999 velink-ghost-1 velink.application=ghost\n",
        );
        control_with(
            workspace.path(),
            TargetSel {
                application: None,
                all: false,
                stray: true,
            },
            "stopped",
            "no stray containers",
            &runtime,
            |runtime, target| runtime.remove_by_application(target),
        )
        .unwrap();
        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(recorded.contains("velink-ghost-1"), "{recorded}");
        assert!(!recorded.contains("velink-editor-9"), "{recorded}");
    }

    #[test]
    fn stray_with_nothing_running_reports_empty() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let (_directory, runtime, _log) = stub_ps_only("");
        control_with(
            workspace.path(),
            TargetSel {
                application: None,
                all: false,
                stray: true,
            },
            "stopped",
            "no stray containers",
            &runtime,
            |runtime, target| runtime.remove_by_application(target),
        )
        .unwrap();
    }

    #[test]
    fn attach_lists_windows_from_a_running_compositor() {
        use std::os::unix::net::UnixListener;
        use velink_ipc::{Request, Response, WindowInfo};

        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("test.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, payload): (Request, Vec<u8>) =
                velink_ipc::read_message(&mut stream).unwrap();
            assert!(payload.is_empty());
            assert!(matches!(request, Request::ListWindows));
            let response = Response::Windows {
                windows: vec![
                    WindowInfo {
                        id: 3,
                        launch: Some(1),
                        title: "Editor".into(),
                        width: 800,
                        height: 600,
                        generation: 4,
                        mapped: true,
                        parent: None,
                        x: 0,
                        y: 0,
                        popup: false,
                        grabbed: false,
                        dialog: false,
                        modal: false,
                    },
                    WindowInfo {
                        id: 5,
                        launch: None,
                        title: "Menu".into(),
                        width: 200,
                        height: 100,
                        generation: 1,
                        mapped: true,
                        parent: Some(3),
                        x: 10,
                        y: 10,
                        popup: true,
                        grabbed: false,
                        dialog: false,
                        modal: false,
                    },
                ],
            };
            velink_ipc::write_message(&mut stream, &response, &[]).unwrap();
        });

        let windows = query_windows(&socket).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].title, "Editor");
        server.join().unwrap();

        let rendered = render_windows(&windows);
        assert!(rendered.contains("Editor"), "{rendered}");
        assert!(rendered.contains("[popup]"), "{rendered}");
        assert!(rendered.contains("800x600"), "{rendered}");
    }

    #[test]
    fn attach_reports_an_empty_session() {
        assert_eq!(render_windows(&[]), "no windows\n");
    }

    #[test]
    fn render_windows_marks_modal_dialogs() {
        let dialog = velink_ipc::WindowInfo {
            id: 9,
            launch: None,
            title: "Save".into(),
            width: 400,
            height: 200,
            generation: 2,
            mapped: true,
            parent: Some(3),
            x: 0,
            y: 0,
            popup: false,
            grabbed: false,
            dialog: true,
            modal: true,
        };
        let rendered = render_windows(&[dialog]);
        assert!(rendered.contains("Save [dialog, modal]"), "{rendered}");
    }

    #[test]
    fn launch_host_sends_the_program_and_arguments() {
        use std::os::unix::net::UnixListener;
        use velink_ipc::{Request, Response};

        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("test.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, payload): (Request, Vec<u8>) =
                velink_ipc::read_message(&mut stream).unwrap();
            assert!(payload.is_empty());
            assert_eq!(
                request,
                Request::LaunchHost {
                    application: "terminal".into(),
                    program: "weston-terminal".into(),
                    args: vec!["--font-size=12".into()],
                    env: vec![("LOG_LEVEL".into(), "debug".into())],
                }
            );
            velink_ipc::write_message(&mut stream, &Response::Launched { launch: 7 }, &[]).unwrap();
        });

        launch_host_at(
            &socket,
            "terminal",
            &["weston-terminal".to_owned(), "--font-size=12".to_owned()],
            &[("LOG_LEVEL".to_owned(), "debug".to_owned())],
        )
        .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn run_gui_sends_program_args_and_env_through_ipc() {
        use std::os::unix::net::UnixListener;
        use velink_ipc::{Request, Response};

        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir_all(workspace.path().join("applications")).unwrap();
        fs::write(
            workspace.path().join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: gui\nspec:\n  applications:\n    - ref: applications/term.yaml\n",
        )
        .unwrap();
        fs::write(
            workspace.path().join("applications/term.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: term\nspec:\n  runtime:\n    placement: local-native\n  gui:\n    program: weston-terminal\n    args: [\"--font-size=12\"]\n  env:\n    - name: LOG_LEVEL\n      value: debug\n",
        )
        .unwrap();
        lock(workspace.path()).unwrap();

        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("test.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, payload): (Request, Vec<u8>) =
                velink_ipc::read_message(&mut stream).unwrap();
            assert!(payload.is_empty());
            assert_eq!(
                request,
                Request::LaunchHost {
                    application: "term".into(),
                    program: "weston-terminal".into(),
                    args: vec!["--font-size=12".into()],
                    env: vec![("LOG_LEVEL".into(), "debug".into())],
                }
            );
            velink_ipc::write_message(&mut stream, &Response::Launched { launch: 3 }, &[]).unwrap();
        });

        run_gui(
            workspace.path(),
            "term",
            "weston-terminal",
            &["--font-size=12".to_owned()],
            Some(&socket),
        )
        .unwrap();
        server.join().unwrap();

        // The audit entry names the application, never env values.
        let audit = fs::read_to_string(workspace.path().join(".velink/audit.log")).unwrap();
        assert!(audit.contains("\"event\":\"run\""));
        assert!(audit.contains("started term (gui)"));
    }

    #[test]
    fn run_rejects_local_native_without_browser_or_gui() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("plain".to_owned())).unwrap();
        // The init template's browser app is stripped down to neither.
        let browser = workspace.path().join("applications/browser.yaml");
        let text = fs::read_to_string(&browser).unwrap();
        fs::write(
            &browser,
            text.replace("  browser: firefox\n", "")
                .replace("  url: https://example.com\n", ""),
        )
        .unwrap();
        let error = run(workspace.path(), "browser", true, false).unwrap_err();
        assert!(
            matches!(&error, CliError::Message(message) if message.contains("spec.browser or spec.gui")),
            "{error:?}"
        );
    }

    #[test]
    fn run_dry_run_prints_the_plan_without_spawning() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("dry".to_owned())).unwrap();
        // A gui app whose compositor is absent: a real run would fail
        // here, so success proves dry run contacts nothing.
        let browser = workspace.path().join("applications/browser.yaml");
        let text = fs::read_to_string(&browser).unwrap();
        fs::write(
            &browser,
            text.replace("  browser: firefox\n  url: https://example.com\n", "")
                + "  gui:\n    program: weston-terminal\n    args: [\"--font-size=12\"]\n  env:\n    - name: LOG_LEVEL\n      value: debug\n",
        )
        .unwrap();
        lock(workspace.path()).unwrap();
        run(workspace.path(), "browser", false, true).unwrap();

        // A container app without Podman: same proof, plus image check.
        let editor = workspace.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
        )
        .unwrap();
        lock(workspace.path()).unwrap();
        run(workspace.path(), "editor", false, true).unwrap();

        // Unpinned images are refused even in dry runs.
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                "# digest: sha256:<64 hex characters>",
            ),
        )
        .unwrap();
        let error = run(workspace.path(), "editor", false, true).unwrap_err();
        assert!(
            matches!(&error, CliError::Message(message) if message.contains("not pinned")),
            "{error:?}"
        );
    }

    #[test]
    fn launch_host_parses_env_and_program_arguments() {
        let cli = Cli::try_parse_from([
            "velink",
            "launch",
            "--application",
            "term",
            "--env",
            "LOG_LEVEL=debug",
            "--env",
            "EMPTY=",
            "weston-terminal",
            "--font-size=12",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::LaunchHost {
                application,
                env,
                command,
                ..
            } if application == "term"
                && env == vec![
                    ("LOG_LEVEL".to_owned(), "debug".to_owned()),
                    ("EMPTY".to_owned(), String::new()),
                ]
                && command == vec!["weston-terminal".to_owned(), "--font-size=12".to_owned()]
        ));

        // No `=`, empty key and leading digits are rejected by clap.
        for bad in ["NOEQUALS", "=x", "9LIVES=y"] {
            assert!(
                Cli::try_parse_from(["velink", "launch", "--env", bad, "prog"]).is_err(),
                "{bad}"
            );
        }
        assert_eq!(
            parse_env_entry("A=b=c").unwrap(),
            ("A".to_owned(), "b=c".to_owned())
        );
    }

    #[test]
    fn launch_host_forwards_env_through_ipc() {
        use std::os::unix::net::UnixListener;
        use velink_ipc::{Request, Response};

        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("lenv".to_owned())).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("test.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, payload): (Request, Vec<u8>) =
                velink_ipc::read_message(&mut stream).unwrap();
            assert!(payload.is_empty());
            assert_eq!(
                request,
                Request::LaunchHost {
                    application: "term".into(),
                    program: "weston-terminal".into(),
                    args: Vec::new(),
                    env: vec![("LOG_LEVEL".into(), "debug".into())],
                }
            );
            velink_ipc::write_message(&mut stream, &Response::Launched { launch: 5 }, &[]).unwrap();
        });

        launch_host(
            workspace.path(),
            Some(&socket),
            "term",
            &[("LOG_LEVEL".to_owned(), "debug".to_owned())],
            &["weston-terminal".to_owned()],
        )
        .unwrap();
        server.join().unwrap();

        // The audit entry names the application, never env values.
        let audit = fs::read_to_string(workspace.path().join(".velink/audit.log")).unwrap();
        assert!(audit.contains("\"event\":\"launch\""));
        assert!(!audit.contains("debug"));
    }

    #[test]
    fn attach_fails_cleanly_without_a_compositor() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.sock");
        assert!(matches!(query_windows(&missing), Err(CliError::Message(_))));
    }

    #[test]
    fn attach_requires_a_socket() {
        // No XDG_RUNTIME_DIR override here: without an explicit socket there
        // is simply nothing to connect to in the test environment.
        let result = compositor_socket_path(Some(std::path::Path::new("/nonexistent.sock")));
        assert_eq!(result.unwrap().to_string_lossy(), "/nonexistent.sock");
    }

    #[test]
    fn stop_requires_a_target() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let (_directory, runtime, _log) = stub_ps_only("");
        let result = control_with(
            workspace.path(),
            TargetSel {
                application: None,
                all: false,
                stray: false,
            },
            "stopped",
            "no stray containers",
            &runtime,
            |runtime, target| runtime.remove_by_application(target),
        );
        assert!(matches!(result, Err(CliError::Message(_))));
    }

    #[test]
    fn suspend_and_resume_parse_application_and_all() {
        let cli = Cli::try_parse_from(["velink", "suspend", "editor"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Suspend {
                application,
                all: false,
                ..
            } if application.as_deref() == Some("editor")
        ));
        let cli = Cli::try_parse_from(["velink", "resume", "--all", "ignored"]).unwrap();
        assert!(matches!(cli.command, Command::Resume { all: true, .. }));
    }

    #[test]
    fn suspend_rejects_non_container_applications() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let result = suspend(workspace.path(), Some("browser"), false, false);
        assert!(matches!(result, Err(CliError::Message(_))));
        let result = resume(workspace.path(), Some("missing"), false, false);
        assert!(matches!(result, Err(CliError::Env(_))));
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
    fn signatures_are_verified_with_a_stub_cosign() {
        let directory = tempfile::tempdir().unwrap();
        init(directory.path(), Some("sig".to_owned())).unwrap();
        let editor = directory.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n    signatures:\n      - key: keys/editor.pub",
            ),
        )
        .unwrap();
        std::fs::create_dir_all(directory.path().join("keys")).unwrap();
        std::fs::write(directory.path().join("keys/editor.pub"), "pubkey").unwrap();
        lock(directory.path()).unwrap();

        let stub = directory.path().join("cosign-stub");
        std::fs::write(&stub, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::File::open(&stub).unwrap().sync_all().unwrap();
        verify_with(directory.path(), false, &stub.to_string_lossy()).unwrap();
    }

    #[test]
    fn failing_signatures_fail_verify() {
        let directory = tempfile::tempdir().unwrap();
        init(directory.path(), Some("sig".to_owned())).unwrap();
        let editor = directory.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n    signatures:\n      - key: keys/editor.pub",
            ),
        )
        .unwrap();
        std::fs::create_dir_all(directory.path().join("keys")).unwrap();
        std::fs::write(directory.path().join("keys/editor.pub"), "pubkey").unwrap();
        lock(directory.path()).unwrap();

        let stub = directory.path().join("cosign-stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\necho 'no matching signatures' >&2\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::File::open(&stub).unwrap().sync_all().unwrap();
        let result = verify_with(directory.path(), false, &stub.to_string_lossy());
        assert!(matches!(result, Err(CliError::VerificationFailed(1))));
    }

    #[test]
    fn key_paths_must_stay_inside_the_workspace() {
        let directory = tempfile::tempdir().unwrap();
        init(directory.path(), Some("sig".to_owned())).unwrap();
        let editor = directory.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n    signatures:\n      - key: ../escape.pub",
            ),
        )
        .unwrap();
        lock(directory.path()).unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        assert!(environment.signature_requirements().is_err());
    }

    #[test]
    fn cp_parses_source_and_destination() {
        let cli = Cli::try_parse_from(["velink", "cp", "note.txt", "editor:/workspace/note.txt"])
            .unwrap();
        assert!(matches!(
            cli.command,
            Command::Cp {
                source,
                destination,
                live: false,
            } if source == "note.txt" && destination == "editor:/workspace/note.txt"
        ));
    }

    #[test]
    fn cp_live_parses_the_flag() {
        let cli = Cli::try_parse_from([
            "velink",
            "cp",
            "--live",
            "note.txt",
            "editor:/work/note.txt",
        ])
        .unwrap();
        assert!(matches!(cli.command, Command::Cp { live: true, .. }));
    }

    #[test]
    fn cp_live_copies_through_a_running_container() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("cp".to_owned())).unwrap();
        apply(workspace.path(), false).unwrap();
        let host = workspace.path().join("note.txt");
        std::fs::write(&host, "hello").unwrap();

        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        let calls = directory.path().join("calls.log");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = ps ]; then printf 'aaa111 velink-editor-1 velink.application=editor\\n'; else printf '%s\\n' \"$@\" >> {}; fi\nexit 0\n",
                calls.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::File::open(&stub).unwrap().sync_all().unwrap();
        }
        let runtime =
            ContainerRuntime::new(velink_runtime::ContainerConfig::new(stub.to_string_lossy()));
        cp_live(
            workspace.path(),
            &host.to_string_lossy(),
            "editor:/work/note.txt",
            &runtime,
        )
        .unwrap();
        let recorded = std::fs::read_to_string(&calls).unwrap();
        assert!(recorded.contains("cp\n/tmp/"), "{recorded}");
        assert!(
            recorded.contains("velink-editor-1:/work/note.txt"),
            "{recorded}"
        );
        let audit = std::fs::read_to_string(workspace.path().join(".velink/audit.log")).unwrap();
        assert!(audit.contains("(live)"), "{audit}");
    }

    #[test]
    fn cp_live_requires_a_running_container() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("cp".to_owned())).unwrap();
        let (_directory, runtime, _log) = stub_ps_only("");
        let error = cp_live(
            workspace.path(),
            "note.txt",
            "editor:/work/note.txt",
            &runtime,
        )
        .unwrap_err();
        assert!(
            matches!(&error, CliError::Message(message) if message.contains("no running container")),
            "{error:?}"
        );
    }

    #[test]
    fn cp_moves_files_between_host_and_app_storage() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("cp".to_owned())).unwrap();
        apply(workspace.path(), false).unwrap();

        let host = workspace.path().join("note.txt");
        std::fs::write(&host, "hello").unwrap();
        cp(
            workspace.path(),
            &host.to_string_lossy(),
            "editor:/workspace/note.txt",
            false,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("data/editor/workspace/note.txt"))
                .unwrap(),
            "hello"
        );

        let out = workspace.path().join("out.txt");
        cp(
            workspace.path(),
            "editor:/workspace/note.txt",
            &out.to_string_lossy(),
            false,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(out).unwrap(), "hello");
    }

    #[test]
    fn cp_copies_directory_trees() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("cp".to_owned())).unwrap();
        apply(workspace.path(), false).unwrap();
        let source = workspace.path().join("tree");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::write(source.join("nested/file.txt"), "deep").unwrap();

        cp(
            workspace.path(),
            &source.to_string_lossy(),
            "editor:/workspace/tree",
            false,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(
                workspace
                    .path()
                    .join("data/editor/workspace/tree/nested/file.txt")
            )
            .unwrap(),
            "deep"
        );
    }

    #[test]
    fn cp_rejects_paths_outside_declared_mounts() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("cp".to_owned())).unwrap();
        apply(workspace.path(), false).unwrap();
        let error = cp(workspace.path(), "note.txt", "editor:/opt/note.txt", false).unwrap_err();
        assert!(matches!(error, CliError::Message(_)), "{error:?}");
    }

    #[test]
    fn cp_rejects_symlinks_inside_app_storage() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("cp".to_owned())).unwrap();
        apply(workspace.path(), false).unwrap();
        let link = workspace.path().join("data/editor/workspace/link");
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", &link).unwrap();
        #[cfg(not(unix))]
        std::fs::write(&link, "not a symlink on this platform").unwrap();

        let out = workspace.path().join("leak.txt");
        let error = cp(
            workspace.path(),
            "editor:/workspace/link",
            &out.to_string_lossy(),
            false,
        )
        .unwrap_err();
        assert!(matches!(error, CliError::Message(_)), "{error:?}");
    }

    #[test]
    fn cp_rejects_unknown_applications() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("cp".to_owned())).unwrap();
        apply(workspace.path(), false).unwrap();
        // `missing:` is not an application, so both sides look like host paths.
        let error = cp(workspace.path(), "note.txt", "missing:/workspace/x", false).unwrap_err();
        assert!(matches!(error, CliError::Message(_)), "{error:?}");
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
        verify(directory.path(), false, false).unwrap();
        diff(directory.path()).unwrap();
    }

    #[test]
    fn mutating_commands_append_to_the_workspace_audit_log() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("audited".to_owned())).unwrap();
        lock(workspace.path()).unwrap();
        apply(workspace.path(), false).unwrap();
        let text = fs::read_to_string(workspace.path().join(".velink/audit.log")).unwrap();
        for event in ["init", "lock", "apply"] {
            assert!(
                text.contains(&format!("\"event\":\"{event}\"")),
                "missing {event} entry in:\n{text}"
            );
        }
        // Dry runs change nothing and leave no audit trail.
        let before = text.clone();
        apply(workspace.path(), true).unwrap();
        assert_eq!(
            fs::read_to_string(workspace.path().join(".velink/audit.log")).unwrap(),
            before
        );
    }

    #[test]
    fn secret_set_list_and_remove_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = velink_env::SecretStore::load(directory.path()).unwrap();
        secret_set_with(directory.path(), &mut store, "DB_PASSWORD", "s3cr3t\n").unwrap();
        secret_set_with(directory.path(), &mut store, "API_TOKEN", "tok").unwrap();
        let reloaded = velink_env::SecretStore::load(directory.path()).unwrap();
        assert_eq!(reloaded.names(), vec!["API_TOKEN", "DB_PASSWORD"]);
        assert_eq!(reloaded.get("DB_PASSWORD"), Some("s3cr3t"));

        // The value never reaches the audit log; only the name does.
        let audit = fs::read_to_string(directory.path().join(".velink/audit.log")).unwrap();
        assert!(audit.contains("secret_set"), "{audit}");
        assert!(audit.contains("DB_PASSWORD"), "{audit}");
        assert!(!audit.contains("s3cr3t"), "{audit}");

        let mut store = reloaded;
        store.remove(directory.path(), "DB_PASSWORD").unwrap();
        assert_eq!(
            velink_env::SecretStore::load(directory.path())
                .unwrap()
                .names(),
            vec!["API_TOKEN"]
        );
    }

    #[test]
    fn secret_rejects_empty_names_and_values() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = velink_env::SecretStore::load(directory.path()).unwrap();
        assert!(secret_set_with(directory.path(), &mut store, "  ", "v").is_err());
        assert!(secret_set_with(directory.path(), &mut store, "NAME", "\n").is_err());
        assert!(
            velink_env::SecretStore::load(directory.path())
                .unwrap()
                .names()
                .is_empty()
        );
    }

    #[test]
    fn secret_parses_subcommands() {
        let cli = Cli::try_parse_from(["velink", "secret", "set", "API_TOKEN"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Secret {
                command: SecretCommand::Set { name }
            } if name == "API_TOKEN"
        ));
        let cli = Cli::try_parse_from(["velink", "secret", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Secret {
                command: SecretCommand::List
            }
        ));
    }

    #[test]
    fn export_import_round_trip() {
        let source = tempfile::tempdir().unwrap();
        init(source.path(), Some("exported".to_owned())).unwrap();
        lock(source.path()).unwrap();
        // The secret store must never travel with the environment.
        let mut store = velink_env::SecretStore::load(source.path()).unwrap();
        secret_set_with(source.path(), &mut store, "KEEP_ME", "s3cr3t").unwrap();
        let archive = source.path().join("environment.tar");
        export(source.path(), &archive, false).unwrap();
        let listing = std::process::Command::new("tar")
            .args(["tf", &archive.to_string_lossy()])
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&listing.stdout);
        assert!(!listing.contains("secrets.json"), "{listing}");

        let target = tempfile::tempdir().unwrap();
        import(target.path(), &archive, false).unwrap();
        let environment = Environment::load(target.path()).unwrap();
        assert_eq!(environment.workspace().metadata.name, "exported");
        assert!(target.path().join("velink.lock").exists());
    }

    #[test]
    fn verify_rejects_inline_secrets() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("sec".to_owned())).unwrap();
        let editor = workspace.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ) + "  env:\n    - name: BACKUP_PASSWORD\n      value: hunter2\n",
        )
        .unwrap();
        lock(workspace.path()).unwrap();
        let error = verify(workspace.path(), false, false).unwrap_err();
        assert!(matches!(error, CliError::VerificationFailed(_)), "{error}");
        let lock_text = fs::read_to_string(workspace.path().join("velink.lock")).unwrap();
        assert!(!lock_text.contains("hunter2"), "{lock_text}");
    }

    #[test]
    fn verify_accepts_referenced_secrets() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("sec".to_owned())).unwrap();
        let editor = workspace.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ) + "  env:\n    - name: BACKUP_PASSWORD\n      valueFrom:\n        env: TEST_VELINK_BACKUP_PASSWORD\n",
        )
        .unwrap();
        lock(workspace.path()).unwrap();
        verify(workspace.path(), false, false).unwrap();
    }

    #[test]
    fn export_with_snapshots_carries_them() {
        let source = tempfile::tempdir().unwrap();
        init(source.path(), Some("snap".to_owned())).unwrap();
        lock(source.path()).unwrap();
        snapshot(
            source.path(),
            SnapshotCommand::Create {
                name: Some("s1".to_owned()),
            },
        )
        .unwrap();
        assert!(source.path().join("snapshots/s1").is_dir());

        let plain = source.path().join("plain.tar");
        export(source.path(), &plain, false).unwrap();
        let names: Vec<String> = tar_names(&plain);
        assert!(
            !names.iter().any(|name| name.starts_with("snapshots")),
            "{names:?}"
        );

        let full = source.path().join("full.tar");
        export(source.path(), &full, true).unwrap();
        let names: Vec<String> = tar_names(&full);
        assert!(
            names.iter().any(|name| name.starts_with("snapshots")),
            "{names:?}"
        );

        let target = tempfile::tempdir().unwrap();
        import(target.path(), &full, false).unwrap();
        assert!(target.path().join("snapshots/s1").is_dir());
    }

    fn tar_names(archive: &Path) -> Vec<String> {
        let mut names = Vec::new();
        let mut reader = tar::Archive::new(std::fs::File::open(archive).unwrap());
        for entry in reader.entries().unwrap() {
            let entry = entry.unwrap();
            names.push(entry.path().unwrap().to_string_lossy().into_owned());
        }
        names
    }

    #[test]
    fn import_refuses_to_overwrite_without_force() {
        let source = tempfile::tempdir().unwrap();
        init(source.path(), None).unwrap();
        lock(source.path()).unwrap();
        let archive = source.path().join("environment.tar");
        export(source.path(), &archive, false).unwrap();
        assert!(import(source.path(), &archive, false).is_err());
        import(source.path(), &archive, true).unwrap();
    }

    #[test]
    fn browser_names_are_parsed() {
        assert_eq!(parse_browser("Firefox"), Some(BrowserKind::Firefox));
        assert_eq!(parse_browser("chromium"), Some(BrowserKind::Chromium));
        assert_eq!(parse_browser("webkit"), None);
    }

    /// Pin the editor image so `verify` and container launches pass.
    fn pin_editor(workspace: &Path) {
        let editor = workspace.join("applications/editor.yaml");
        let text = std::fs::read_to_string(&editor).unwrap();
        std::fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
        )
        .unwrap();
    }

    /// Container CLI stub whose `ps` output is read from a file, so a test
    /// can change the observed running set between calls.
    fn stub_state_runtime() -> (tempfile::TempDir, ContainerRuntime, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let ps = directory.path().join("ps.txt");
        let log = directory.path().join("calls.log");
        std::fs::write(&ps, "").unwrap();
        std::fs::write(&log, "").unwrap();
        let stub = directory.path().join("podman-stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = ps ]; then cat '{}'; else printf '%s\\n' \"$*\" >> '{}';\nfi\nexit 0\n",
                ps.display(),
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
        let runtime =
            ContainerRuntime::new(velink_runtime::ContainerConfig::new(stub.to_string_lossy()));
        (directory, runtime, log)
    }

    #[test]
    fn verify_levels_reports_the_full_stack() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("levels".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();
        // The template editor is read-only, network-restricted and denies
        // host filesystem access, so Level 2 is already satisfied.
        verify(workspace.path(), false, true).unwrap();
    }

    #[test]
    fn verify_levels_fails_on_a_writable_root_filesystem() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("levels".to_owned())).unwrap();
        pin_editor(workspace.path());
        let editor = workspace.path().join("applications/editor.yaml");
        let text = std::fs::read_to_string(&editor).unwrap();
        std::fs::write(
            &editor,
            text.replace(
                "readOnlyRootFilesystem: true",
                "readOnlyRootFilesystem: false",
            ),
        )
        .unwrap();
        lock(workspace.path()).unwrap();
        let error = verify(workspace.path(), false, true).unwrap_err();
        assert!(
            matches!(error, CliError::VerificationFailed(_)),
            "{error:?}"
        );
    }

    #[test]
    fn repair_parses_its_flags() {
        let cli = Cli::try_parse_from([
            "velink",
            "repair",
            "editor",
            "--dry-run",
            "--relock",
            "--strays",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Repair {
                application,
                dry_run: true,
                relock: true,
                strays: true,
            } if application.as_deref() == Some("editor")
        ));
    }

    #[test]
    fn recreate_parses_targets_and_flags() {
        let cli = Cli::try_parse_from(["velink", "recreate", "editor", "--dry-run"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Recreate {
                application,
                all: false,
                dry_run: true,
            } if application.as_deref() == Some("editor")
        ));
        let cli = Cli::try_parse_from(["velink", "recreate", "--all"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Recreate {
                application: None,
                all: true,
                dry_run: false,
            }
        ));
    }

    #[test]
    fn recreate_stops_then_starts_from_the_definition() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("recreate".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();
        apply(workspace.path(), false).unwrap();
        let keep = workspace.path().join("data/editor/keep.txt");
        std::fs::write(&keep, "precious").unwrap();

        let (directory, mut runtime, log) = stub_state_runtime();
        std::fs::write(
            directory.path().join("ps.txt"),
            "abc123 velink-editor-1 velink.application=editor\n",
        )
        .unwrap();
        recreate_with(workspace.path(), Some("editor"), false, false, &mut runtime).unwrap();
        wait_for_exit(&mut runtime);

        let calls = std::fs::read_to_string(&log).unwrap();
        let removed = calls.find("rm -f velink-editor-1").unwrap();
        let started = calls.find("run ").unwrap();
        assert!(removed < started, "{calls}");
        assert!(calls.contains("--read-only"), "{calls}");
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "precious");
    }

    #[test]
    fn recreate_does_not_stop_an_app_with_a_stale_lock() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("recreate".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();
        let editor = workspace.path().join("applications/editor.yaml");
        let text = std::fs::read_to_string(&editor).unwrap();
        std::fs::write(&editor, text.replace("[\"/bin/sh\"]", "[\"/bin/bash\"]")).unwrap();

        let (directory, mut runtime, log) = stub_state_runtime();
        std::fs::write(
            directory.path().join("ps.txt"),
            "abc123 velink-editor-1 velink.application=editor\n",
        )
        .unwrap();
        let error = recreate_with(workspace.path(), Some("editor"), false, false, &mut runtime)
            .unwrap_err();
        assert!(matches!(error, CliError::Message(_)), "{error:?}");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
    }

    #[test]
    fn recreate_dry_run_changes_nothing() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("recreate".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();

        let (directory, mut runtime, log) = stub_state_runtime();
        std::fs::write(
            directory.path().join("ps.txt"),
            "abc123 velink-editor-1 velink.application=editor\n",
        )
        .unwrap();
        recreate_with(workspace.path(), Some("editor"), false, true, &mut runtime).unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
        assert!(!workspace.path().join("data/editor/workspace").exists());
    }

    #[test]
    fn recreate_rejects_non_container_applications() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("recreate".to_owned())).unwrap();
        let (_directory, mut runtime, _log) = stub_state_runtime();
        let error = recreate_with(
            workspace.path(),
            Some("browser"),
            false,
            false,
            &mut runtime,
        )
        .unwrap_err();
        assert!(matches!(error, CliError::Message(_)), "{error:?}");

        let error = recreate_with(workspace.path(), None, false, false, &mut runtime).unwrap_err();
        assert!(matches!(error, CliError::Message(_)), "{error:?}");
    }

    #[test]
    fn repair_creates_layers_starts_missing_containers_and_is_idempotent() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("repair".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();

        let (_directory, mut runtime, log) = stub_state_runtime();
        repair_with(
            workspace.path(),
            Some("editor"),
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap();

        for layer in [
            "data/editor/workspace",
            "configurations/editor/config",
            ".velink/cache/editor/cache",
        ] {
            assert!(
                workspace.path().join(layer).is_dir(),
                "{layer} was not created"
            );
        }
        // Wait for the stub `run` to finish so its log line is flushed.
        wait_for_exit(&mut runtime);
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls.lines().any(|line| line.starts_with("run ")),
            "{calls}"
        );
        assert!(calls.contains("--read-only"), "{calls}");
        assert!(
            calls.contains("docker.io/library/alpine@sha256:"),
            "{calls}"
        );

        // The same repair against the now-running container changes nothing.
        std::fs::write(
            _directory.path().join("ps.txt"),
            "abc123 velink-editor-1 velink.application=editor\n",
        )
        .unwrap();
        repair_with(
            workspace.path(),
            Some("editor"),
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("run "))
                .count(),
            1,
            "{calls}"
        );
    }

    #[test]
    fn repair_flags_missing_gui_programs() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("repair".to_owned())).unwrap();
        let to_gui = |program: &str| {
            let browser = workspace.path().join("applications/browser.yaml");
            let text = fs::read_to_string(&browser).unwrap();
            let stripped = text.replace("  browser: firefox\n  url: https://example.com\n", "");
            let without_gui: String = stripped
                .lines()
                .filter(|line| *line != "  gui:" && !line.starts_with("    program: "))
                .map(|line| format!("{line}\n"))
                .collect();
            fs::write(
                &browser,
                without_gui + &format!("  gui:\n    program: {program}\n"),
            )
            .unwrap();
        };
        // A program that exists on this machine passes.
        let program = workspace.path().join("bin").join("term-stub");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "#!/bin/sh\n").unwrap();
        to_gui(&program.to_string_lossy());
        lock(workspace.path()).unwrap();
        let (_directory, mut runtime, _log) = stub_state_runtime();
        repair_with(
            workspace.path(),
            Some("browser"),
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap();

        // A program that does not exist fails the repair.
        to_gui("/nonexistent/velink-gui-probe");
        lock(workspace.path()).unwrap();
        let error = repair_with(
            workspace.path(),
            Some("browser"),
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap_err();
        assert!(matches!(error, CliError::RepairIncomplete(1)), "{error:?}");
    }

    #[test]
    fn repair_preserves_user_data() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("repair".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();
        apply(workspace.path(), false).unwrap();
        let keep = workspace.path().join("data/editor/keep.txt");
        std::fs::write(&keep, "precious").unwrap();

        let (_directory, mut runtime, _log) = stub_state_runtime();
        std::fs::write(
            _directory.path().join("ps.txt"),
            "abc123 velink-editor-1 velink.application=editor\n",
        )
        .unwrap();
        repair_with(
            workspace.path(),
            Some("editor"),
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "precious");
    }

    #[test]
    fn repair_blocks_stale_lock_and_relock_adopts_manifests() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("repair".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();
        let browser = workspace.path().join("applications/browser.yaml");
        let text = std::fs::read_to_string(&browser).unwrap();
        std::fs::write(
            &browser,
            text.replace("https://example.com", "https://drifted.example"),
        )
        .unwrap();

        let (directory, mut runtime, _log) = stub_state_runtime();
        std::fs::write(
            directory.path().join("ps.txt"),
            "abc123 velink-editor-1 velink.application=editor\n",
        )
        .unwrap();
        let error = repair_with(
            workspace.path(),
            None,
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap_err();
        assert!(matches!(error, CliError::RepairIncomplete(1)), "{error:?}");

        repair_with(
            workspace.path(),
            None,
            RepairOptions {
                relock: true,
                ..RepairOptions::default()
            },
            &mut runtime,
        )
        .unwrap();
        verify(workspace.path(), false, false).unwrap();
    }

    #[test]
    fn repair_stops_strays_only_when_asked() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("repair".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();

        let (directory, mut runtime, log) = stub_state_runtime();
        std::fs::write(
            directory.path().join("ps.txt"),
            "abc123 velink-editor-1 velink.application=editor\n\
             zzz999 velink-ghost-1 velink.application=ghost\n",
        )
        .unwrap();
        repair_with(
            workspace.path(),
            Some("editor"),
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(!calls.contains("rm -f"), "{calls}");

        repair_with(
            workspace.path(),
            Some("editor"),
            RepairOptions {
                strays: true,
                ..RepairOptions::default()
            },
            &mut runtime,
        )
        .unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("rm -f velink-ghost-1"), "{calls}");
        assert!(!calls.contains("velink-editor-1"), "{calls}");
    }

    #[test]
    fn repair_dry_run_changes_nothing() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("repair".to_owned())).unwrap();
        pin_editor(workspace.path());
        lock(workspace.path()).unwrap();

        let (_directory, mut runtime, log) = stub_state_runtime();
        repair_with(
            workspace.path(),
            Some("editor"),
            RepairOptions {
                dry_run: true,
                ..RepairOptions::default()
            },
            &mut runtime,
        )
        .unwrap();
        assert!(!workspace.path().join("data/editor").exists());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
    }

    fn add_remote_app(workspace: &Path) {
        std::fs::write(
            workspace.join("applications/remote-job.yaml"),
            r#"apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: remote-job
spec:
  runtime:
    placement: remote
    remote:
      endpoint: https://exkes.test
      template: tpl
  image:
    repository: docker.io/library/alpine
    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
  command: ["/bin/sh"]
  storage:
    - name: workspace
      mountPath: /workspace
      type: persistent
"#,
        )
        .unwrap();
        let path = workspace.join("workspace.yaml");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            text.replace(
                "    - ref: applications/editor.yaml",
                "    - ref: applications/editor.yaml\n    - ref: applications/remote-job.yaml",
            ),
        )
        .unwrap();
    }

    #[test]
    fn hybrid_workspace_repairs_locals_and_skips_remote() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("hybrid".to_owned())).unwrap();
        pin_editor(workspace.path());
        add_remote_app(workspace.path());
        lock(workspace.path()).unwrap();
        verify(workspace.path(), false, false).unwrap();

        let (_directory, mut runtime, _log) = stub_state_runtime();
        // Workspace-wide repair succeeds: the local container is reconciled
        // while the remote application is skipped, not unresolved.
        repair_with(
            workspace.path(),
            None,
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap();

        // An explicitly named remote application still reports that local
        // repair cannot cover it.
        let error = repair_with(
            workspace.path(),
            Some("remote-job"),
            RepairOptions::default(),
            &mut runtime,
        )
        .unwrap_err();
        assert!(matches!(error, CliError::RepairIncomplete(1)), "{error:?}");
    }

    #[test]
    fn hybrid_status_reports_remote_as_unknown() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("hybrid".to_owned())).unwrap();
        pin_editor(workspace.path());
        add_remote_app(workspace.path());
        lock(workspace.path()).unwrap();

        let environment = Environment::load(workspace.path()).unwrap();
        let report = assemble_report(&environment, canned_running(true)).unwrap();
        let remote = report
            .applications
            .iter()
            .find(|application| application.name == "remote-job")
            .unwrap();
        assert_eq!(remote.runtime, "remote");
        assert!(remote.verified);
        assert!(!remote.running_known);
        assert!(remote.running.is_empty());
        // The local side of the mix still observes containers.
        let editor = report
            .applications
            .iter()
            .find(|application| application.name == "editor")
            .unwrap();
        assert!(editor.running_known);
        assert_eq!(
            remote.remote.as_deref(),
            Some("https://exkes.test template=tpl")
        );
    }

    // exkes stub: routes by method + path and records what it saw.
    #[derive(Clone)]
    struct ExkesStub {
        seen: std::rc::Rc<std::cell::RefCell<Vec<velink_runtime::remote::HttpRequest>>>,
    }

    impl ExkesStub {
        fn new() -> Self {
            Self {
                seen: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            }
        }

        fn seen(&self) -> Vec<velink_runtime::remote::HttpRequest> {
            self.seen.borrow().clone()
        }
    }

    impl velink_runtime::remote::Transport for ExkesStub {
        fn send(
            &self,
            _config: &velink_runtime::remote::RemoteConfig,
            request: &velink_runtime::remote::HttpRequest,
        ) -> Result<velink_runtime::remote::HttpResponse, String> {
            use velink_runtime::remote::HttpResponse;
            self.seen.borrow_mut().push(request.clone());
            let response = match (request.method, request.path.as_str()) {
                ("GET", path) if path.starts_with("/v1/workspaces?name=") => HttpResponse {
                    status: 200,
                    body: r#"{"items":[{"id":"ws-1","name":"hybrid","status":"READY","placementState":"VERIFIED"}],"total":1,"limit":50,"offset":0}"#
                        .to_owned(),
                },
                ("POST", "/v1/workspaces") => HttpResponse {
                    status: 202,
                    body: r#"{"id":"ws-1","name":"hybrid","status":"READY","placementState":"VERIFIED"}"#.to_owned(),
                },
                ("GET", "/v1/workspaces/ws-1/runtimes?limit=200") => HttpResponse {
                    status: 200,
                    body: r#"{"items":[],"total":0,"limit":50,"offset":0}"#.to_owned(),
                },
                ("POST", "/v1/workspaces/ws-1/runtimes") => HttpResponse {
                    status: 202,
                    body: r#"{"id":"rt-1","status":"CREATING","templateId":"tpl","labels":{"velink.application":"remote-job"}}"#
                        .to_owned(),
                },
                ("POST", "/v1/workspaces/ws-1/runtimes/rt-1/start") => HttpResponse {
                    status: 202,
                    body: r#"{"id":"rt-1","status":"STARTING","templateId":"tpl","labels":{"velink.application":"remote-job"}}"#
                        .to_owned(),
                },
                (method, path) => {
                    return Err(format!("unexpected {method} {path}"));
                }
            };
            Ok(response)
        }
    }

    fn remote_workspace() -> (tempfile::TempDir, ExkesStub) {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("hybrid".to_owned())).unwrap();
        pin_editor(workspace.path());
        add_remote_app(workspace.path());
        lock(workspace.path()).unwrap();
        (workspace, ExkesStub::new())
    }

    #[test]
    fn deploy_dry_run_contacts_nothing() {
        let (workspace, stub) = remote_workspace();
        deploy_with(
            workspace.path(),
            Some("remote-job"),
            false,
            None,
            true,
            &stub,
        )
        .unwrap();
        assert!(stub.seen().is_empty(), "{:?}", stub.seen());
        assert!(!workspace.path().join(".velink/remote.json").exists());
    }

    #[test]
    fn deploy_creates_starts_and_records_the_runtime() {
        let (workspace, stub) = remote_workspace();
        deploy_with_waiter(
            workspace.path(),
            Some("remote-job"),
            false,
            None,
            false,
            &stub,
            0,
        )
        .unwrap();

        let seen = stub.seen();
        let paths: Vec<&str> = seen.iter().map(|request| request.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/v1/workspaces?name=hybrid",
                "/v1/workspaces/ws-1/runtimes?limit=200",
                "/v1/workspaces/ws-1/runtimes",
                "/v1/workspaces/ws-1/runtimes/rt-1/start",
            ]
        );
        // The runtime request names the template from the manifest.
        let body = seen[2].body.as_deref().expect("body");
        assert!(body.contains(r#""templateId":"tpl""#), "{body}");
        assert!(
            body.contains(r#""velink.application":"remote-job""#),
            "{body}"
        );

        let record = std::fs::read_to_string(workspace.path().join(".velink/remote.json")).unwrap();
        assert!(record.contains("\"rt-1\""), "{record}");
        assert!(record.contains("\"workspaceId\": \"ws-1\""), "{record}");
    }

    #[test]
    fn deploy_reuses_a_running_runtime() {
        #[derive(Clone)]
        struct Existing;
        impl velink_runtime::remote::Transport for Existing {
            fn send(
                &self,
                _config: &velink_runtime::remote::RemoteConfig,
                request: &velink_runtime::remote::HttpRequest,
            ) -> Result<velink_runtime::remote::HttpResponse, String> {
                use velink_runtime::remote::HttpResponse;
                let body = match (request.method, request.path.as_str()) {
                    ("GET", "/v1/workspaces?name=hybrid") => {
                        r#"{"items":[{"id":"ws-1","name":"hybrid","status":"READY"}]}"#
                    }
                    ("GET", "/v1/workspaces/ws-1/runtimes?limit=200") => {
                        r#"{"items":[{"id":"rt-9","status":"RUNNING","labels":{"velink.application":"remote-job"}}]}"#
                    }
                    (method, path) => return Err(format!("unexpected {method} {path}")),
                };
                Ok(HttpResponse {
                    status: 200,
                    body: body.to_owned(),
                })
            }
        }

        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("hybrid".to_owned())).unwrap();
        pin_editor(workspace.path());
        add_remote_app(workspace.path());
        lock(workspace.path()).unwrap();

        deploy_with_waiter(workspace.path(), None, true, None, false, &Existing, 0).unwrap();
        let record = std::fs::read_to_string(workspace.path().join(".velink/remote.json")).unwrap();
        assert!(record.contains("\"rt-9\""), "{record}");
        assert!(record.contains("\"RUNNING\""), "{record}");
    }

    #[test]
    fn deploy_waits_for_a_workspace_to_finish_placing() {
        struct AlwaysCreating;
        impl Clone for AlwaysCreating {
            fn clone(&self) -> Self {
                AlwaysCreating
            }
        }
        impl velink_runtime::remote::Transport for AlwaysCreating {
            fn send(
                &self,
                _config: &velink_runtime::remote::RemoteConfig,
                _request: &velink_runtime::remote::HttpRequest,
            ) -> Result<velink_runtime::remote::HttpResponse, String> {
                use velink_runtime::remote::HttpResponse;
                Ok(HttpResponse {
                    status: 200,
                    body: r#"{"items":[{"id":"ws-1","name":"hybrid","status":"CREATING","placementState":"UNBOUND"}]}"#
                        .to_owned(),
                })
            }
        }

        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("hybrid".to_owned())).unwrap();
        pin_editor(workspace.path());
        add_remote_app(workspace.path());
        lock(workspace.path()).unwrap();

        // Always CREATING: the wait must give up with the real status.
        let error = deploy_with_waiter(
            workspace.path(),
            Some("remote-job"),
            false,
            None,
            false,
            &AlwaysCreating,
            1,
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("CREATING"), "{message}");
        assert!(message.contains("velink deploy"), "{message}");

        // A controller that is already READY deploys without waiting.
        let stub = ExkesStub::new();
        deploy_with_waiter(
            workspace.path(),
            Some("remote-job"),
            false,
            None,
            false,
            &stub,
            0,
        )
        .unwrap();
        let seen = stub.seen();
        assert_eq!(seen[0].path, "/v1/workspaces?name=hybrid");
    }

    #[test]
    fn deploy_rejects_a_non_remote_application() {
        let (workspace, stub) = remote_workspace();
        let error =
            deploy_with(workspace.path(), Some("editor"), false, None, false, &stub).unwrap_err();
        assert!(matches!(error, CliError::Message(_)), "{error:?}");
        assert!(stub.seen().is_empty());
    }

    #[test]
    fn remote_status_reports_the_runtime() {
        #[derive(Clone)]
        struct Running;
        impl velink_runtime::remote::Transport for Running {
            fn send(
                &self,
                _config: &velink_runtime::remote::RemoteConfig,
                request: &velink_runtime::remote::HttpRequest,
            ) -> Result<velink_runtime::remote::HttpResponse, String> {
                use velink_runtime::remote::HttpResponse;
                let body = match (request.method, request.path.as_str()) {
                    ("GET", "/v1/workspaces?name=hybrid") => {
                        r#"{"items":[{"id":"ws-1","name":"hybrid","status":"READY"}]}"#
                    }
                    ("GET", "/v1/workspaces/ws-1/runtimes?limit=200") => {
                        r#"{"items":[{"id":"rt-9","status":"RUNNING","podName":"pod-9","labels":{"velink.application":"remote-job"}}]}"#
                    }
                    (method, path) => return Err(format!("unexpected {method} {path}")),
                };
                Ok(HttpResponse {
                    status: 200,
                    body: body.to_owned(),
                })
            }
        }
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("hybrid".to_owned())).unwrap();
        pin_editor(workspace.path());
        add_remote_app(workspace.path());
        lock(workspace.path()).unwrap();
        remote_with(
            workspace.path(),
            RemoteCommand::Status {
                application: Some("remote-job".to_owned()),
                all: false,
                node: None,
            },
            &Running,
        )
        .unwrap();
    }

    fn canned_running(editor_running: bool) -> Option<Vec<RunningContainer>> {
        let containers = if editor_running {
            vec![
                RunningContainer {
                    id: "abc123".to_owned(),
                    name: "velink-editor-9".to_owned(),
                    application: "editor".to_owned(),
                },
                RunningContainer {
                    id: "zzz999".to_owned(),
                    name: "velink-ghost-1".to_owned(),
                    application: "ghost".to_owned(),
                },
            ]
        } else {
            Vec::new()
        };
        Some(containers)
    }

    #[test]
    fn status_reports_running_containers_and_strays() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let editor = workspace.path().join("applications/editor.yaml");
        let text = std::fs::read_to_string(&editor).unwrap();
        std::fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
        )
        .unwrap();
        lock(workspace.path()).unwrap();

        let environment = Environment::load(workspace.path()).unwrap();
        let report = assemble_report(&environment, canned_running(true)).unwrap();
        let editor = report
            .applications
            .iter()
            .find(|application| application.name == "editor")
            .unwrap();
        assert!(editor.verified);
        assert!(editor.running_known);
        assert_eq!(editor.running, vec!["velink-editor-9 (abc123)".to_owned()]);
        assert_eq!(report.stray, vec!["velink-ghost-1 (ghost)".to_owned()]);
    }

    #[test]
    fn status_without_a_container_cli_reports_unknown() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let environment = Environment::load(workspace.path()).unwrap();
        let report = assemble_report(&environment, None).unwrap();
        assert!(!report.locked);
        assert!(
            report.applications.iter().all(|application| {
                !application.running_known && application.running.is_empty()
            })
        );
        assert!(report.stray.is_empty());
    }

    #[test]
    fn status_detects_manifest_drift() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        lock(workspace.path()).unwrap();
        let browser = workspace.path().join("applications/browser.yaml");
        let text = std::fs::read_to_string(&browser).unwrap();
        std::fs::write(
            &browser,
            text.replace("https://example.com", "https://drifted.example"),
        )
        .unwrap();
        let environment = Environment::load(workspace.path()).unwrap();
        let report = assemble_report(&environment, canned_running(false)).unwrap();
        assert!(report.locked);
        let browser = report
            .applications
            .iter()
            .find(|application| application.name == "browser")
            .unwrap();
        assert!(!browser.verified);
    }

    #[test]
    fn status_json_is_machine_readable() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        lock(workspace.path()).unwrap();
        let environment = Environment::load(workspace.path()).unwrap();
        let report = assemble_report(&environment, canned_running(false)).unwrap();
        let rendered = render_status_json(&report);
        assert!(rendered.contains("\"workspace\": \"st\""));
        assert!(rendered.contains("\"locked\": true"));
        assert!(rendered.contains("\"name\": \"editor\""));
        assert!(rendered.contains("\"verified\": true"));
        assert!(rendered.contains("\"reproducibility\""));
        assert!(rendered.contains("\"achieved\": 0"));
        assert!(rendered.contains("\"state\": \"FAIL\""));
        assert!(rendered.contains("\"UNSUPPORTED\""));
    }

    #[test]
    fn status_json_without_a_lock_has_no_reproducibility() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let environment = Environment::load(workspace.path()).unwrap();
        let report = assemble_report(&environment, None).unwrap();
        assert!(report.levels.is_none());
        assert!(render_status_json(&report).contains("\"reproducibility\": null"));
    }

    #[test]
    fn achieved_level_stops_at_the_first_gap() {
        use velink_env::{LevelState, ReproducibilityLevel};
        let level = |level, state| ReproducibilityLevel {
            level,
            name: "test",
            state,
            details: Vec::new(),
        };
        assert_eq!(
            achieved_level(&[
                level(1, LevelState::Pass),
                level(2, LevelState::Pass),
                level(3, LevelState::Fail),
                level(4, LevelState::Pass),
            ]),
            2
        );
    }

    #[test]
    fn status_reports_env_declarations_without_values() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let editor = workspace.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "# digest: sha256:<64 hex characters>",
                "digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ) + "  env:\n    - name: LOG_LEVEL\n      value: debug\n    - name: API_TOKEN\n      valueFrom:\n        env: TEST_VELINK_STATUS_TOKEN\n",
        )
        .unwrap();
        lock(workspace.path()).unwrap();
        let environment = Environment::load(workspace.path()).unwrap();
        let report = assemble_report(&environment, canned_running(false)).unwrap();
        let editor = report
            .applications
            .iter()
            .find(|application| application.name == "editor")
            .unwrap();
        assert_eq!(
            editor.env,
            vec![
                "LOG_LEVEL=literal".to_owned(),
                "API_TOKEN=env:TEST_VELINK_STATUS_TOKEN".to_owned(),
            ]
        );
        let rendered = render_status_json(&report);
        assert!(rendered.contains(
            "\"env\": [\"LOG_LEVEL=literal\", \"API_TOKEN=env:TEST_VELINK_STATUS_TOKEN\"]"
        ));
        assert!(!rendered.contains("tok-"), "{rendered}");
    }

    #[test]
    fn status_reports_gui_declarations() {
        let workspace = tempfile::tempdir().unwrap();
        init(workspace.path(), Some("st".to_owned())).unwrap();
        let browser = workspace.path().join("applications/browser.yaml");
        let text = fs::read_to_string(&browser).unwrap();
        fs::write(
            &browser,
            text.replace("  browser: firefox\n  url: https://example.com\n", "")
                + "  gui:\n    program: weston-terminal\n    args: [\"--font-size=12\"]\n",
        )
        .unwrap();
        lock(workspace.path()).unwrap();
        let environment = Environment::load(workspace.path()).unwrap();
        let report = assemble_report(&environment, canned_running(false)).unwrap();
        let browser = report
            .applications
            .iter()
            .find(|application| application.name == "browser")
            .unwrap();
        assert_eq!(
            browser.gui.as_deref(),
            Some("weston-terminal --font-size=12")
        );
        // Apps without gui report null, not an empty string.
        let editor = report
            .applications
            .iter()
            .find(|application| application.name == "editor")
            .unwrap();
        assert_eq!(editor.gui, None);
        let rendered = render_status_json(&report);
        assert!(
            rendered.contains("\"gui\": \"weston-terminal --font-size=12\""),
            "{rendered}"
        );
        assert!(rendered.contains("\"gui\": null"), "{rendered}");
    }
}
