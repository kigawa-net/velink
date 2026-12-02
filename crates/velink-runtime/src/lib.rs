//! Runtime provider boundary.
//!
//! The UI is not allowed to know how an application is executed. Every
//! execution backend (host process, rootless container, remote environment)
//! implements [`RuntimeProvider`]. This crate ships the local-native adapter,
//! which preserves the behaviour that existed before the boundary was
//! introduced: a host browser process launched against the virtual Wayland
//! display.
//!
//! Container and remote providers are added in later phases. They must report
//! unsupported operations explicitly instead of silently degrading.

use std::fmt;

use velink_core::{BrowserKind, BrowserLaunch, BrowserProcess, launch_local_browser_with};

/// Where an application is executed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeKind {
    LocalNative,
    LocalContainer,
    Remote,
}

/// What a provider can actually do.
///
/// Capabilities are reported per provider so the shell can hide or disable
/// operations instead of assuming that every runtime supports them.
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
}

/// A request to start one application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchSpec {
    pub browser: BrowserKind,
    pub url: String,
    /// Extra environment variables for the backend.
    pub env: Vec<(String, String)>,
    /// Extra command-line arguments for the backend.
    pub args: Vec<String>,
}

impl LaunchSpec {
    pub fn new(browser: BrowserKind, url: impl Into<String>) -> Self {
        Self {
            browser,
            url: url.into(),
            env: Vec::new(),
            args: Vec::new(),
        }
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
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
///
/// The methods mirror the session operations that the UI exposes. Operations
/// that a backend cannot support must return [`RuntimeError::Unsupported`].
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
}

/// Host-process backend used by the current MVP.
///
/// This adapter intentionally does not claim isolation or reproducibility.
/// It exists so that the shell/compositor can move to a container backend
/// without changing their call sites.
#[derive(Default)]
pub struct LocalNativeRuntime {
    children: Vec<BrowserProcess>,
}

impl LocalNativeRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of handles currently owned by the provider.
    ///
    /// Exited processes remain counted until [`RuntimeProvider::reap`] runs.
    pub fn running(&self) -> usize {
        self.children.len()
    }

    fn launch_request(spec: &LaunchSpec) -> Result<BrowserLaunch, RuntimeError> {
        let request = BrowserLaunch {
            kind: spec.browser,
            url: spec.url.clone(),
        };
        request
            .validate()
            .map_err(|error| RuntimeError::InvalidRequest(format!("{error:?}")))?;
        Ok(request)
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
        let request = Self::launch_request(spec)?;
        let envs: Vec<(&str, &str)> = spec
            .env
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let args: Vec<&str> = spec.args.iter().map(String::as_str).collect();
        let process = launch_local_browser_with(&request, &envs, &args)
            .map_err(|error| RuntimeError::Backend(error.to_string()))?;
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
                // Keep the handle so the caller can retry or reap it.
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

    #[test]
    fn invalid_urls_are_rejected_before_spawning() {
        let mut runtime = LocalNativeRuntime::new();
        let spec = LaunchSpec::new(BrowserKind::Firefox, "velink://internal");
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

    #[test]
    fn launch_spec_builder_preserves_backend_options() {
        let spec = LaunchSpec::new(BrowserKind::Chromium, "https://example.com")
            .with_env("WAYLAND_DISPLAY", "wayland-1")
            .with_arg("--no-first-run");
        assert_eq!(spec.browser, BrowserKind::Chromium);
        assert_eq!(spec.url, "https://example.com");
        assert_eq!(
            spec.env,
            vec![("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned())]
        );
        assert_eq!(spec.args, vec!["--no-first-run".to_owned()]);
    }

    #[test]
    fn stop_all_is_idempotent() {
        let mut runtime = LocalNativeRuntime::new();
        runtime.stop_all();
        runtime.stop_all();
        assert_eq!(runtime.running(), 0);
    }
}
