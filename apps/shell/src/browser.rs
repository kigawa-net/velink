//! Starts the local compositor daemon and keeps its IPC connection alive.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::Client;

use crate::settings::Settings;

pub struct BrowserSession {
    /// The compositor child process, when this session started it.
    child: Option<Child>,
    /// Whether dropping this session must stop the compositor. Owned
    /// sessions spawned it or rejoined one left by [`Self::detach`];
    /// attached sessions borrow someone else's and must leave it alone.
    owned: bool,
    client: Client,
    socket: PathBuf,
    private_runtime: Option<PathBuf>,
}

impl BrowserSession {
    pub fn start(settings: &Settings) -> Result<Self, String> {
        // A persistent compositor outlives any single shell: attach to it
        // instead of spawning a private one. This is how a restarted shell
        // rejoins live windows (SS-02) without a remote backend.
        let socket_override = std::env::var_os("VELINK_COMPOSITOR_SOCKET").map(PathBuf::from);
        let binary_override = std::env::var_os("VELINK_COMPOSITOR").map(PathBuf::from);
        Self::start_with(settings, binary_override, socket_override)
    }

    /// [`start`] with explicit overrides, so tests do not depend on the
    /// process environment.
    fn start_with(
        settings: &Settings,
        binary_override: Option<PathBuf>,
        socket_override: Option<PathBuf>,
    ) -> Result<Self, String> {
        if let Some(socket) = socket_override {
            return Self::attach(socket);
        }
        Self::spawn_owned_with(settings, binary_override)
    }

    /// Connect to an already running compositor without taking ownership.
    /// Used by `start` and by tests; dropping the session leaves the
    /// compositor and its windows alone.
    pub fn attach(socket: PathBuf) -> Result<Self, String> {
        match Client::connect(&socket) {
            Ok(client) => Ok(Self {
                child: None,
                owned: false,
                client,
                socket,
                private_runtime: None,
            }),
            Err(error) => Err(format!("cannot attach to {}: {error}", socket.display())),
        }
    }

    /// Rejoin the compositor a previous shell left running with [`Self::detach`]
    /// (SS-03), reading the record from the default location.
    pub fn rejoin_detached() -> Option<Self> {
        Self::rejoin(&record_path())
    }

    /// Rejoin a compositor described by the record file at `path`.
    ///
    /// Unlike [`Self::attach`], the rejoined session owns the compositor
    /// again: dropping it stops the compositor and its apps. The record is
    /// kept while the compositor runs so a crashed shell can rejoin again;
    /// a record whose socket no longer answers is removed, so the next
    /// start spawns a fresh compositor instead of probing a dead socket.
    pub fn rejoin(path: &std::path::Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let record: DetachedRecord = match serde_json::from_str(&text) {
            Ok(record) => record,
            Err(_) => {
                let _ = std::fs::remove_file(path);
                return None;
            }
        };
        match Client::connect(std::path::Path::new(&record.socket)) {
            Ok(client) => Some(Self {
                child: None,
                owned: true,
                client,
                socket: PathBuf::from(record.socket),
                private_runtime: record.runtime.map(PathBuf::from),
            }),
            Err(_) => {
                let _ = std::fs::remove_file(path);
                None
            }
        }
    }

    /// Stop owning the compositor without stopping it (SS-03): the record
    /// file written here lets the next shell rejoin the same windows.
    ///
    /// Returns the socket path for the audit log.
    pub fn detach(&mut self) -> std::io::Result<PathBuf> {
        self.detach_at(&record_path())
    }

    /// [`Self::detach`] with an explicit record file, for tests.
    fn detach_at(&mut self, path: &std::path::Path) -> std::io::Result<PathBuf> {
        let record = DetachedRecord {
            socket: self.socket.display().to_string(),
            runtime: self
                .private_runtime
                .as_ref()
                .map(|path| path.display().to_string()),
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec(&record).map_err(std::io::Error::other)?;
        std::fs::write(path, json)?;
        // The compositor (and its private runtime directory) outlives this
        // shell: Drop must not stop, kill or clean up anything.
        self.owned = false;
        Ok(self.socket.clone())
    }

    fn spawn_owned_with(
        settings: &Settings,
        binary_override: Option<PathBuf>,
    ) -> Result<Self, String> {
        let (runtime, private_runtime) = runtime_directory()?;
        // A counter keeps sockets unique within the process: two sessions
        // (tests run in parallel) must never share or unlink each other's
        // socket.
        static NEXT_SOCKET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = NEXT_SOCKET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let socket = runtime.join(format!(
            "velink-compositor-{}-{serial}.sock",
            std::process::id()
        ));
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let _ = std::fs::remove_file(&socket);
        let binary = match binary_override {
            Some(path) if path.is_file() => path,
            Some(path) => {
                return Err(format!(
                    "VELINK_COMPOSITOR points to a missing file: {}",
                    path.display()
                ));
            }
            None => compositor_binary()?,
        };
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
                        owned: true,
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

    /// The compositor's IPC socket, for audit entries and tests.
    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        // Detached and attached sessions just disconnect; windows keep
        // running for the next shell to rejoin.
        if !self.owned {
            return;
        }
        // Ask for a graceful stop first so owned containers and browsers
        // are reaped instead of orphaned. Fire-and-forget: the request
        // is processed even if we disconnect before reading the answer,
        // and a dead compositor fails fast here.
        let _ = self.client.shutdown();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        } else {
            // A rejoined session has no child handle: wait for the compositor
            // to act on the shutdown request before removing its files.
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && Client::connect(&self.socket).is_ok() {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = std::fs::remove_file(&self.socket);
        if let Some(runtime) = &self.private_runtime {
            let _ = std::fs::remove_dir_all(runtime);
        }
    }
}

/// Socket (and private runtime directory) of a compositor left running by
/// [`BrowserSession::detach`], stored next to `session.json`.
#[derive(serde::Serialize, serde::Deserialize)]
struct DetachedRecord {
    socket: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<String>,
}

/// Where [`BrowserSession::detach`] records the socket it left behind.
fn record_path() -> PathBuf {
    crate::session::path().with_file_name("compositor.json")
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
        let result = BrowserSession::start_with(
            &Settings::default(),
            None,
            Some(directory.path().join("missing.sock")),
        );
        assert!(result.is_err());
    }

    /// Dropping an owned session tears the compositor down and removes its
    /// socket. Uses env overrides, restored afterwards like the other tests.
    #[test]
    fn owned_session_cleans_up_its_socket_on_drop() {
        let Some(binary) = test_compositor() else {
            eprintln!("skipping: compositor binary not built");
            return;
        };
        // No environment overrides: the private runtime directory keeps
        // this test independent of the ambient XDG_RUNTIME_DIR.
        let session = BrowserSession::start_with(&Settings::default(), Some(binary), None);
        let session = session.expect("owned compositor starts");
        let socket = session.socket_path().to_path_buf();
        assert!(socket.exists(), "compositor socket is live");
        drop(session);
        assert!(!socket.exists(), "owned socket is removed with the session");
    }

    /// Detach keeps the compositor alive and lets the next shell rejoin the
    /// same windows (SS-03); quitting through the rejoined session stops it.
    #[test]
    fn detach_leaves_a_compositor_the_next_shell_can_rejoin() {
        let Some(binary) = test_compositor() else {
            eprintln!("skipping: compositor binary not built");
            return;
        };
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("compositor.json");
        let mut session = BrowserSession::start_with(&Settings::default(), Some(binary), None)
            .expect("owned compositor starts");
        let socket = session.socket_path().to_path_buf();
        session.detach_at(&record).expect("record is written");
        // Dropping the detached session must leave the compositor running.
        drop(session);
        assert!(socket.exists(), "detached compositor keeps its socket");
        assert!(record.exists(), "record survives for the next shell");

        let mut rejoined = BrowserSession::rejoin(&record).expect("rejoin succeeds");
        if let Err(error) = rejoined.client().list_windows() {
            panic!("list_windows after rejoin failed: {error}");
        }
        // The rejoined session owns the compositor again: dropping it stops
        // the compositor and removes the socket.
        drop(rejoined);
        let deadline = Instant::now() + Duration::from_secs(5);
        while socket.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            !socket.exists(),
            "rejoined session shuts the compositor down"
        );
    }

    /// A record pointing at a dead compositor is dropped, so the next start
    /// spawns a fresh one instead of probing a dead socket forever.
    #[test]
    fn rejoin_removes_a_stale_record() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("compositor.json");
        std::fs::write(
            &record,
            r#"{"socket":"/nonexistent/velink-compositor.sock"}"#,
        )
        .unwrap();
        assert!(BrowserSession::rejoin(&record).is_none());
        assert!(!record.exists(), "stale record is removed");
    }
}
