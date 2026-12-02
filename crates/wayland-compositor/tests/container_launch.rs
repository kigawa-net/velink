//! End-to-end test for container launches through a real compositor.
//!
//! Spawns `velink-compositor` with a stub container CLI, sends
//! `LaunchContainer` over IPC and checks that the stub is invoked with the
//! pinned image and the virtual display. No Podman or GUI app is needed.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::{Client, Request, Response};

const IMAGE: &str =
    "example.com/editor@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

struct Compositor {
    child: Child,
    socket: PathBuf,
}

impl Compositor {
    fn spawn(dir: &std::path::Path, stub: &std::path::Path) -> Self {
        let socket = dir.join("compositor.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_wayland-compositor"))
            .arg("--socket")
            .arg(&socket)
            .arg("--wayland-display")
            .arg("velink-test-0")
            .env("XDG_RUNTIME_DIR", dir)
            .env("VELINK_CONTAINER_BIN", stub)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("compositor starts");
        Self { child, socket }
    }

    fn connect(&self) -> Client {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match Client::connect(&self.socket) {
                Ok(client) => return client,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => panic!("could not connect to compositor: {error}"),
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

fn stub_container_bin(dir: &std::path::Path, log: &std::path::Path) -> PathBuf {
    let stub = dir.join("podman-stub");
    let mut file = std::fs::File::create(&stub).unwrap();
    writeln!(
        file,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\nprintf 'WAYLAND_DISPLAY=%s\\n' \"$WAYLAND_DISPLAY\" >> {}\n",
        log.display(),
        log.display()
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::File::open(&stub).unwrap().sync_all().unwrap();
    }
    stub
}

fn wait_for_log(log: &std::path::Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(log) {
            if text.contains("WAYLAND_DISPLAY=") {
                return text;
            }
        }
        if Instant::now() > deadline {
            panic!("stub was not invoked within 10s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn compositor_routes_container_launches_to_the_container_cli() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("args.log");
    let stub = stub_container_bin(directory.path(), &log);
    let compositor = Compositor::spawn(directory.path(), &stub);
    let mut client = compositor.connect();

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

    let recorded = wait_for_log(&log);
    assert!(recorded.contains(IMAGE), "{recorded}");
    assert!(recorded.contains("--read-only"), "{recorded}");
    assert!(recorded.contains("--network=none"), "{recorded}");
    assert!(
        recorded.contains("WAYLAND_DISPLAY=velink-test-0"),
        "{recorded}"
    );
}

#[test]
fn compositor_rejects_unpinned_container_images() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("args.log");
    let stub = stub_container_bin(directory.path(), &log);
    let compositor = Compositor::spawn(directory.path(), &stub);
    let mut client = compositor.connect();

    match client
        .request(&Request::LaunchContainer {
            application: "editor".into(),
            image: "example.com/editor:latest".into(),
            command: vec![],
        })
        .unwrap()
    {
        Response::Error { message } => assert!(message.contains("not pinned"), "{message}"),
        other => panic!("unpinned image must fail, got: {other:?}"),
    }
    assert!(!log.exists(), "stub must not run for unpinned images");
}
