//! Runtime provider boundary.
//!
//! The UI is not allowed to know how an application is executed. Every
//! execution backend (host process, rootless container, remote environment)
//! implements [`RuntimeProvider`]. The crate ships two local adapters:
//! [`LocalNativeRuntime`] for trusted host processes and [`ContainerRuntime`]
//! for rootless OCI containers.
//!
//! Later phases add a remote provider. Operations that a backend cannot
//! support must return [`RuntimeError::Unsupported`] instead of degrading
//! silently.

pub mod container;
pub mod remote;
pub mod terminal;

use std::fmt;
use std::path::PathBuf;

use velink_core::{BrowserKind, BrowserLaunch, BrowserProcess, launch_local_browser_with};

pub use container::{ContainerConfig, ContainerRuntime};
pub use remote::{ExkesClient, RemoteConfig, RuntimeRequest};
pub use terminal::{AgentFrame, TerminalConnection, TerminalError, TerminalEvent, TerminalSession};

/// Where an application is executed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeKind {
    LocalNative,
    LocalContainer,
    Remote,
}

/// What a provider can actually do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeCapabilities {
    /// The application is isolated from the host (namespace / container).
    pub isolation: bool,
    /// The root filesystem is immutable.
    pub read_only_root: bool,
    /// A persistent workspace volume is available.
    pub persistent_storage: bool,
    /// Environment snapshots can be created.
    pub snapshot: bool,
    /// A display connection can be detached without stopping the app.
    pub detach: bool,
}

impl RuntimeCapabilities {
    /// The trusted host-process runtime. It is not a sandbox.
    pub const LOCAL_NATIVE: Self = Self {
        isolation: false,
        read_only_root: false,
        persistent_storage: false,
        snapshot: false,
        detach: false,
    };

    pub const LOCAL_CONTAINER: Self = Self {
        isolation: true,
        read_only_root: true,
        persistent_storage: true,
        snapshot: false,
        detach: false,
    };
}

/// A mount that the backend must expose to the application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountSpec {
    pub host: PathBuf,
    pub container: PathBuf,
    pub read_only: bool,
}

impl MountSpec {
    pub fn new(host: impl Into<PathBuf>, container: impl Into<PathBuf>) -> Self {
        Self {
            host: host.into(),
            container: container.into(),
            read_only: false,
        }
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkPolicy {
    None,
    /// Default bridge network. Containerized desktop apps run here and
    /// publish their VNC port on `127.0.0.1` only, so the viewer reaches it
    /// without exposing the service to the LAN (and `-p` works on Docker
    /// Desktop, where `--network=host` discards published ports).
    Bridge,
    Host,
}

/// What the backend should start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchTarget {
    Browser {
        kind: BrowserKind,
        url: String,
    },
    Oci {
        image: String,
        command: Vec<String>,
    },
    /// A trusted host GUI command, run on the compositor's virtual display.
    Command {
        program: String,
        args: Vec<String>,
    },
}

/// A request to start one application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchSpec {
    pub application: String,
    pub target: LaunchTarget,
    /// Extra environment variables for the backend.
    pub env: Vec<(String, String)>,
    /// Extra command-line arguments (browser backend only).
    pub args: Vec<String>,
    pub mounts: Vec<MountSpec>,
    pub read_only_root: bool,
    pub network: NetworkPolicy,
    /// Host ports to publish as `127.0.0.1:<host>:<container>`. Containerized
    /// desktop apps publish their VNC port so the viewer can reach it.
    pub publish: Vec<(u16, u16)>,
}

impl LaunchSpec {
    pub fn browser(kind: BrowserKind, url: impl Into<String>) -> Self {
        Self {
            application: "browser".to_owned(),
            target: LaunchTarget::Browser {
                kind,
                url: url.into(),
            },
            env: Vec::new(),
            args: Vec::new(),
            mounts: Vec::new(),
            read_only_root: false,
            network: NetworkPolicy::None,
            publish: Vec::new(),
        }
    }

    pub fn oci(
        application: impl Into<String>,
        image: impl Into<String>,
        command: Vec<String>,
    ) -> Self {
        Self {
            application: application.into(),
            target: LaunchTarget::Oci {
                image: image.into(),
                command,
            },
            env: Vec::new(),
            args: Vec::new(),
            mounts: Vec::new(),
            read_only_root: true,
            network: NetworkPolicy::None,
            publish: Vec::new(),
        }
    }

    /// A host command (not isolated). The compositor points it at its
    /// virtual Wayland display through the environment.
    pub fn command(
        application: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
    ) -> Self {
        Self {
            application: application.into(),
            target: LaunchTarget::Command {
                program: program.into(),
                args,
            },
            env: Vec::new(),
            args: Vec::new(),
            mounts: Vec::new(),
            read_only_root: false,
            network: NetworkPolicy::None,
            publish: Vec::new(),
        }
    }

    /// Set an environment variable, replacing any earlier entry for the
    /// same key so display wiring applied last always wins.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        let value = value.into();
        if let Some(slot) = self.env.iter_mut().find(|(existing, _)| *existing == key) {
            slot.1 = value;
        } else {
            self.env.push((key, value));
        }
        self
    }

    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn with_mount(mut self, mount: MountSpec) -> Self {
        self.mounts.push(mount);
        self
    }

    pub fn with_read_only_root(mut self, read_only: bool) -> Self {
        self.read_only_root = read_only;
        self
    }

    pub fn with_network(mut self, network: NetworkPolicy) -> Self {
        self.network = network;
        self
    }

    /// Publish a container port on `127.0.0.1` (loopback only, never the LAN).
    pub fn with_published_port(mut self, host: u16, container: u16) -> Self {
        self.publish.push((host, container));
        self
    }

    /// Build an OCI launch from a resolved application manifest (NA-16).
    ///
    /// The manifest is the single source of container permissions: network
    /// policy, read-only root and mounts come from the declaration, and
    /// device access (microphone/camera/host filesystem) must be `deny`.
    /// Anything else is rejected instead of silently ignored, so a manifest
    /// asking for devices fails closed with a clear error. Level 2
    /// verification agrees: non-deny devices fail the reproducibility gate.
    pub fn from_resolved(resolved: &velink_env::ResolvedApp) -> Result<Self, RuntimeError> {
        for (field, value) in [
            ("microphone", resolved.microphone.as_str()),
            ("camera", resolved.camera.as_str()),
            ("host filesystem", resolved.host_filesystem.as_str()),
        ] {
            if value != "deny" {
                return Err(RuntimeError::InvalidRequest(format!(
                    "{}: {field} access is not denied ({value}); refusing to launch",
                    resolved.name
                )));
            }
        }
        let image = resolved.image.clone().ok_or_else(|| {
            RuntimeError::InvalidRequest(format!(
                "{}: image is not pinned; set spec.image.digest and run velink lock",
                resolved.name
            ))
        })?;
        let mut spec = LaunchSpec::oci(&resolved.name, image, resolved.command.clone())
            .with_read_only_root(resolved.read_only_root)
            .with_network(match resolved.network.as_str() {
                "restricted" => NetworkPolicy::None,
                "bridge" => NetworkPolicy::Bridge,
                _ => NetworkPolicy::Host,
            });
        for mount in &resolved.mounts {
            spec = spec.with_mount(MountSpec::new(&mount.host, &mount.container));
        }
        Ok(spec)
    }
}

/// Opaque handle to a started application process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeProcess {
    pub id: u32,
}

/// A process that the provider observed exiting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeExit {
    pub process: RuntimeProcess,
    pub success: bool,
}

#[derive(Debug)]
pub enum RuntimeError {
    /// The request itself is invalid (for example an unsupported URL).
    InvalidRequest(String),
    /// The provider does not implement this operation.
    Unsupported(&'static str),
    /// The process handle is unknown, or already reaped.
    UnknownProcess(RuntimeProcess),
    /// The backend failed to start or stop the application.
    Backend(String),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(message) => write!(f, "invalid launch request: {message}"),
            Self::Unsupported(operation) => {
                write!(f, "runtime does not support {operation}")
            }
            Self::UnknownProcess(process) => {
                write!(f, "unknown runtime process {}", process.id)
            }
            Self::Backend(message) => write!(f, "runtime backend failed: {message}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

/// Common interface for every execution backend.
pub trait RuntimeProvider: Send {
    fn kind(&self) -> RuntimeKind;

    fn capabilities(&self) -> RuntimeCapabilities;

    /// Start an application and return a handle that can be stopped later.
    fn create(&mut self, spec: &LaunchSpec) -> Result<RuntimeProcess, RuntimeError>;

    /// Stop a specific application.
    fn stop(&mut self, process: RuntimeProcess) -> Result<(), RuntimeError>;

    /// Collect exited processes and release their handles.
    fn reap(&mut self) -> Vec<RuntimeExit>;

    /// Stop every application owned by this provider.
    fn stop_all(&mut self);

    /// Temporarily freeze the application (SS-04). Providers that cannot
    /// suspend report `Unsupported` instead of silently ignoring it.
    fn suspend(&mut self, _process: RuntimeProcess) -> Result<(), RuntimeError> {
        Err(RuntimeError::Unsupported("suspend"))
    }

    /// Resume a suspended application (SS-05).
    fn resume(&mut self, _process: RuntimeProcess) -> Result<(), RuntimeError> {
        Err(RuntimeError::Unsupported("resume"))
    }
}

/// Host-process backend used by the current MVP.
///
/// This adapter intentionally does not claim isolation or reproducibility.
/// It launches trusted browsers and, for the compositor, trusted host GUI
/// commands.
#[derive(Default)]
pub struct LocalNativeRuntime {
    children: Vec<NativeProcess>,
}

enum NativeProcess {
    Browser(BrowserProcess),
    Command(std::process::Child),
}

impl NativeProcess {
    fn id(&self) -> u32 {
        match self {
            Self::Browser(process) => process.id(),
            Self::Command(process) => process.id(),
        }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self {
            Self::Browser(process) => process.try_wait(),
            Self::Command(process) => process.try_wait(),
        }
    }

    fn terminate(&mut self) -> std::io::Result<()> {
        match self {
            Self::Browser(process) => process.terminate(),
            Self::Command(process) => process.kill(),
        }
    }
}

impl LocalNativeRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of handles currently owned by the provider.
    pub fn running(&self) -> usize {
        self.children.len()
    }

    /// Look up a handle so a stale ID cannot signal an unrelated process.
    #[cfg(unix)]
    fn index(&self, process: RuntimeProcess) -> Result<(), RuntimeError> {
        self.children
            .iter()
            .any(|child| child.id() == process.id)
            .then_some(())
            .ok_or(RuntimeError::UnknownProcess(process))
    }
    fn launch_request(target: &LaunchTarget) -> Result<BrowserLaunch, RuntimeError> {
        let LaunchTarget::Browser { kind, url } = target else {
            return Err(RuntimeError::Unsupported(
                "non-browser launches through this path",
            ));
        };
        let request = BrowserLaunch {
            kind: *kind,
            url: url.clone(),
        };
        request
            .validate()
            .map_err(|error| RuntimeError::InvalidRequest(format!("{error:?}")))?;
        Ok(request)
    }

    fn launch_command(spec: &LaunchSpec) -> Result<NativeProcess, RuntimeError> {
        let LaunchTarget::Command { program, args } = &spec.target else {
            return Err(RuntimeError::Unsupported("non-command launches"));
        };
        if program.trim().is_empty() {
            return Err(RuntimeError::InvalidRequest(
                "program must not be empty".to_owned(),
            ));
        }
        let mut command = std::process::Command::new(program);
        command.args(args);
        command.args(&spec.args);
        for (key, value) in &spec.env {
            command.env(key, value);
        }
        let stderr = if std::env::var_os("VELINK_HOST_LOG").is_some() {
            std::process::Stdio::inherit()
        } else {
            std::process::Stdio::null()
        };
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(stderr);
        let child = command.spawn().map_err(|error| {
            RuntimeError::Backend(format!("could not start {program}: {error}"))
        })?;
        Ok(NativeProcess::Command(child))
    }
}

impl RuntimeProvider for LocalNativeRuntime {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::LocalNative
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::LOCAL_NATIVE
    }

    fn create(&mut self, spec: &LaunchSpec) -> Result<RuntimeProcess, RuntimeError> {
        let process = match &spec.target {
            LaunchTarget::Browser { .. } => {
                let request = Self::launch_request(&spec.target)?;
                let envs: Vec<(&str, &str)> = spec
                    .env
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();
                let args: Vec<&str> = spec.args.iter().map(String::as_str).collect();
                let process = launch_local_browser_with(&request, &envs, &args)
                    .map_err(|error| RuntimeError::Backend(error.to_string()))?;
                NativeProcess::Browser(process)
            }
            LaunchTarget::Command { .. } => Self::launch_command(spec)?,
            LaunchTarget::Oci { .. } => {
                return Err(RuntimeError::Unsupported("OCI container launches"));
            }
        };
        let id = process.id();
        self.children.push(process);
        Ok(RuntimeProcess { id })
    }

    fn stop(&mut self, process: RuntimeProcess) -> Result<(), RuntimeError> {
        let index = self
            .children
            .iter()
            .position(|child| child.id() == process.id)
            .ok_or(RuntimeError::UnknownProcess(process))?;
        let mut child = self.children.remove(index);
        match child.terminate() {
            Ok(()) => Ok(()),
            Err(error) => {
                self.children.push(child);
                Err(RuntimeError::Backend(error.to_string()))
            }
        }
    }

    fn reap(&mut self) -> Vec<RuntimeExit> {
        let mut exits = Vec::new();
        let mut index = 0;
        while index < self.children.len() {
            match self.children[index].try_wait() {
                Ok(Some(status)) => {
                    let child = self.children.remove(index);
                    exits.push(RuntimeExit {
                        process: RuntimeProcess { id: child.id() },
                        success: status.success(),
                    });
                }
                Ok(None) | Err(_) => index += 1,
            }
        }
        exits
    }

    fn stop_all(&mut self) {
        for mut child in self.children.drain(..) {
            let _ = child.terminate();
        }
    }

    #[cfg(unix)]
    fn suspend(&mut self, process: RuntimeProcess) -> Result<(), RuntimeError> {
        self.index(process)?;
        suspend_pid(process.id)
    }

    #[cfg(unix)]
    fn resume(&mut self, process: RuntimeProcess) -> Result<(), RuntimeError> {
        self.index(process)?;
        resume_pid(process.id)
    }
}

/// Deliver `sig` to `pid`. A vanished process is an error rather than a
/// no-op: the caller should learn that the handle is stale.
#[cfg(unix)]
fn signal(pid: u32, sig: libc::c_int) -> Result<(), RuntimeError> {
    // SAFETY: `kill` with a signal number is always safe to call; a negative
    // result only reports an error for this pid.
    if unsafe { libc::kill(pid as libc::pid_t, sig) } == 0 {
        Ok(())
    } else {
        Err(RuntimeError::Backend(format!(
            "could not signal {pid}: {}",
            std::io::Error::last_os_error()
        )))
    }
}

/// Every live descendant of `root`, discovered by walking `/proc`.
///
/// `SIGSTOP` only reaches one process, and a browser or a shell forks
/// children that would keep running. The process group cannot be used
/// because spawned children share the compositor's group.
#[cfg(unix)]
fn descendants(root: u32) -> Vec<u32> {
    let mut parents: Vec<(u32, u32)> = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(text) = name.to_str() else { continue };
        let Ok(pid) = text.parse::<u32>() else {
            continue;
        };
        if let Some(ppid) = parent_of(pid) {
            parents.push((pid, ppid));
        }
    }
    let mut found = Vec::new();
    let mut frontier = vec![root];
    while let Some(current) = frontier.pop() {
        for (pid, ppid) in &parents {
            if *ppid == current && !found.contains(pid) {
                found.push(*pid);
                frontier.push(*pid);
            }
        }
    }
    found
}

/// The parent of `/proc/<pid>/stat`. Fields after the parenthesised command
/// name are `state ppid ...`, and the name itself may contain spaces.
#[cfg(unix)]
fn parent_of(pid: u32) -> Option<u32> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = text.rsplit_once(')')?.1;
    after.split_whitespace().nth(1)?.parse().ok()
}

/// Freeze `root` and everything it spawned (SS-04).
///
/// `SIGSTOP` only reaches one process, and a browser or a shell forks
/// children that would keep running. The process group cannot be used
/// because spawned children share the caller's group.
///
/// The root stops first so it cannot fork anything new while the tree is
/// walked; a second pass picks up children a surviving descendant started.
#[cfg(unix)]
pub fn suspend_pid(root: u32) -> Result<(), RuntimeError> {
    signal(root, libc::SIGSTOP)?;
    let mut stopped = vec![root];
    loop {
        let mut added = false;
        for pid in descendants(root) {
            if stopped.contains(&pid) {
                continue;
            }
            // SAFETY: a child may have exited between the walk and the
            // signal; failing to signal it is not worth reporting.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGSTOP);
            }
            stopped.push(pid);
            added = true;
        }
        if !added {
            return Ok(());
        }
    }
}

/// Thaw the tree frozen by [`suspend_pid`] (SS-05).
#[cfg(unix)]
pub fn resume_pid(root: u32) -> Result<(), RuntimeError> {
    // Collect while the root is still stopped, so nothing forks away.
    let tree = descendants(root);
    signal(root, libc::SIGCONT)?;
    for pid in tree {
        // SAFETY: a descendant may have exited meanwhile; nothing to do.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGCONT);
        }
    }
    Ok(())
}

/// Windows has no signal-based freeze; callers must degrade gracefully.
#[cfg(not(unix))]
pub fn suspend_pid(_root: u32) -> Result<(), RuntimeError> {
    Err(RuntimeError::Unsupported("suspend"))
}

/// Windows counterpart of [`resume_pid`].
#[cfg(not(unix))]
pub fn resume_pid(_root: u32) -> Result<(), RuntimeError> {
    Err(RuntimeError::Unsupported("resume"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_native_does_not_claim_isolation() {
        let runtime = LocalNativeRuntime::new();
        let capabilities = runtime.capabilities();
        assert_eq!(runtime.kind(), RuntimeKind::LocalNative);
        assert!(!capabilities.isolation);
        assert!(!capabilities.read_only_root);
        assert!(!capabilities.persistent_storage);
        assert!(!capabilities.snapshot);
        assert!(!capabilities.detach);
    }

    fn resolved_app(
        network: &str,
        microphone: &str,
        camera: &str,
        host_filesystem: &str,
    ) -> velink_env::ResolvedApp {
        velink_env::ResolvedApp {
            name: "editor".to_owned(),
            runtime: velink_env::RuntimePlacement::LocalContainer,
            image: Some(
                "example.com/editor@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                    .to_owned(),
            ),
            command: vec!["/bin/editor".to_owned()],
            browser: None,
            url: String::new(),
            gui: None,
            remote: None,
            display: velink_env::DisplaySpec::default(),
            mounts: vec![velink_env::MountPlan {
                host: std::path::PathBuf::from("/tmp/work"),
                container: "/workspace".to_owned(),
            }],
            read_only_root: true,
            network: network.to_owned(),
            clipboard: "ask".to_owned(),
            microphone: microphone.to_owned(),
            camera: camera.to_owned(),
            host_filesystem: host_filesystem.to_owned(),
        }
    }

    #[test]
    fn from_resolved_carries_the_manifest_container_policy() {
        let spec =
            LaunchSpec::from_resolved(&resolved_app("restricted", "deny", "deny", "deny")).unwrap();
        assert_eq!(spec.application, "editor");
        assert_eq!(spec.network, NetworkPolicy::None);
        assert!(spec.read_only_root);
        assert!(spec.mounts.iter().any(|mount| {
            mount.host == std::path::Path::new("/tmp/work")
                && mount.container == std::path::Path::new("/workspace")
        }));
        assert!(matches!(spec.target, LaunchTarget::Oci { .. }));
    }

    #[test]
    fn from_resolved_maps_bridge_networks() {
        let spec =
            LaunchSpec::from_resolved(&resolved_app("bridge", "deny", "deny", "deny")).unwrap();
        assert_eq!(spec.network, NetworkPolicy::Bridge);
    }

    #[test]
    fn from_resolved_rejects_device_access_instead_of_ignoring_it() {
        for (microphone, camera, host_filesystem) in [
            ("allow", "deny", "deny"),
            ("deny", "allow", "deny"),
            ("deny", "deny", "allow"),
        ] {
            let error = LaunchSpec::from_resolved(&resolved_app(
                "restricted",
                microphone,
                camera,
                host_filesystem,
            ))
            .unwrap_err();
            let message = error.to_string();
            assert!(
                message.contains("editor") && message.contains("is not denied"),
                "{message}"
            );
        }
    }

    #[test]
    fn from_resolved_rejects_unpinned_images() {
        let mut resolved = resolved_app("restricted", "deny", "deny", "deny");
        resolved.image = None;
        assert!(matches!(
            LaunchSpec::from_resolved(&resolved),
            Err(RuntimeError::InvalidRequest(_))
        ));
    }

    #[test]
    fn local_native_rejects_oci_targets() {
        let mut runtime = LocalNativeRuntime::new();
        let spec = LaunchSpec::oci("editor", "alpine@sha256:abc", Vec::new());
        assert!(matches!(
            runtime.create(&spec),
            Err(RuntimeError::Unsupported(_))
        ));
    }

    #[test]
    fn invalid_urls_are_rejected_before_spawning() {
        let mut runtime = LocalNativeRuntime::new();
        let spec = LaunchSpec::browser(BrowserKind::Firefox, "velink://internal");
        assert!(matches!(
            runtime.create(&spec),
            Err(RuntimeError::InvalidRequest(_))
        ));
        assert_eq!(runtime.running(), 0);
    }

    #[test]
    fn unknown_processes_are_reported() {
        let mut runtime = LocalNativeRuntime::new();
        let result = runtime.stop(RuntimeProcess { id: 4242 });
        assert!(matches!(result, Err(RuntimeError::UnknownProcess(_))));
    }

    /// The state column of `/proc/<pid>/stat` (`T` means stopped). `None`
    /// when the process is already gone.
    #[cfg(unix)]
    fn state(pid: u32) -> Option<char> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name is parenthesised and may contain spaces.
        text.rsplit_once(')')?.1.trim().chars().next()
    }

    #[cfg(unix)]
    fn wait_for_state(pid: u32, wanted: char) {
        let mut last = None;
        for _ in 0..500 {
            match state(pid) {
                Some(found) if found == wanted => return,
                other => last = other,
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("pid {pid} never reached state {wanted}, last seen {last:?}");
    }

    #[cfg(unix)]
    #[test]
    fn suspend_freezes_a_process_and_resume_thaws_it() {
        let mut runtime = LocalNativeRuntime::new();
        let process = runtime
            .create(&LaunchSpec::command("sleeper", "sleep", vec!["30".into()]))
            .unwrap();

        runtime.suspend(process).unwrap();
        wait_for_state(process.id, 'T');

        runtime.resume(process).unwrap();
        wait_for_state(process.id, 'S');

        runtime.stop(process).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn suspend_reaches_children_the_root_spawned() {
        let mut runtime = LocalNativeRuntime::new();
        // The shell forks `sleep` and waits, so the tree is two deep.
        let process = runtime
            .create(&LaunchSpec::command(
                "sleeper",
                "sh",
                vec!["-c".into(), "sleep 30 & wait".into()],
            ))
            .unwrap();
        let child = {
            let mut found = None;
            for _ in 0..200 {
                found = descendants(process.id).first().copied();
                if found.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            found.expect("the shell spawned a child")
        };

        runtime.suspend(process).unwrap();
        wait_for_state(process.id, 'T');
        wait_for_state(child, 'T');

        runtime.resume(process).unwrap();
        wait_for_state(process.id, 'S');
        wait_for_state(child, 'S');

        runtime.stop(process).unwrap();
        // The grandchild is not owned by the handle, so stop it by hand.
        unsafe {
            libc::kill(child as libc::pid_t, libc::SIGKILL);
        }
    }

    #[test]
    fn suspending_a_stale_handle_is_reported() {
        let mut runtime = LocalNativeRuntime::new();
        assert!(matches!(
            runtime.suspend(RuntimeProcess { id: 4242 }),
            Err(RuntimeError::UnknownProcess(_))
        ));
        assert!(matches!(
            runtime.resume(RuntimeProcess { id: 4242 }),
            Err(RuntimeError::UnknownProcess(_))
        ));
    }

    #[test]
    fn launch_spec_builder_preserves_backend_options() {
        let spec = LaunchSpec::browser(BrowserKind::Chromium, "https://example.com")
            .with_env("WAYLAND_DISPLAY", "wayland-1")
            .with_arg("--no-first-run")
            .with_mount(MountSpec::new("/tmp/a", "/a"));
        assert_eq!(
            spec.env,
            vec![("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned())]
        );
        assert_eq!(spec.args, vec!["--no-first-run".to_owned()]);
        assert_eq!(spec.mounts.len(), 1);
    }

    #[test]
    fn launch_spec_env_replaces_duplicate_keys() {
        let spec = LaunchSpec::command("test", "/bin/true", Vec::new())
            .with_env("WAYLAND_DISPLAY", "evil")
            .with_env("LOG_LEVEL", "debug")
            .with_env("WAYLAND_DISPLAY", "wayland-1");
        assert_eq!(
            spec.env,
            vec![
                ("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned()),
                ("LOG_LEVEL".to_owned(), "debug".to_owned()),
            ]
        );
    }

    #[test]
    fn stop_all_is_idempotent() {
        let mut runtime = LocalNativeRuntime::new();
        runtime.stop_all();
        runtime.stop_all();
        assert_eq!(runtime.running(), 0);
    }

    #[test]
    fn host_commands_are_launched_and_reaped() {
        let mut runtime = LocalNativeRuntime::new();
        let spec = LaunchSpec::command("test", "/bin/true", Vec::new());
        let process = runtime.create(&spec).unwrap();
        assert_eq!(runtime.running(), 1);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let exits = runtime.reap();
            if !exits.is_empty() {
                assert_eq!(exits[0].process, process);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "process did not exit");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(runtime.running(), 0);
    }

    #[test]
    fn empty_host_command_is_rejected() {
        let mut runtime = LocalNativeRuntime::new();
        let spec = LaunchSpec::command("test", "  ", Vec::new());
        assert!(matches!(
            runtime.create(&spec),
            Err(RuntimeError::InvalidRequest(_))
        ));
        assert_eq!(runtime.running(), 0);
    }
}
