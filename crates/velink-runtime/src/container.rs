//! Rootless OCI container backend.
//!
//! The adapter shells out to Podman by default. Command construction is kept
//! separate from process management so it can be tested without a container
//! runtime installed.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use crate::{
    LaunchSpec, LaunchTarget, NetworkPolicy, RuntimeCapabilities, RuntimeError, RuntimeExit,
    RuntimeKind, RuntimeProcess, RuntimeProvider,
};

/// Retry a spawn that fails with `ETXTBSY` ("Text file busy").
///
/// Under heavy parallel spawn load the kernel can refuse `exec` transiently.
/// The failure happens before the new process exists, so retrying the same
/// command is side-effect free. Any other error returns immediately.
fn spawn_with_retry(command: &mut Command) -> std::io::Result<Child> {
    retry_busy(|| command.spawn())
}

/// Same as [`spawn_with_retry`] for commands run to completion.
fn output_with_retry(command: &mut Command) -> std::io::Result<std::process::Output> {
    retry_busy(|| command.output())
}

fn retry_busy<T>(mut attempt: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    const ETXTBSY: i32 = 26;
    let mut tries = 0;
    loop {
        match attempt() {
            Err(error) if error.raw_os_error() == Some(ETXTBSY) && tries < 5 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

/// How the container CLI maps the invoking user.
///
/// Podman uses `--userns=keep-id`; Docker and other OCI CLIs need an explicit
/// `--user` because they default to running the image as root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContainerFlavor {
    Podman,
    Docker,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerConfig {
    /// Container CLI. Defaults to `$VELINK_CONTAINER_BIN`, otherwise the
    /// first of `podman` / `docker` found on `PATH`.
    pub binary: String,
    pub flavor: ContainerFlavor,
}

fn flavor_for(binary: &str) -> ContainerFlavor {
    let name = Path::new(binary)
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.contains("podman") {
        ContainerFlavor::Podman
    } else if name.contains("docker") {
        ContainerFlavor::Docker
    } else {
        ContainerFlavor::Other
    }
}

impl ContainerConfig {
    pub fn new(binary: impl Into<String>) -> Self {
        let binary = binary.into();
        let flavor = flavor_for(&binary);
        Self { binary, flavor }
    }

    pub fn from_env() -> Self {
        let binary = std::env::var("VELINK_CONTAINER_BIN").unwrap_or_else(|_| default_binary());
        let flavor = match std::env::var("VELINK_CONTAINER_FLAVOR").ok().as_deref() {
            Some("podman") => ContainerFlavor::Podman,
            Some("docker") => ContainerFlavor::Docker,
            Some(_) => ContainerFlavor::Other,
            None => flavor_for(&binary),
        };
        Self { binary, flavor }
    }

    /// Host user id to map into the container, if the CLI needs one.
    fn host_user(&self) -> String {
        #[cfg(unix)]
        {
            // SAFETY: getuid/getgid cannot fail.
            let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
            format!("{uid}:{gid}")
        }
        #[cfg(not(unix))]
        {
            // No POSIX user ids here; run as root inside the container.
            // The capability drop and no-new-privileges flags still apply.
            String::from("0:0")
        }
    }
}

impl Default for ContainerConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

struct Running {
    process: RuntimeProcess,
    child: Child,
    name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunningContainer {
    /// Short container ID reported by the container CLI.
    pub id: String,
    /// The `--name` Velink assigned at creation.
    pub name: String,
    /// The value of the `velink.application` label.
    pub application: String,
}

pub struct ContainerRuntime {
    config: ContainerConfig,
    next: u64,
    children: Vec<Running>,
}

impl ContainerRuntime {
    pub fn new(config: ContainerConfig) -> Self {
        Self {
            config,
            next: 0,
            children: Vec::new(),
        }
    }

    pub fn from_env() -> Self {
        Self::new(ContainerConfig::from_env())
    }

    pub fn running(&self) -> usize {
        self.children.len()
    }

    /// Whether the configured container CLI exists. Checked before any
    /// spawn so a missing Podman fails with guidance instead of I/O noise.
    pub fn cli_available(&self) -> bool {
        cli_available(&self.config)
    }

    /// The configured container binary name, for diagnostics.
    pub fn binary_name(&self) -> &str {
        &self.config.binary
    }

    /// Resolve `reference` (a repository with optional tag) to the manifest
    /// digest `sha256:<64 hex>` the CLI would run. `velink lock` uses this
    /// to pin images that were registered without a digest.
    ///
    /// Asks the local daemon first (`image inspect`, which downloads nothing
    /// when the image is already there) and pulls when it is missing, so the
    /// pinned digest always names what `run` would execute.
    pub fn resolve_image_digest(&self, reference: &str) -> Result<String, RuntimeError> {
        let normalized = with_default_tag(reference);
        if let Some(digest) = self.local_repo_digest(&normalized)? {
            return Ok(digest);
        }
        let mut pull = std::process::Command::new(&self.config.binary);
        pull.arg("pull").arg(&normalized).stdin(Stdio::null());
        let output = output_with_retry(&mut pull).map_err(|error| {
            RuntimeError::Backend(format!("could not start {}: {error}", self.config.binary))
        })?;
        if !output.status.success() {
            return Err(RuntimeError::Backend(format!(
                "could not resolve the digest of {normalized}: {} pull failed: {}",
                self.config.binary,
                first_line(&output.stderr)
            )));
        }
        self.local_repo_digest(&normalized)?.ok_or_else(|| {
            RuntimeError::Backend(format!(
                "{normalized}: {} reported no repository digest; set spec.image.digest manually",
                self.config.binary
            ))
        })
    }

    /// The manifest digest the local daemon records for `reference`, or
    /// `None` when the image is not local. Spawn failures surface as errors;
    /// a non-zero exit just means "not here" and the caller pulls.
    fn local_repo_digest(&self, reference: &str) -> Result<Option<String>, RuntimeError> {
        let mut command = std::process::Command::new(&self.config.binary);
        command
            .arg("image")
            .arg("inspect")
            .arg(reference)
            .stdin(Stdio::null());
        let output = output_with_retry(&mut command).map_err(|error| {
            RuntimeError::Backend(format!("could not start {}: {error}", self.config.binary))
        })?;
        if !output.status.success() {
            return Ok(None);
        }
        Ok(parse_repo_digests(
            &String::from_utf8_lossy(&output.stdout),
            reference,
        ))
    }

    /// Container CLI arguments for a spec. Exposed for tests and diagnostics.
    pub fn arguments(&self, spec: &LaunchSpec, name: &str) -> Result<Vec<String>, RuntimeError> {
        self.arguments_inner(spec, Some(name))
    }

    /// Arguments for an interactive run attached to a terminal.
    ///
    /// Stdin stays open and a TTY is allocated. No `--name` is used so a
    /// restored terminal tab never collides with a previous container; the
    /// application label still lets `velink stop --all` find it.
    pub fn interactive_arguments(&self, spec: &LaunchSpec) -> Result<Vec<String>, RuntimeError> {
        let mut args = self.arguments_inner(spec, None)?;
        // Flags must come before the image.
        args.insert(1, "-i".to_owned());
        args.insert(2, "-t".to_owned());
        Ok(args)
    }

    fn arguments_inner(
        &self,
        spec: &LaunchSpec,
        name: Option<&str>,
    ) -> Result<Vec<String>, RuntimeError> {
        let LaunchTarget::Oci { image, command } = &spec.target else {
            return Err(RuntimeError::Unsupported("host browser launches"));
        };
        if !is_pinned_image(image) {
            return Err(RuntimeError::InvalidRequest(format!(
                "image {image} is not pinned with @sha256:<64 hex>"
            )));
        }
        let mut args = vec![
            "run".to_owned(),
            "--rm".to_owned(),
            "--label".to_owned(),
            format!("velink.application={}", spec.application),
            "--security-opt=no-new-privileges".to_owned(),
            "--cap-drop=ALL".to_owned(),
        ];
        if let Some(name) = name {
            args.push("--name".to_owned());
            args.push(name.to_owned());
        }
        match self.config.flavor {
            ContainerFlavor::Podman => args.push("--userns=keep-id".to_owned()),
            ContainerFlavor::Docker | ContainerFlavor::Other => {
                args.push("--user".to_owned());
                args.push(self.config.host_user());
            }
        }
        if spec.read_only_root {
            args.push("--read-only".to_owned());
            args.push("--tmpfs".to_owned());
            args.push("/tmp".to_owned());
        }
        match spec.network {
            NetworkPolicy::None => args.push("--network=none".to_owned()),
            NetworkPolicy::Bridge => args.push("--network=bridge".to_owned()),
            NetworkPolicy::Host => args.push("--network=host".to_owned()),
        }
        // Loopback-only so a desktop app's VNC server is never exposed to the
        // LAN; the viewer connects to 127.0.0.1.
        for (host, container) in &spec.publish {
            args.push("-p".to_owned());
            args.push(format!("127.0.0.1:{host}:{container}"));
        }
        for (key, value) in &spec.env {
            args.push("-e".to_owned());
            args.push(format!("{key}={value}"));
        }
        for mount in &spec.mounts {
            let mut value = format!("{}:{}", mount.host.display(), mount.container.display());
            if mount.read_only {
                value.push_str(":ro");
            }
            args.push("-v".to_owned());
            args.push(value);
        }
        args.push(image.clone());
        args.extend(command.iter().cloned());
        Ok(args)
    }

    fn container_name(&mut self, application: &str) -> String {
        self.next += 1;
        let mut name = String::from("velink-");
        for character in application.chars() {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                name.push(character);
            } else {
                name.push('-');
            }
        }
        name.push_str(&format!("-{}-{}", std::process::id(), self.next));
        name
    }

    fn remove_container(&self, name: &str) {
        let _ = Command::new(&self.config.binary)
            .args(["rm", "-f", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// Stop every running container that carries the application's label.
    /// Returns the stopped container names. Missing CLI or daemon errors
    /// surface as errors here, unlike the best-effort cleanup in `stop`.
    pub fn remove_by_application(&self, application: &str) -> Result<Vec<String>, RuntimeError> {
        self.act_on_application(application, "stop", &["rm", "-f"])
    }

    /// Freeze every running container of the application (`podman pause`,
    /// cgroup freezer). Processes stop consuming CPU while memory and
    /// filesystem state stay intact.
    pub fn suspend_by_application(&self, application: &str) -> Result<Vec<String>, RuntimeError> {
        self.act_on_application(application, "suspend", &["pause"])
    }

    /// Thaw containers frozen with [`ContainerRuntime::suspend_by_application`].
    pub fn resume_by_application(&self, application: &str) -> Result<Vec<String>, RuntimeError> {
        self.act_on_application(application, "resume", &["unpause"])
    }

    /// Run a command in every running container of the application
    /// (`podman exec <name> <argv...>`). Returns `(container name,
    /// combined output)` pairs in listing order. Non-interactive: stdin
    /// is closed, stdout and stderr are captured together.
    /// An empty result means nothing is running, not an error.
    pub fn exec_in_application(
        &self,
        application: &str,
        argv: &[String],
    ) -> Result<Vec<(String, String)>, RuntimeError> {
        let mut collected = Vec::new();
        for container in self
            .list()?
            .into_iter()
            .filter(|container| container.application == application)
        {
            let mut command = std::process::Command::new(&self.config.binary);
            command
                .arg("exec")
                .arg(&container.name)
                .args(argv)
                .stdin(Stdio::null())
                .stderr(Stdio::piped());
            let output = output_with_retry(&mut command).map_err(|error| {
                RuntimeError::Backend(format!("could not exec in {}: {error}", container.name))
            })?;
            if !output.status.success() {
                return Err(RuntimeError::Backend(format!(
                    "{} exec in {} failed: {}",
                    self.config.binary,
                    container.name,
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
            combined.push_str(&String::from_utf8_lossy(&output.stderr));
            collected.push((container.name, combined));
        }
        Ok(collected)
    }

    /// Copy a host path into every running container of the application
    /// (`podman cp <host> <container>:<path>`). Returns the container names
    /// that received the copy. Empty when nothing runs, not an error.
    pub fn copy_into_application(
        &self,
        application: &str,
        host: &std::path::Path,
        container_path: &str,
    ) -> Result<Vec<String>, RuntimeError> {
        self.copy_application(application, &host.to_string_lossy(), container_path, true)
    }

    /// Copy a path out of every running container of the application
    /// (`podman cp <container>:<path> <host>`).
    pub fn copy_from_application(
        &self,
        application: &str,
        container_path: &str,
        host: &std::path::Path,
    ) -> Result<Vec<String>, RuntimeError> {
        self.copy_application(application, &host.to_string_lossy(), container_path, false)
    }

    /// Run a command in one container without capturing its output.
    fn exec_raw(&self, container: &str, argv: &[&str]) -> Result<(), RuntimeError> {
        let mut command = std::process::Command::new(&self.config.binary);
        command
            .arg("exec")
            .arg(container)
            .args(argv)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::null());
        let output = output_with_retry(&mut command).map_err(|error| {
            RuntimeError::Backend(format!("could not exec in {container}: {error}"))
        })?;
        if !output.status.success() {
            return Err(RuntimeError::Backend(format!(
                "{} exec in {container} failed",
                self.config.binary
            )));
        }
        Ok(())
    }

    fn copy_application(
        &self,
        application: &str,
        host: &str,
        container_path: &str,
        into: bool,
    ) -> Result<Vec<String>, RuntimeError> {
        let mut copied = Vec::new();
        for container in self
            .list()?
            .into_iter()
            .filter(|container| container.application == application)
        {
            // `docker cp` needs the destination directory to exist.
            let mut made_dir = true;
            if into {
                if let Some(parent) = std::path::Path::new(container_path).parent() {
                    if parent != std::path::Path::new("") {
                        made_dir = self
                            .exec_raw(&container.name, &["mkdir", "-p", &parent.to_string_lossy()])
                            .is_ok();
                    }
                }
            }
            let mut command = std::process::Command::new(&self.config.binary);
            command
                .arg("cp")
                .stdin(Stdio::null())
                .stderr(Stdio::piped());
            if into {
                command
                    .arg(host)
                    .arg(format!("{}:{container_path}", container.name));
            } else {
                command
                    .arg(format!("{}:{container_path}", container.name))
                    .arg(host);
            }
            let output = output_with_retry(&mut command).map_err(|error| {
                RuntimeError::Backend(format!("could not copy for {}: {error}", container.name))
            })?;
            if !output.status.success() {
                let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                let hint = if into && !made_dir {
                    " (destination not writable: check readOnlyRootFilesystem and the declared mounts)"
                } else {
                    ""
                };
                return Err(RuntimeError::Backend(format!(
                    "{} cp for {} failed: {detail}{hint}",
                    self.config.binary, container.name
                )));
            }
            copied.push(container.name);
        }
        Ok(copied)
    }

    /// Fetch `logs` output for every running container of the application.
    /// Returns `(container name, log output)` pairs in listing order.
    /// An empty result means nothing is running, not an error.
    pub fn logs_by_application(
        &self,
        application: &str,
        tail: Option<usize>,
    ) -> Result<Vec<(String, String)>, RuntimeError> {
        let mut collected = Vec::new();
        for container in self
            .list()?
            .into_iter()
            .filter(|container| container.application == application)
        {
            let mut command = std::process::Command::new(&self.config.binary);
            command
                .arg("logs")
                .stdin(Stdio::null())
                .stderr(Stdio::piped());
            let tail_arg;
            if let Some(lines) = tail {
                tail_arg = lines.to_string();
                command.arg("--tail").arg(&tail_arg);
            }
            command.arg(&container.name);
            let output = output_with_retry(&mut command).map_err(|error| {
                RuntimeError::Backend(format!(
                    "could not read logs of {}: {error}",
                    container.name
                ))
            })?;
            if !output.status.success() {
                return Err(RuntimeError::Backend(format!(
                    "{} logs of {} failed: {}",
                    self.config.binary,
                    container.name,
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            collected.push((
                container.name,
                String::from_utf8_lossy(&output.stdout).into_owned(),
            ));
        }
        Ok(collected)
    }

    /// Run `<bin> <args...> <name>` for every running container of the
    /// application. Returns the affected container names.
    fn act_on_application(
        &self,
        application: &str,
        verb: &str,
        args: &[&str],
    ) -> Result<Vec<String>, RuntimeError> {
        let mut affected = Vec::new();
        for container in self
            .list()?
            .into_iter()
            .filter(|container| container.application == application)
        {
            let mut command = std::process::Command::new(&self.config.binary);
            command
                .args(args.iter().chain(std::iter::once(&container.name.as_str())))
                .stdin(Stdio::null())
                .stderr(Stdio::piped());
            let output = output_with_retry(&mut command).map_err(|error| {
                RuntimeError::Backend(format!("could not {verb} {}: {error}", container.name))
            })?;
            if !output.status.success() {
                return Err(RuntimeError::Backend(format!(
                    "could not {verb} {}: {}",
                    container.name,
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            affected.push(container.name);
        }
        Ok(affected)
    }
}

impl RuntimeProvider for ContainerRuntime {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::LocalContainer
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::LOCAL_CONTAINER
    }

    fn create(&mut self, spec: &LaunchSpec) -> Result<RuntimeProcess, RuntimeError> {
        let name = self.container_name(&spec.application);
        let args = self.arguments(spec, &name)?;
        for mount in &spec.mounts {
            // The host side usually needs its directory created (workspace,
            // config, cache). Skip it when something already exists there, so
            // file mounts such as the Wayland socket are left alone.
            if !mount.host.exists() {
                std::fs::create_dir_all(&mount.host).map_err(|error| {
                    RuntimeError::Backend(format!("{}: {error}", mount.host.display()))
                })?;
            }
        }
        let stderr = if std::env::var_os("VELINK_CONTAINER_LOG").is_some() {
            Stdio::inherit()
        } else {
            Stdio::null()
        };
        let mut command = Command::new(&self.config.binary);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);
        let child = spawn_with_retry(&mut command).map_err(|error| {
            RuntimeError::Backend(format!("could not start {}: {error}", self.config.binary))
        })?;
        let id = child.id();
        self.children.push(Running {
            process: RuntimeProcess { id },
            child,
            name,
        });
        Ok(RuntimeProcess { id })
    }

    fn stop(&mut self, process: RuntimeProcess) -> Result<(), RuntimeError> {
        let index = self
            .children
            .iter()
            .position(|running| running.process == process)
            .ok_or(RuntimeError::UnknownProcess(process))?;
        let mut running = self.children.remove(index);
        let _ = running.child.kill();
        let _ = running.child.wait();
        self.remove_container(&running.name);
        Ok(())
    }

    fn reap(&mut self) -> Vec<RuntimeExit> {
        let mut exits = Vec::new();
        let mut index = 0;
        while index < self.children.len() {
            match self.children[index].child.try_wait() {
                Ok(Some(status)) => {
                    let running = self.children.remove(index);
                    exits.push(RuntimeExit {
                        process: running.process,
                        success: status.success(),
                    });
                }
                Ok(None) | Err(_) => index += 1,
            }
        }
        exits
    }

    fn stop_all(&mut self) {
        let names: Vec<String> = self
            .children
            .iter_mut()
            .map(|running| {
                let _ = running.child.kill();
                let _ = running.child.wait();
                running.name.clone()
            })
            .collect();
        self.children.clear();
        for name in names {
            self.remove_container(&name);
        }
    }

    fn suspend(&mut self, process: RuntimeProcess) -> Result<(), RuntimeError> {
        let name = self.name_of(process)?;
        self.container_verb(&name, "pause", "pause")
    }

    fn resume(&mut self, process: RuntimeProcess) -> Result<(), RuntimeError> {
        let name = self.name_of(process)?;
        self.container_verb(&name, "unpause", "unpause")
    }
}

impl ContainerRuntime {
    /// The container name behind a handle, so a stale ID cannot pause an
    /// unrelated container.
    fn name_of(&self, process: RuntimeProcess) -> Result<String, RuntimeError> {
        self.children
            .iter()
            .find(|running| running.process == process)
            .map(|running| running.name.clone())
            .ok_or(RuntimeError::UnknownProcess(process))
    }

    /// Run one container CLI verb (`pause`/`unpause`) against a container.
    /// `rm -f` works on a paused container, so cleanup is unaffected.
    fn container_verb(&self, name: &str, verb: &str, label: &str) -> Result<(), RuntimeError> {
        let mut command = Command::new(&self.config.binary);
        command
            .args([verb, name])
            .stdin(Stdio::null())
            .stderr(Stdio::piped());
        let output = output_with_retry(&mut command)
            .map_err(|error| RuntimeError::Backend(format!("could not {label} {name}: {error}")))?;
        if !output.status.success() {
            return Err(RuntimeError::Backend(format!(
                "could not {label} {}: {}",
                name,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }
}

impl ContainerRuntime {
    /// Containers started by Velink (they carry the `velink.application`
    /// label), queried from the container CLI. Used for drift detection:
    /// anything running that the workspace does not describe is reported.
    pub fn list(&self) -> Result<Vec<RunningContainer>, RuntimeError> {
        let mut command = std::process::Command::new(&self.config.binary);
        command
            .args([
                "ps",
                "--filter",
                "label=velink.application",
                "--format",
                "{{.ID}} {{.Names}} {{.Labels}}",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::piped());
        let output = output_with_retry(&mut command).map_err(|error| {
            RuntimeError::Backend(format!(
                "could not list containers with {}: {error}",
                self.config.binary
            ))
        })?;
        if !output.status.success() {
            return Err(RuntimeError::Backend(format!(
                "{} ps failed: {}",
                self.config.binary,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(parse_ps(&String::from_utf8_lossy(&output.stdout)))
    }
}

/// Parse `<id> <name> <k=v,k=v>` lines. Lines without our label are skipped,
/// so containers from other tools never appear in drift reports.
fn parse_ps(text: &str) -> Vec<RunningContainer> {
    let mut containers = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, ' ');
        let (Some(id), Some(name), Some(labels)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let application = labels.split(',').find_map(|entry| {
            entry
                .split_once('=')
                .filter(|(key, _)| key.trim() == "velink.application")
                .map(|(_, value)| value.trim().to_owned())
        });
        if let Some(application) = application.filter(|value| !value.is_empty()) {
            containers.push(RunningContainer {
                id: id.to_owned(),
                name: name.to_owned(),
                application,
            });
        }
    }
    containers
}

fn is_pinned_image(image: &str) -> bool {
    let Some((_, digest)) = image.rsplit_once('@') else {
        return false;
    };
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `digest` is `sha256:` followed by 64 hex characters.
fn is_sha256_digest(digest: &str) -> bool {
    digest
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// The repository part of `reference`: everything before `@`, without a
/// tag in the final path segment (`host:5000/repo:tag` -> `host:5000/repo`).
fn repository_of(reference: &str) -> String {
    let reference = reference.split('@').next().unwrap_or(reference);
    let tail_start = reference.rfind('/').map_or(0, |index| index + 1);
    match reference[tail_start..].find(':') {
        Some(colon) => format!(
            "{}{}",
            &reference[..tail_start],
            &reference[tail_start..tail_start + colon]
        ),
        None => reference.to_owned(),
    }
}

/// `reference` with an explicit tag, so `image inspect` never guesses.
fn with_default_tag(reference: &str) -> String {
    if repository_of(reference) == reference {
        format!("{reference}:latest")
    } else {
        reference.to_owned()
    }
}

/// The manifest digest from an `image inspect` report. Prefers the
/// `RepoDigests` entry that names `reference`'s repository and falls back
/// to the only entry, which is what single-repository images carry.
fn parse_repo_digests(stdout: &str, reference: &str) -> Option<String> {
    let report: serde_json::Value = serde_json::from_str(stdout).ok()?;
    let entries = report.as_array()?.first()?.get("RepoDigests")?.as_array()?;
    let wanted = repository_of(reference);
    let mut single: Option<&str> = None;
    let mut count = 0;
    for entry in entries {
        let Some(entry) = entry.as_str() else {
            continue;
        };
        let Some((_, digest)) = entry.split_once('@') else {
            continue;
        };
        if !is_sha256_digest(digest) {
            continue;
        }
        count += 1;
        single = Some(digest);
        if repository_of(entry) == wanted {
            return Some(digest.to_owned());
        }
    }
    if count == 1 {
        single.map(str::to_owned)
    } else {
        None
    }
}

/// The first non-empty line of `stderr`, for error messages.
fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .find(|line| !line.trim().is_empty())
        .map_or_else(|| "(no output)".to_owned(), str::to_owned)
}

/// Whether the configured container CLI exists on `PATH`.
pub fn cli_available(config: &ContainerConfig) -> bool {
    let binary = Path::new(&config.binary);
    if binary.components().count() > 1 {
        return binary.is_file();
    }
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join(binary).is_file()))
        .unwrap_or(false)
}

/// The container CLI to use when `VELINK_CONTAINER_BIN` is unset: the
/// first of `podman`, `docker` that exists on `PATH`. Rootless Podman is
/// the documented default, but plenty of machines only ship Docker (macOS
/// and Windows Docker Desktop, CI images), and forcing an environment
/// variable just to run anything is noise.
fn default_binary() -> String {
    default_binary_from(std::env::var_os("PATH").unwrap_or_default())
}

/// [`default_binary`] with an injected `PATH`.
fn default_binary_from(path: std::ffi::OsString) -> String {
    for candidate in ["podman", "docker"] {
        let found = std::env::split_paths(&path).any(|dir| {
            dir.join(candidate).is_file() || dir.join(format!("{candidate}.exe")).is_file()
        });
        if found {
            return candidate.to_owned();
        }
    }
    "podman".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MountSpec;

    const DIGEST: &str = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn runtime() -> ContainerRuntime {
        ContainerRuntime::new(ContainerConfig::new("podman"))
    }

    #[test]
    fn container_capabilities_are_explicit() {
        let runtime = runtime();
        let capabilities = runtime.capabilities();
        assert_eq!(runtime.kind(), RuntimeKind::LocalContainer);
        assert!(capabilities.isolation);
        assert!(capabilities.read_only_root);
        assert!(capabilities.persistent_storage);
        assert!(!capabilities.snapshot);
        assert!(!capabilities.detach);
    }

    #[test]
    fn published_ports_bind_loopback_only() {
        let image = format!("docker.io/library/alpine@{DIGEST}");
        let spec = LaunchSpec::oci("desk", &image, vec!["x11vnc".to_owned()])
            .with_published_port(5901, 5901);
        let args = runtime().arguments(&spec, "velink-desk-1").unwrap();
        let position = args
            .iter()
            .position(|argument| argument == "-p")
            .expect("publish flag");
        assert_eq!(args[position + 1], "127.0.0.1:5901:5901");
    }

    #[test]
    fn interactive_arguments_attach_a_tty_and_skip_the_name() {
        let image = format!("docker.io/library/alpine@{DIGEST}");
        let spec = LaunchSpec::oci("shell", &image, vec!["sh".to_owned()])
            .with_read_only_root(true)
            .with_network(NetworkPolicy::None);
        let args = runtime()
            .interactive_arguments(&spec)
            .expect("interactive args");
        assert_eq!(args.first().map(String::as_str), Some("run"));
        assert_eq!(args.get(1).map(String::as_str), Some("-i"));
        assert_eq!(args.get(2).map(String::as_str), Some("-t"));
        assert!(!args.iter().any(|arg| arg == "--name"));
        assert!(args.contains(&"--read-only".to_owned()));
        let position = args
            .iter()
            .position(|arg| arg == &image)
            .expect("image is present");
        assert_eq!(args.get(position + 1).map(String::as_str), Some("sh"));
    }

    #[test]
    fn command_is_rootless_and_locked_down() {
        let spec = LaunchSpec::oci(
            "editor",
            format!("docker.io/library/alpine@{DIGEST}"),
            vec!["/bin/sh".to_owned()],
        )
        .with_mount(MountSpec::new("/tmp/workspace", "/workspace"))
        .with_mount(MountSpec::new("/tmp/config", "/config").read_only(true))
        .with_env("LANG", "C.UTF-8")
        .with_network(NetworkPolicy::None);
        let args = runtime().arguments(&spec, "velink-editor-1").unwrap();
        assert!(args.starts_with(&["run".to_owned(), "--rm".to_owned()]));
        assert!(args.contains(&"--read-only".to_owned()));
        assert!(args.contains(&"--network=none".to_owned()));
        assert!(args.contains(&"--cap-drop=ALL".to_owned()));
        assert!(args.contains(&"--userns=keep-id".to_owned()));
        assert!(args.contains(&"LANG=C.UTF-8".to_owned()));
        assert!(args.contains(&"/tmp/workspace:/workspace".to_owned()));
        assert!(args.contains(&"/tmp/config:/config:ro".to_owned()));
        let image = args
            .iter()
            .position(|argument| argument.starts_with("docker.io/library/alpine@sha256:"))
            .unwrap();
        assert_eq!(args[image + 1], "/bin/sh");
    }

    #[test]
    fn docker_maps_the_host_user_without_podman_userns() {
        let spec = LaunchSpec::oci(
            "editor",
            format!("docker.io/library/alpine@{DIGEST}"),
            vec!["/bin/sh".to_owned()],
        );
        let config = ContainerConfig::new("docker");
        assert_eq!(config.flavor, ContainerFlavor::Docker);
        let args = ContainerRuntime::new(config)
            .arguments(&spec, "test")
            .unwrap();
        assert!(!args.contains(&"--userns=keep-id".to_owned()));
        let user = args
            .iter()
            .position(|argument| argument == "--user")
            .expect("--user");
        assert!(args[user + 1].contains(':'));
    }

    #[test]
    fn flavor_follows_the_binary_name() {
        assert_eq!(flavor_for("/usr/bin/podman"), ContainerFlavor::Podman);
        assert_eq!(flavor_for("/usr/local/bin/docker"), ContainerFlavor::Docker);
        assert_eq!(flavor_for("nerdctl"), ContainerFlavor::Other);
    }

    #[test]
    fn default_binary_prefers_podman_then_docker() {
        // Nothing on PATH: podman stays the documented default.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            default_binary_from(empty.path().as_os_str().to_owned()),
            "podman"
        );
        // Only docker: use it (Docker Desktop machines look like this).
        let docker_only = tempfile::tempdir().unwrap();
        std::fs::write(docker_only.path().join("docker"), "").unwrap();
        assert_eq!(
            default_binary_from(docker_only.path().as_os_str().to_owned()),
            "docker"
        );
        // Podman wins when both exist.
        std::fs::write(docker_only.path().join("podman"), "").unwrap();
        assert_eq!(
            default_binary_from(docker_only.path().as_os_str().to_owned()),
            "podman"
        );
        // Windows-style .exe names count too.
        let windows = tempfile::tempdir().unwrap();
        std::fs::write(windows.path().join("docker.exe"), "").unwrap();
        assert_eq!(
            default_binary_from(windows.path().as_os_str().to_owned()),
            "docker"
        );
        // The result drives the flavor like any other binary name.
        assert_eq!(
            flavor_for(&default_binary_from(std::ffi::OsString::new())),
            ContainerFlavor::Podman
        );
    }

    #[test]
    fn unpinned_images_are_rejected() {
        let spec = LaunchSpec::oci("editor", "docker.io/library/alpine:latest", Vec::new());
        assert!(matches!(
            runtime().arguments(&spec, "test"),
            Err(RuntimeError::InvalidRequest(_))
        ));
    }

    #[test]
    fn browser_targets_are_rejected() {
        let spec = LaunchSpec::browser(velink_core::BrowserKind::Firefox, "https://example.com");
        assert!(matches!(
            runtime().arguments(&spec, "test"),
            Err(RuntimeError::Unsupported(_))
        ));
    }

    #[test]
    fn pinned_images_are_checked() {
        assert!(is_pinned_image(&format!("alpine@{DIGEST}")));
        assert!(!is_pinned_image("alpine:latest"));
        assert!(!is_pinned_image(&format!(
            "alpine@sha256:{}",
            "g".repeat(64)
        )));
    }

    #[test]
    fn repositories_and_tags_are_split() {
        assert_eq!(repository_of("alpine"), "alpine");
        assert_eq!(repository_of("alpine:3.20"), "alpine");
        assert_eq!(
            repository_of("harbor.kigawa.net:5000/team/app:1.2"),
            "harbor.kigawa.net:5000/team/app"
        );
        assert_eq!(repository_of(&format!("alpine@{DIGEST}")), "alpine");
        assert_eq!(with_default_tag("alpine"), "alpine:latest");
        assert_eq!(with_default_tag("alpine:3.20"), "alpine:3.20");
        assert_eq!(with_default_tag("host:5000/app"), "host:5000/app:latest");
        assert_eq!(
            with_default_tag(&format!("alpine@{DIGEST}")),
            format!("alpine@{DIGEST}")
        );
    }

    #[test]
    fn repo_digests_prefer_the_matching_repository() {
        let other = format!("sha256:{}", "a".repeat(64));
        let report = format!(
            r#"[{{"RepoDigests":["other/repo@{DIGEST}", "docker.io/library/alpine@{other}"]}}]"#
        );
        assert_eq!(
            parse_repo_digests(&report, "docker.io/library/alpine:3.20"),
            Some(other)
        );
        // One entry is trusted even when the name differs (`debian` was
        // pulled as `docker.io/library/debian`).
        let single = format!(r#"[{{"RepoDigests":["debian@{DIGEST}"]}}]"#);
        assert_eq!(
            parse_repo_digests(&single, "docker.io/library/debian:bookworm"),
            Some(DIGEST.to_owned())
        );
        // Several entries and no match: never guess.
        let two = format!(
            r#"[{{"RepoDigests":["a@{DIGEST}", "b@sha256:{}"]}}]"#,
            "b".repeat(64)
        );
        assert_eq!(parse_repo_digests(&two, "c:latest"), None);
        assert_eq!(parse_repo_digests("not json", "alpine"), None);
        assert_eq!(
            parse_repo_digests(r#"[{{"RepoDigests":[]}}]"#, "alpine"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_image_digest_asks_the_daemon_without_pulling() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        let log = directory.path().join("calls.log");
        let log_display = log.display().to_string();
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = image ]; then printf '%s' '[{{\"RepoDigests\":[\"docker.io/library/alpine@{DIGEST}\"]}}]'; else printf '%s\\n' \"$@\" >> {log_display}; fi\nexit 0\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.display().to_string()));
        assert_eq!(
            runtime
                .resolve_image_digest("docker.io/library/alpine:3.20")
                .unwrap(),
            DIGEST
        );
        assert!(!log.exists(), "a local image must not be pulled");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_image_digest_pulls_when_the_image_is_missing() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        let log = directory.path().join("calls.log");
        let flag = directory.path().join("pulled");
        let log_display = log.display().to_string();
        let flag_display = flag.display().to_string();
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = image ]; then\n  if [ -f {flag_display} ]; then printf '%s' '[{{\"RepoDigests\":[\"docker.io/library/alpine@{DIGEST}\"]}}]'; exit 0; fi\n  exit 1\nfi\nprintf '%s\\n' \"$@\" >> {log_display}\ntouch {flag_display}\nexit 0\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.display().to_string()));
        assert_eq!(
            runtime
                .resolve_image_digest("docker.io/library/alpine:3.20")
                .unwrap(),
            DIGEST
        );
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls.contains("pull\ndocker.io/library/alpine:3.20"),
            "expected a pull, got: {calls}"
        );
    }

    #[test]
    fn unknown_processes_are_reported() {
        let mut runtime = runtime();
        assert!(matches!(
            runtime.stop(RuntimeProcess { id: 9 }),
            Err(RuntimeError::UnknownProcess(_))
        ));
    }

    /// Stub `ps` that prints canned output. Records nothing else.
    fn stub_ps_bin(output: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        std::fs::write(&stub, format!("#!/bin/sh\nprintf '%s' '{output}'\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Sync so the stub is never executed while still being flushed.
            std::fs::File::open(&stub).unwrap().sync_all().unwrap()
        }
        (directory, stub)
    }

    /// Stub `ps` plus a log of every other invocation's arguments.
    fn stub_ps_recording(ps: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        let log = directory.path().join("calls.log");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = ps ]; then printf '%s' '{ps}'; else printf '%s\\n' \"$@\" >> {}; fi\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::File::open(&stub).unwrap().sync_all().unwrap();
        }
        (directory, stub, log)
    }

    #[test]
    fn copy_into_application_uses_cp_for_running_containers() {
        let (_directory, stub, log) =
            stub_ps_recording("aaa111 velink-editor-1 velink.application=editor\n");
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        let names = runtime
            .copy_into_application(
                "editor",
                std::path::Path::new("/tmp/live.txt"),
                "/work/live.txt",
            )
            .unwrap();
        assert_eq!(names, vec!["velink-editor-1"]);
        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(
            recorded.contains("cp\n/tmp/live.txt\nvelink-editor-1:/work/live.txt"),
            "{recorded}"
        );
    }

    #[test]
    fn copy_from_application_reverses_the_arguments() {
        let (_directory, stub, log) =
            stub_ps_recording("aaa111 velink-editor-1 velink.application=editor\n");
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        let names = runtime
            .copy_from_application(
                "editor",
                "/work/out.txt",
                std::path::Path::new("/tmp/out.txt"),
            )
            .unwrap();
        assert_eq!(names, vec!["velink-editor-1"]);
        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(
            recorded.contains("cp\nvelink-editor-1:/work/out.txt\n/tmp/out.txt"),
            "{recorded}"
        );
    }

    #[test]
    fn copy_with_no_running_container_is_not_an_error() {
        let (_directory, stub, log) = stub_ps_recording("");
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        let names = runtime
            .copy_into_application("editor", std::path::Path::new("/tmp/x"), "/work/x")
            .unwrap();
        assert!(names.is_empty());
        assert!(!log.exists(), "nothing to copy means no CLI call");
    }

    #[test]
    fn ps_output_is_parsed_by_label() {
        let (_directory, stub) = stub_ps_bin(
            "abc123 velink-editor-1-100-1 velink.application=editor\n\
             def456 velink-browser-9 other=1,velink.application=browser\n\
             stray line without labels\n\
             ghi789 other-container com.example.foo=bar\n",
        );
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        let containers = runtime.list().unwrap();
        assert_eq!(containers.len(), 2);
        assert_eq!(
            containers[0],
            RunningContainer {
                id: "abc123".to_owned(),
                name: "velink-editor-1-100-1".to_owned(),
                application: "editor".to_owned(),
            }
        );
        assert_eq!(containers[1].application, "browser");
    }

    #[test]
    fn empty_ps_output_means_no_drift() {
        let (_directory, stub) = stub_ps_bin("");
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        assert!(runtime.list().unwrap().is_empty());
    }

    #[test]
    fn failing_ps_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        std::fs::write(&stub, "#!/bin/sh\necho boom >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Sync so the stub is never executed while still being flushed.
            std::fs::File::open(&stub).unwrap().sync_all().unwrap()
        }
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        assert!(matches!(runtime.list(), Err(RuntimeError::Backend(_))));
    }

    /// Stub answering `ps` with canned output and recording `rm` targets.
    fn stub_ps_rm_bin(ps: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let stub = directory.path().join("podman-stub");
        let log = directory.path().join("rm.log");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = ps ]; then printf '%s' '{ps}'; else printf '%s\\n' \"$@\" >> {};\nfi\n",
                log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Sync so the stub is never executed while still being flushed.
            std::fs::File::open(&stub).unwrap().sync_all().unwrap()
        }
        (directory, stub, log)
    }

    #[test]
    fn remove_by_application_stops_only_its_own_containers() {
        let (_directory, stub, log) = stub_ps_rm_bin(
            "abc123 velink-editor-9 velink.application=editor\n\
             def456 velink-browser-2 velink.application=browser\n",
        );
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        let removed = runtime.remove_by_application("editor").unwrap();
        assert_eq!(removed, vec!["velink-editor-9".to_owned()]);
        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(recorded.contains("velink-editor-9"), "{recorded}");
        assert!(!recorded.contains("velink-browser-2"), "{recorded}");
    }

    #[test]
    fn remove_by_application_is_a_no_op_when_nothing_runs() {
        let (_directory, stub, log) = stub_ps_rm_bin("");
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        assert!(runtime.remove_by_application("editor").unwrap().is_empty());
        assert!(!log.exists());
    }

    #[test]
    fn suspend_and_resume_freeze_only_their_own_containers() {
        let (_directory, stub, log) = stub_ps_rm_bin(
            "abc123 velink-editor-9 velink.application=editor\n\
             def456 velink-browser-2 velink.application=browser\n",
        );
        let runtime = ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        let suspended = runtime.suspend_by_application("editor").unwrap();
        assert_eq!(suspended, vec!["velink-editor-9".to_owned()]);
        let resumed = runtime.resume_by_application("editor").unwrap();
        assert_eq!(resumed, vec!["velink-editor-9".to_owned()]);
        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(recorded.contains("pause\nvelink-editor-9"), "{recorded}");
        assert!(recorded.contains("unpause\nvelink-editor-9"), "{recorded}");
        assert!(!recorded.contains("velink-browser-2"), "{recorded}");
    }

    /// Real container pause/unpause against the local CLI. Ignored by default
    /// because it needs a daemon and a pinned image; run with
    /// `VELINK_TEST_CONTAINER=docker cargo test -p velink-runtime -- --ignored`.
    #[test]
    #[ignore = "requires a running container CLI and a pinned local image"]
    fn container_cli_pauses_and_resumes_a_running_container() {
        let binary = std::env::var("VELINK_TEST_CONTAINER").unwrap_or_else(|_| "docker".to_owned());
        let config = ContainerConfig::new(binary.clone());
        if !cli_available(&config) {
            eprintln!("skipping: {binary} is not available");
            return;
        }
        let image = std::env::var("VELINK_TEST_IMAGE").unwrap_or_else(|_| {
            "alpine@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                .to_owned()
        });
        let spec = LaunchSpec::oci(
            "e2e-pause",
            image,
            vec!["/bin/sh".into(), "-c".into(), "exec sleep 60".into()],
        )
        .with_network(NetworkPolicy::None);

        let mut runtime = ContainerRuntime::new(config);
        let process = runtime.create(&spec).expect("create container");
        let name = runtime.name_of(process).expect("container name");
        // `docker run` is in the foreground, so the container appears a moment
        // after spawn.
        for _ in 0..100 {
            let inspect = Command::new(&runtime.config.binary)
                .args(["inspect", "--format", "{{.State.Status}}", &name])
                .output()
                .expect("inspect");
            if inspect.status.success() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        runtime.suspend(process).expect("pause container");
        let status = Command::new(&runtime.config.binary)
            .args(["inspect", "--format", "{{.State.Status}}", &name])
            .output()
            .expect("inspect");
        assert_eq!(
            String::from_utf8_lossy(&status.stdout).trim(),
            "paused",
            "the container should be frozen"
        );

        runtime.resume(process).expect("unpause container");
        let status = Command::new(&runtime.config.binary)
            .args(["inspect", "--format", "{{.State.Status}}", &name])
            .output()
            .expect("inspect");
        assert_eq!(
            String::from_utf8_lossy(&status.stdout).trim(),
            "running",
            "the container should run again"
        );

        // Stopping a paused container must still clean it up.
        runtime.suspend(process).expect("pause container");
        runtime.stop(process).expect("stop paused container");
        let left = Command::new(&runtime.config.binary)
            .args([
                "ps",
                "-a",
                "--filter",
                &format!("name={name}"),
                "--format",
                "{{.Names}}",
            ])
            .output()
            .expect("ps");
        assert!(
            String::from_utf8_lossy(&left.stdout).trim().is_empty(),
            "the paused container should be gone"
        );
    }

    /// Real container run against the local CLI. Ignored by default because it
    /// needs a daemon and a pinned image; run with
    /// `VELINK_TEST_CONTAINER=docker cargo test -p velink-runtime -- --ignored`.
    #[test]
    #[ignore = "requires a running container CLI and a pinned local image"]
    fn container_cli_runs_a_pinned_image_with_velink_mounts() {
        let binary = std::env::var("VELINK_TEST_CONTAINER").unwrap_or_else(|_| "docker".to_owned());
        let config = ContainerConfig::new(binary.clone());
        if !cli_available(&config) {
            eprintln!("skipping: {binary} is not available");
            return;
        }
        let image = std::env::var("VELINK_TEST_IMAGE").unwrap_or_else(|_| {
            "alpine@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                .to_owned()
        });
        let workspace = tempfile::tempdir().unwrap();
        let socket_dir = tempfile::tempdir().unwrap();
        let socket = socket_dir.path().join("wayland-0");
        std::fs::write(&socket, b"placeholder").unwrap();

        let script = "printf '%s|%s' \"$WAYLAND_DISPLAY\" \"$XDG_RUNTIME_DIR\" \
                      > /workspace/env; \
                      test -f /run/velink/wayland-0 && echo ok > /workspace/mounted; \
                      exec sleep 30";
        let spec = LaunchSpec::oci(
            "e2e-container",
            image,
            vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()],
        )
        .with_mount(MountSpec::new(workspace.path(), "/workspace"))
        .with_mount(MountSpec::new(&socket, "/run/velink/wayland-0"))
        .with_env("WAYLAND_DISPLAY", "wayland-0")
        .with_env("XDG_RUNTIME_DIR", "/run/velink")
        .with_network(NetworkPolicy::None);

        let mut runtime = ContainerRuntime::new(config);
        let process = runtime.create(&spec).expect("create container");

        let env_path = workspace.path().join("env");
        let mut waited = 0;
        while !env_path.exists() && waited < 300 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            waited += 1;
        }
        let contents = std::fs::read_to_string(&env_path).expect("container wrote env file");
        assert_eq!(contents, "wayland-0|/run/velink");
        assert!(
            workspace.path().join("mounted").exists(),
            "wayland socket was not mounted"
        );

        let mut listed = Vec::new();
        for _ in 0..100 {
            listed = runtime.list().expect("list");
            if listed
                .iter()
                .any(|container| container.application == "e2e-container")
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            listed
                .iter()
                .any(|container| container.application == "e2e-container"),
            "{listed:?}"
        );

        runtime.stop(process).expect("stop container");
        for container in listed {
            let _ = Command::new(&runtime.config.binary)
                .args(["rm", "-f", &container.name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}
