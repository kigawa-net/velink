//! XWayland integration: an X11 application becomes a normal composited
//! window with a captured frame.
//!
//! Skips itself when `Xwayland` or `xeyes` is not installed.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::{Client, Request, Response};

struct Compositor {
    child: Child,
    socket: std::path::PathBuf,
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
        while Instant::now() < deadline {
            if self.child.try_wait().expect("wait works").is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("compositor did not exit");
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
        .unwrap_or(false)
}

#[test]
fn x11_applications_appear_as_composited_windows() {
    if !on_path("Xwayland") || !on_path("xeyes") {
        eprintln!("Xwayland or xeyes is not installed; skipping");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut compositor = Compositor::spawn(directory.path(), "velink-x11-test");
    let mut client = compositor.connect();

    // XWayland becomes ready asynchronously. Launching before its display is
    // known would start xeyes without DISPLAY, so retry until a window shows.
    let deadline = Instant::now() + Duration::from_secs(30);
    let window = loop {
        let _ = client.request(&Request::LaunchHost {
            application: "xeyes".into(),
            program: "xeyes".into(),
            args: Vec::new(),
            env: Vec::new(),
        });
        let started = Instant::now();
        let mut found = None;
        while started.elapsed() < Duration::from_secs(5) {
            let windows = match client.request(&Request::ListWindows) {
                Ok(Response::Windows { windows }) => windows,
                Ok(other) => panic!("unexpected response: {other:?}"),
                Err(error) => panic!("could not list windows: {error}"),
            };
            if let Some(window) = windows.into_iter().find(|window| {
                !window.popup && !window.dialog && window.generation > 0 && window.width > 0
            }) {
                found = Some(window);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Some(window) = found {
            break window;
        }
        assert!(
            Instant::now() < deadline,
            "XWayland never produced a window"
        );
        std::thread::sleep(Duration::from_millis(500));
    };

    assert_eq!(window.title, "xeyes");
    let frame = client
        .frame(window.id)
        .expect("frame request")
        .expect("xeyes rendered a frame");
    assert!(
        frame.data.iter().any(|byte| *byte != 0),
        "captured X11 frame is all zeroes"
    );

    let _ = client.shutdown();
    drop(client);
    compositor.wait_exit();
}
