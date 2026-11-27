//! Starts the local compositor daemon and keeps its IPC connection alive.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::Client;

use crate::settings::Settings;

pub struct BrowserSession {
    child: Child,
    client: Client,
    socket: PathBuf,
    private_runtime: Option<PathBuf>,
}

impl BrowserSession {
    pub fn start(settings: &Settings) -> Result<Self, String> {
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
                        child,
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
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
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
