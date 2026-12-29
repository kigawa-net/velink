//! Crash recovery (EB-12): a SIGKILLed client's window must disappear from
//! `ListWindows` on its own, so the shell marks the tab closed and offers a
//! relaunch. Skips itself when Xwayland/xeyes or GTK is not installed.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::{Client, Request, Response, WindowInfo};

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

fn has_gtk() -> bool {
    // Importing `gi` alone succeeds without the GTK 3 typelib; the client
    // script needs `Gtk` itself, so probe exactly that.
    Command::new("python3")
        .args([
            "-c",
            "import gi; gi.require_version('Gtk', '3.0'); from gi.repository import Gtk",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn list(client: &mut Client) -> Vec<WindowInfo> {
    match client.request(&Request::ListWindows) {
        Ok(Response::Windows { windows }) => windows,
        Ok(other) => panic!("unexpected response: {other:?}"),
        Err(error) => panic!("could not list windows: {error}"),
    }
}

fn is_window(window: &WindowInfo) -> bool {
    !window.popup && !window.dialog && window.generation > 0 && window.width > 0
}

/// Pids named `name` spawned under `root`, so a concurrently running test's
/// processes are never mistaken for ours. A retry loop may leave more than
/// one alive, so callers handle the whole set.
fn descendants_named(root: u32, name: &str) -> Vec<u32> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(text) = file.to_str() else {
            continue;
        };
        let Ok(pid) = text.parse::<u32>() else {
            continue;
        };
        let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) else {
            continue;
        };
        if comm.trim() == name && is_descendant(pid, root) {
            found.push(pid);
        }
    }
    found
}

fn is_descendant(mut pid: u32, root: u32) -> bool {
    for _ in 0..64 {
        if pid == root {
            return true;
        }
        let Some(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok() else {
            return false;
        };
        let Some(ppid) = text
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|field| field.parse::<u32>().ok())
        else {
            return false;
        };
        if ppid == 0 || ppid == pid {
            return false;
        }
        pid = ppid;
    }
    false
}

fn kill_all(pids: &[u32]) {
    for pid in pids {
        let status = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("kill runs");
        assert!(status.success(), "kill -KILL {pid}");
    }
}

/// The window must be gone soon after its process dies. The shell polls the
/// same list and marks the tab closed, which is the recovery path.
fn assert_window_goes_away(client: &mut Client, id: u64) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if !list(client).iter().any(|window| window.id == id) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("window {id} still listed 10s after its process died");
}

#[test]
fn killed_x11_client_window_disappears() {
    if !on_path("Xwayland") || !on_path("xeyes") {
        eprintln!("Xwayland or xeyes is not installed; skipping");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut compositor = Compositor::spawn(directory.path(), "velink-crash-x11");
    let mut client = compositor.connect();

    // XWayland becomes ready asynchronously. Launching before its display is
    // known starts xeyes without DISPLAY, so retry until a window shows.
    // Every attempt leaves its own xeyes behind, so all of them are killed.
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
            if let Some(window) = list(&mut client).into_iter().find(is_window) {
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

    kill_all(&descendants_named(compositor.child.id(), "xeyes"));
    assert_window_goes_away(&mut client, window.id);

    let _ = client.shutdown();
    drop(client);
    compositor.wait_exit();
}

#[test]
fn killed_wayland_client_window_disappears() {
    if !has_gtk() {
        eprintln!("python3 with gi is not installed; skipping");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut compositor = Compositor::spawn(directory.path(), "velink-crash-wayland");
    let mut client = compositor.connect();

    // A minimal GTK window on the virtual display, killed mid-life.
    let script = directory.path().join("win.py");
    std::fs::write(
        &script,
        "import gi\ngi.require_version('Gtk', '3.0')\nfrom gi.repository import Gtk, GLib\nw = Gtk.Window(title='killme')\nw.set_default_size(400, 300)\nw.show_all()\nGLib.timeout_add_seconds(60, Gtk.main_quit)\nGtk.main()\n",
    )
    .unwrap();
    let mut gtk = Command::new("python3")
        .arg(&script)
        .env("WAYLAND_DISPLAY", "velink-crash-wayland")
        .env("XDG_RUNTIME_DIR", directory.path())
        .env("GDK_BACKEND", "wayland")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("gtk window starts");

    let deadline = Instant::now() + Duration::from_secs(30);
    let window = loop {
        if let Some(window) = list(&mut client).into_iter().find(is_window) {
            break window;
        }
        assert!(
            Instant::now() < deadline,
            "wayland client never produced a window"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    kill_all(&[gtk.id()]);
    let _ = gtk.wait();
    assert_window_goes_away(&mut client, window.id);

    let _ = client.shutdown();
    drop(client);
    compositor.wait_exit();
}
