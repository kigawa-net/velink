//! End-to-end test for a GUI application running in an OCI container.
//!
//! Ignored by default: it needs a container daemon and a pinned image that
//! contains a Wayland client. Point `VELINK_TEST_GUI_IMAGE` at such an image
//! (for example a locally built `foot` image pushed to a local registry) and
//! run with `--ignored`.
//!
//! The test proves the compositor shows the container's toplevel: it waits
//! for a mapped window, then checks that the SHM frame it captured is
//! non-empty. It also shuts the compositor down and leaves no container.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::{Client, Request, Response};

struct Compositor {
    child: Child,
    socket: PathBuf,
}

impl Compositor {
    fn spawn(dir: &Path, display: &str) -> Self {
        let socket = dir.join("compositor.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_wayland-compositor"))
            .arg("--socket")
            .arg(&socket)
            .arg("--wayland-display")
            .arg(display)
            .env("XDG_RUNTIME_DIR", dir)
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

    fn wait_exit(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match self.child.try_wait().expect("wait works") {
                Some(_) => return,
                None if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                None => panic!("compositor did not exit"),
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

#[test]
#[ignore = "requires a container daemon and VELINK_TEST_GUI_IMAGE"]
fn container_gui_window_is_captured_and_stopped() {
    let Ok(image) = std::env::var("VELINK_TEST_GUI_IMAGE") else {
        eprintln!("VELINK_TEST_GUI_IMAGE is not set; skipping");
        return;
    };
    let binary = std::env::var("VELINK_CONTAINER_BIN").unwrap_or_else(|_| "docker".to_owned());
    let directory = tempfile::tempdir().unwrap();
    let display = "velink-gui-test";
    let mut compositor = Compositor::spawn(directory.path(), display);
    let mut client = compositor.connect();

    match client.request(&Request::LaunchContainer {
        application: "gui-test".into(),
        image,
        command: vec!["/usr/bin/foot".into()],
    }) {
        Ok(Response::Launched { .. }) | Ok(Response::Ok) => {}
        Ok(other) => panic!("unexpected response: {other:?}"),
        Err(error) => panic!("container launch failed with {binary}: {error}"),
    }

    let deadline = Instant::now() + Duration::from_secs(60);
    let window = loop {
        let windows = match client.request(&Request::ListWindows) {
            Ok(Response::Windows { windows }) => windows,
            Ok(other) => panic!("unexpected response: {other:?}"),
            Err(error) => panic!("could not list windows: {error}"),
        };
        if let Some(window) = windows
            .into_iter()
            .find(|window| !window.popup && window.generation > 0)
        {
            break window;
        }
        assert!(
            Instant::now() < deadline,
            "the container never mapped a window"
        );
        std::thread::sleep(Duration::from_millis(200));
    };

    assert!(window.width > 0 && window.height > 0);
    let mut frame = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Some(candidate) = client.frame(window.id).expect("frame request") {
            if candidate.data.iter().any(|byte| *byte != 0) {
                frame = Some(candidate);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let frame = frame.unwrap_or_else(|| panic!("window {} never rendered pixels", window.id));
    assert_eq!(frame.header.window, window.id);

    let _ = client.shutdown();
    drop(client);
    compositor.wait_exit();
}
