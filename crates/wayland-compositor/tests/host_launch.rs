//! End-to-end test for host GUI launches through a real compositor.
//!
//! Spawns `velink-compositor`, sends `LaunchHost` over IPC and checks that
//! the stub program runs with the virtual display and the environment
//! entries from the request. No real GUI app is needed: the stub records
//! what it saw and exits.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use velink_ipc::{Client, Request, Response};

struct Compositor {
    child: Child,
    socket: PathBuf,
}

impl Compositor {
    fn spawn(dir: &std::path::Path, display: &str) -> Self {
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

fn stub_gui_app(dir: &std::path::Path) -> (PathBuf, PathBuf, PathBuf) {
    let display_log = dir.join("display.txt");
    let env_log = dir.join("env.txt");
    let args_log = dir.join("args.txt");
    let stub = dir.join("gui-stub");
    let mut file = std::fs::File::create(&stub).unwrap();
    writeln!(
        file,
        "#!/bin/sh\nprintf '%s' \"$WAYLAND_DISPLAY\" > {}\nprintf '%s' \"$VELINK_TEST_EOL_ENV\" > {}\nprintf '%s\\n' \"$@\" > {}\n",
        display_log.display(),
        env_log.display(),
        args_log.display()
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::File::open(&stub).unwrap().sync_all().unwrap();
    }
    (stub, display_log, env_log)
}

fn wait_for_file(path: &std::path::Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if !text.is_empty() {
                return text;
            }
        }
        if Instant::now() > deadline {
            panic!("{} was not written within 10s", path.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn compositor_runs_host_gui_with_the_virtual_display_and_env() {
    let directory = tempfile::tempdir().unwrap();
    let (stub, display_log, env_log) = stub_gui_app(directory.path());
    let args_log = directory.path().join("args.txt");
    let compositor = Compositor::spawn(directory.path(), "velink-test-host");
    let mut client = compositor.connect();

    let launch = match client
        .request(&Request::LaunchHost {
            application: "terminal".into(),
            program: stub.to_string_lossy().into_owned(),
            args: vec!["--font-size=12".into()],
            env: vec![("VELINK_TEST_EOL_ENV".into(), "from-ipc".into())],
        })
        .unwrap()
    {
        Response::Launched { launch } => launch,
        other => panic!("unexpected response: {other:?}"),
    };
    assert!(launch > 0);

    assert_eq!(wait_for_file(&display_log), "velink-test-host");
    assert_eq!(wait_for_file(&env_log), "from-ipc");
    assert_eq!(wait_for_file(&args_log).trim_end(), "--font-size=12");
}

#[test]
fn compositor_rejects_an_empty_host_program() {
    let directory = tempfile::tempdir().unwrap();
    let compositor = Compositor::spawn(directory.path(), "velink-test-host-empty");
    let mut client = compositor.connect();

    match client
        .request(&Request::LaunchHost {
            application: "terminal".into(),
            program: "   ".into(),
            args: Vec::new(),
            env: Vec::new(),
        })
        .unwrap()
    {
        Response::Error { message } => assert!(message.contains("program"), "{message}"),
        other => panic!("unexpected response: {other:?}"),
    }
}
