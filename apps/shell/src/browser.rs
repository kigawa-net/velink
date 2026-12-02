//! Starts the local compositor daemon and keeps its IPC connection alive.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::Client;

use crate::settings::Settings;

pub struct BrowserSession {
    /// The compositor child process, when this session started it.
    /// Attached sessions borrow someone else's compositor and must
    /// neither kill it nor remove its socket on drop.
    child: Option<Child>,
    client: Client,
    socket: PathBuf,
    private_runtime: Option<PathBuf>,
}

impl BrowserSession {
    pub fn start(settings: &Settings) -> Result<Self, String> {
        // A persistent compositor outlives any single shell: attach to it
        // instead of spawning a private one. This is how a restarted shell
        // rejoins live windows (SS-02) without a remote backend.
        if let Some(path) = std::env::var_os("VELINK_COMPOSITOR_SOCKET") {
            return Self::attach(PathBuf::from(path));
        }
        Self::spawn_owned(settings)
    }

    /// Connect to an already running compositor without taking ownership.
    /// Used by `start` and by tests; dropping the session leaves the
    /// compositor and its windows alone.
    pub fn attach(socket: PathBuf) -> Result<Self, String> {
        match Client::connect(&socket) {
            Ok(client) => Ok(Self {
                child: None,
                client,
                socket,
                private_runtime: None,
            }),
            Err(error) => Err(format!("cannot attach to {}: {error}", socket.display())),
        }
    }

    fn spawn_owned(settings: &Settings) -> Result<Self, String> {
        let (runtime, private_runtime) = runtime_directory()?;
        let socket = runtime.join(format!("velink-compositor-{}.sock", std::process::id()));
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let _ = std::fs::remove_file(&socket);
        let binary = compositor_binary()?;
        let mut command = Command::new(&binary);
        command
            .arg("--socket")
            .arg(&socket)
            .env("XDG_RUNTIME_DIR", &runtime)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if let Some(path) = &settings.firefox_bin {
            command.env("VELINK_FIREFOX_BIN", path);
        }
        if let Some(path) = &settings.chromium_bin {
            command.env("VELINK_CHROMIUM_BIN", path);
        }
        let child = command
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", binary.display()))?;

        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            match Client::connect(&socket) {
                Ok(client) => {
                    return Ok(Self {
                        child: Some(child),
                        client,
                        socket,
                        private_runtime: private_runtime.then_some(runtime),
                    });
                }
                Err(error) => {
                    if Instant::now() >= deadline {
                        let mut child = child;
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = std::fs::remove_file(&socket);
                        return Err(format!("compositor did not start: {error}"));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    pub fn client(&mut self) -> &mut Client {
        &mut self.client
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        // Only the owner tears the compositor down. Attached sessions just
        // disconnect; windows keep running for the next shell to rejoin.
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&self.socket);
        }
        if let Some(runtime) = &self.private_runtime {
            let _ = std::fs::remove_dir_all(runtime);
        }
    }
}

fn runtime_directory() -> Result<(PathBuf, bool), String> {
    if let Some(directory) = std::env::var_os("XDG_RUNTIME_DIR") {
        let directory = PathBuf::from(directory);
        if directory.is_dir() {
            return Ok((directory, false));
        }
    }
    let directory = std::env::temp_dir().join(format!("velink-runtime-{}", std::process::id()));
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700));
    }
    Ok((directory, true))
}

fn compositor_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("VELINK_COMPOSITOR") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "VELINK_COMPOSITOR points to a missing file: {}",
            path.display()
        ));
    }
    let executable =
        std::env::current_exe().map_err(|error| format!("cannot locate executable: {error}"))?;
    let sibling = executable
        .parent()
        .ok_or("cannot determine the executable directory")?
        .join(if cfg!(windows) {
            "velink-compositor.exe"
        } else {
            "velink-compositor"
        });
    if sibling.is_file() {
        Ok(sibling)
    } else {
        Err(format!(
            "{} not found; run `cargo build -p wayland-compositor` or set VELINK_COMPOSITOR",
            sibling.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Locate a compositor binary next to the test executable, mirroring
    /// `compositor_binary`. Returns `None` when it was not built, in which
    /// case the caller skips the test (headless CI without the binary).
    fn test_compositor() -> Option<PathBuf> {
        let executable = std::env::current_exe().ok()?;
        let directory = executable.parent()?;
        for name in ["wayland-compositor", "velink-compositor"] {
            for directory in [directory, directory.parent()?] {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn spawn_compositor(
        binary: &std::path::Path,
        dir: &std::path::Path,
    ) -> Option<std::process::Child> {
        let mut command = std::process::Command::new(binary);
        command
            .arg("--socket")
            .arg(dir.join("test-compositor.sock"))
            .arg("--wayland-display")
            .arg("velink-attach-test")
            .env("XDG_RUNTIME_DIR", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.spawn().ok()
    }

    #[test]
    fn attach_rejoins_a_live_compositor() {
        let Some(binary) = test_compositor() else {
            eprintln!("skipping: compositor binary not built");
            return;
        };
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("test-compositor.sock");
        let mut child = spawn_compositor(&binary, directory.path()).expect("compositor starts");
        // Wait for the socket, then attach twice like two shell generations.
        let mut attached = None;
        for _ in 0..100 {
            if let Ok(session) = BrowserSession::attach(socket.clone()) {
                attached = Some(session);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let mut first = attached.expect("attach succeeds while compositor runs");
        assert!(first.client().list_windows().is_ok());
        drop(first);
        // Dropping an attached session must not kill the compositor.
        let mut second = BrowserSession::attach(socket).expect("compositor survives session drop");
        assert!(second.client().list_windows().is_ok());
        drop(second);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn attach_to_a_dead_socket_fails_cleanly() {
        let directory = tempfile::tempdir().unwrap();
        let result = BrowserSession::attach(directory.path().join("missing.sock"));
        assert!(result.is_err());
    }

    #[test]
    fn socket_override_selects_attach_mode() {
        let directory = tempfile::tempdir().unwrap();
        let key = "VELINK_COMPOSITOR_SOCKET";
        let previous = std::env::var_os(key);
        unsafe { std::env::set_var(key, directory.path().join("missing.sock")) };
        let result = BrowserSession::start(&Settings::default());
        unsafe {
            match previous {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        assert!(result.is_err());
    }
}
