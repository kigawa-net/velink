//! Graceful compositor shutdown: `Shutdown` stops owned applications and
//! exits the compositor instead of orphaning containers and browsers.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::{Client, Request, Response};

const IMAGE: &str = "example.com/editor@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

struct Compositor {
    child: Child,
    socket: PathBuf,
}

impl Compositor {
    fn spawn(dir: &Path, stub: &Path) -> Self {
        let socket = dir.join("compositor.sock");
        let mut child = Command::new(env!("CARGO_BIN_EXE_wayland-compositor"))
            .arg("--socket")
            .arg(&socket)
            .arg("--wayland-display")
            .arg("velink-shutdown-test")
            .env("XDG_RUNTIME_DIR", dir)
            .env("VELINK_CONTAINER_BIN", stub)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("compositor starts");
        // Wait for the socket before connecting; kill on failure.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if socket.exists() {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("compositor socket never appeared");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Self { child, socket }
    }

    fn connect(&self) -> Client {
        Client::connect(&self.socket).expect("compositor accepts clients")
    }

    fn wait_exit(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match self.child.try_wait().expect("wait works") {
                Some(status) => {
                    assert!(status.success(), "compositor exits cleanly");
                    return;
                }
                None => {
                    assert!(
                        Instant::now() < deadline,
                        "compositor exits after shutdown"
                    );
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Stub container CLI: `run` sleeps (a stand-in for a running container),
/// `rm` records its arguments.
fn stub_sleep_bin(dir: &Path, log: &Path) -> PathBuf {
    let stub = dir.join("podman-stub");
    let mut file = std::fs::File::create(&stub).unwrap();
    writeln!(file, "#!/bin/sh").unwrap();
    writeln!(file, "if [ \"$1\" = rm ]; then").unwrap();
    writeln!(file, "  printf '%s\\n' \"$@\" >> {}", log.display()).unwrap();
    writeln!(file, "  exit 0").unwrap();
    writeln!(file, "fi").unwrap();
    writeln!(file, "echo started >> {}", log.display()).unwrap();
    writeln!(file, "exec sleep 120").unwrap();
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::File::open(&stub).unwrap().sync_all().unwrap();
    stub
}

fn wait_for_log(log: &Path, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(log) {
            if text.contains(needle) {
                return;
            }
        }
        if Instant::now() > deadline {
            panic!("{needle} never appeared in {}", log.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn launch_sleeping_editor(client: &mut Client) {
    let launch = match client
        .request(&Request::LaunchContainer {
            application: "editor".into(),
            image: IMAGE.into(),
            command: vec!["/bin/editor".into()],
        })
        .unwrap()
    {
        Response::Launched { launch } => launch,
        other => panic!("unexpected response: {other:?}"),
    };
    assert!(launch > 0);
}

#[test]
fn shutdown_stops_containers_and_exits() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("calls.log");
    let stub = stub_sleep_bin(directory.path(), &log);
    let mut compositor = Compositor::spawn(directory.path(), &stub);
    let mut client = compositor.connect();

    launch_sleeping_editor(&mut client);
    wait_for_log(&log, "started");

    match client.request(&Request::Shutdown).unwrap() {
        Response::Ok => {}
        other => panic!("unexpected response: {other:?}"),
    }
    compositor.wait_exit();

    let recorded = std::fs::read_to_string(&log).unwrap();
    assert!(
        recorded.contains("rm"),
        "owned containers must be removed, got: {recorded}"
    );
    assert!(
        recorded.contains("velink-editor-"),
        "the editor container must be removed, got: {recorded}"
    );
}

/// Fire-and-forget shutdown also works: the server acts on the request even
/// when the client disconnects before reading the answer. This is the path
/// `BrowserSession` uses when tearing down an owned compositor.
#[test]
fn fire_and_forget_shutdown_still_stops_everything() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("calls.log");
    let stub = stub_sleep_bin(directory.path(), &log);
    let mut compositor = Compositor::spawn(directory.path(), &stub);
    let mut client = compositor.connect();

    launch_sleeping_editor(&mut client);
    wait_for_log(&log, "started");

    client.shutdown().unwrap();
    drop(client);
    compositor.wait_exit();

    let recorded = std::fs::read_to_string(&log).unwrap();
    assert!(
        recorded.contains("velink-editor-"),
        "the editor container must be removed, got: {recorded}"
    );
}
