//! X11 override-redirect windows (menus, tooltips) must not become tabs.
//!
//! A small Xlib client creates a normal window and an override-redirect
//! child with a transient-for hint. The compositor should expose the child
//! as a popup of the first window.
//!
//! Skips itself when `Xwayland` or python-xlib is not installed.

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

const SCRIPT: &str = r#"
import time
from Xlib import X, display

d = display.Display()
screen = d.screen()
root = screen.root
main = root.create_window(
    40, 40, 320, 200, 1, screen.root_depth,
    X.InputOutput, X.CopyFromParent,
    background_pixel=screen.white_pixel,
    event_mask=X.ExposureMask,
)
main.set_wm_name("popup-main")
main.map()

popup = root.create_window(
    120, 160, 160, 60, 0, screen.root_depth,
    X.InputOutput, X.CopyFromParent,
    background_pixel=screen.white_pixel,
    event_mask=X.ExposureMask,
)
popup.change_attributes(override_redirect=1)
popup.set_wm_name("popup-menu")
popup.set_wm_transient_for(main)
popup.map()
d.sync()

end = time.time() + 15
while time.time() < end:
    d.sync()
    time.sleep(0.05)
"#;

#[test]
fn x11_override_redirect_windows_become_popups() {
    if !on_path("Xwayland") {
        eprintln!("Xwayland is not installed; skipping");
        return;
    }
    if Command::new("python3")
        .args(["-c", "import Xlib"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| !status.success())
        .unwrap_or(true)
    {
        eprintln!("python-xlib is not installed; skipping");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let compositor = Compositor::spawn(directory.path(), "velink-x11-popup");
    let mut client = compositor.connect();

    let deadline = Instant::now() + Duration::from_secs(30);
    let popup = loop {
        let _ = client.request(&Request::LaunchHost {
            application: "x11-popup".into(),
            program: "python3".into(),
            args: vec!["-c".into(), SCRIPT.into()],
            env: Vec::new(),
        });
        let started = Instant::now();
        let mut found = None;
        while started.elapsed() < Duration::from_secs(8) {
            let windows = match client.request(&Request::ListWindows) {
                Ok(Response::Windows { windows }) => windows,
                Ok(other) => panic!("unexpected response: {other:?}"),
                Err(error) => panic!("could not list windows: {error}"),
            };
            if let Some(main) = windows
                .iter()
                .find(|window| window.title == "popup-main" && !window.popup)
            {
                if let Some(popup) = windows
                    .iter()
                    .find(|window| window.title == "popup-menu" && window.popup)
                {
                    found = Some((main.id, popup.clone()));
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Some((main, popup)) = found {
            assert_eq!(
                popup.parent,
                Some(main),
                "the menu must be a child of its parent window"
            );
            assert_eq!(popup.x, 80, "popup x offset relative to the parent");
            assert_eq!(popup.y, 120, "popup y offset relative to the parent");
            break popup;
        }
        assert!(
            Instant::now() < deadline,
            "XWayland never reported the popup"
        );
        std::thread::sleep(Duration::from_millis(500));
    };

    assert!(popup.mapped);
    let frame = client
        .frame(popup.id)
        .expect("frame request")
        .expect("the popup rendered a frame");
    assert!(frame.data.iter().any(|byte| *byte != 0));

    let _ = client.shutdown();
    drop(client);
}
