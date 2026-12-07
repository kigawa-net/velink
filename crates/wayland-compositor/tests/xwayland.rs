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

/// The state column of `/proc/<pid>/stat` (`T` means stopped). `None` when
/// the process is gone.
fn process_state(pid: u32) -> Option<char> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    text.rsplit_once(')')?.1.trim().chars().next()
}

/// Live processes named `wanted` that were spawned by `root` (the
/// compositor), so a concurrently running test's `xeyes` is never mistaken
/// for ours. A retry loop may leave more than one alive.
fn descendants_named(root: u32, wanted: &str) -> Vec<u32> {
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
        if comm.trim() == wanted && is_descendant(pid, root) {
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

fn wait_for_descendant_state(root: u32, name: &str, wanted: char) -> u32 {
    let mut last = Vec::new();
    for _ in 0..500 {
        let pids = descendants_named(root, name);
        last = pids.iter().map(|pid| process_state(*pid)).collect();
        if let Some(index) = last.iter().position(|state| *state == Some(wanted)) {
            return pids[index];
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{name} never reached state {wanted}, last seen {last:?}");
}

fn expect_ok(result: std::io::Result<()>) {
    result.expect("request should succeed");
}

#[test]
fn suspending_a_window_freezes_the_x11_application_behind_it() {
    if !on_path("Xwayland") || !on_path("xeyes") {
        eprintln!("Xwayland or xeyes is not installed; skipping");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut compositor = Compositor::spawn(directory.path(), "velink-suspend-test");
    let mut client = compositor.connect();

    // Same retry as above: XWayland needs a moment before it can host a client.
    // Each attempt may leave a window whose launch died with the display, so
    // keep going until a window whose application is actually alive is found.
    let deadline = Instant::now() + Duration::from_secs(30);
    let window = loop {
        let _ = client.request(&Request::LaunchHost {
            application: "xeyes".into(),
            program: "xeyes".into(),
            args: Vec::new(),
            env: Vec::new(),
        });
        let started = Instant::now();
        let mut candidate = None;
        while started.elapsed() < Duration::from_secs(5) {
            let windows = match client.request(&Request::ListWindows) {
                Ok(Response::Windows { windows }) => windows,
                Ok(other) => panic!("unexpected response: {other:?}"),
                Err(error) => panic!("could not list windows: {error}"),
            };
            // The newest window belongs to the most recent launch.
            if let Some(window) = windows
                .into_iter()
                .filter(|window| {
                    !window.popup && !window.dialog && window.generation > 0 && window.width > 0
                })
                .max_by_key(|window| window.id)
            {
                candidate = Some(window);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Some(window) = candidate {
            if client.suspend(window.id).is_ok() {
                break window;
            }
        }
        assert!(
            Instant::now() < deadline,
            "XWayland never produced a window with a live application"
        );
        std::thread::sleep(Duration::from_millis(500));
    };

    // Suspend already happened in the loop; the process must actually stop.
    let pid = wait_for_descendant_state(compositor.child.id(), "xeyes", 'T');

    // Freezing what is already frozen is not an error.
    expect_ok(client.suspend(window.id));
    expect_ok(client.resume(window.id));
    wait_for_descendant_state(compositor.child.id(), "xeyes", 'S');
    assert_eq!(process_state(pid), Some('S'));

    // A window the compositor never launched has nothing to freeze.
    let error = client.suspend(999_999).unwrap_err();
    assert!(error.to_string().contains("no application process"));

    let _ = client.shutdown();
    drop(client);
    compositor.wait_exit();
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
