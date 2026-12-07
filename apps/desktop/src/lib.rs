mod auth;
mod browser_gui;
mod containers_ops;
mod endpoint;
mod login_gui;
mod platform;
mod remote_client;
mod theme;
mod vdsp_client;

use velink_core::{BrowserKind, BrowserLaunch, launch_local_browser};

pub fn run() -> Result<(), String> {
    platform::enable_dpi_awareness();
    // Load the saved light/dark choice before any window exists, so a direct
    // `velink-desktop remote wss://…` (which skips the browser window) still
    // opens the sign-in and viewer windows in the configured theme.
    if let Some(path) = endpoint::default_config_path() {
        if let Ok(text) = endpoint::read_config(&path) {
            theme::set_preference(theme::preference_from_config(&text));
        }
    }
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if first.as_deref() == Some("settings") {
        if args.next().is_some() {
            return Err("unexpected extra arguments".into());
        }
        return open_browser(browser_gui::BrowserPage::Settings, None);
    }
    if first.as_deref() == Some("containers") {
        let dir = args.next();
        if args.next().is_some() {
            return Err("unexpected extra arguments".into());
        }
        return open_browser(browser_gui::BrowserPage::Containers, dir);
    }
    if first.is_none() {
        return open_browser(browser_gui::BrowserPage::Containers, None);
    }
    if first.as_deref() == Some("remote") {
        let cli = args.next();
        if args.next().is_some() {
            return Err("unexpected extra arguments".into());
        }
        return run_remote(cli);
    }
    let browser = first.unwrap();
    let Some(url) = args.next() else {
        return Err("missing URL (usage: velink-desktop [remote [ws[s]://host/vnc | vnc://host[:port]]] | settings | containers [dir] | <firefox|chromium> <url>)".into());
    };
    if args.next().is_some() {
        return Err("unexpected extra arguments".into());
    }

    let kind = match browser.as_str() {
        "firefox" => BrowserKind::Firefox,
        "chromium" => BrowserKind::Chromium,
        _ => return Err(format!("unsupported browser: {browser}")),
    };
    let launch = BrowserLaunch { kind, url };
    launch
        .validate()
        .map_err(|e| format!("invalid launch request: {e:?}"))?;

    let mut process = launch_local_browser(&launch).map_err(|e| e.to_string())?;
    println!(
        "started {kind:?} process {} for {}",
        process.id(),
        launch.url
    );
    // The shell remains alive to own and monitor the child process. Window
    // capture and embedding are provided by the upcoming Wayland adapter.
    loop {
        match process.try_wait().map_err(|e| e.to_string())? {
            Some(status) => {
                println!("browser process exited: {status}");
                break;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(250)),
        }
    }
    Ok(())
}

/// Connect to a remote endpoint: explicit URL, else the saved endpoint,
/// else the browser window (which connects on Connect).
fn run_remote(cli: Option<String>) -> Result<(), String> {
    let config = endpoint::default_config_path();
    match endpoint::configured_endpoint(cli, config.as_deref())? {
        Some(url) => connect_remote(&url, &config),
        None => connect_via_browser(config, browser_gui::BrowserPage::Containers, None, None),
    }
}

/// Open the browser window. When the user presses Connect, connect to the
/// chosen endpoint with the remote viewer.
fn open_browser(page: browser_gui::BrowserPage, dir: Option<String>) -> Result<(), String> {
    connect_via_browser(endpoint::default_config_path(), page, dir, None)
}

/// Browser-driven connection loop: a failed viewer connection reopens the
/// browser on the Apps tab with the error shown, instead of exiting
/// silently (stderr goes nowhere when launched from Finder). Closing the
/// window exits the loop. Each iteration needs a Connect press, so a
/// persistently failing endpoint cannot spin.
fn connect_via_browser(
    config: Option<std::path::PathBuf>,
    page: browser_gui::BrowserPage,
    dir: Option<String>,
    mut remote_error: Option<String>,
) -> Result<(), String> {
    let mut page = page;
    let mut dir = dir;
    loop {
        match browser_gui::open(config.clone(), page, dir.take(), remote_error.take())? {
            browser_gui::BrowserExit::Connect(url) => match connect_remote(&url, &config) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    page = browser_gui::BrowserPage::Containers;
                    remote_error = Some(error);
                }
            },
            browser_gui::BrowserExit::Closed => return Ok(()),
        }
    }
}

fn connect_remote(url: &str, config: &Option<std::path::PathBuf>) -> Result<(), String> {
    // Only TLS endpoints are authenticated; ws:// stays unauthenticated (LAN use).
    let credentials = if url.starts_with("wss://") {
        let cfg = auth::AuthConfig::from_environment(config.as_deref());
        let token_path = auth::token_path_from(config.clone())
            .ok_or("cannot determine the config directory for token.json")?;
        // A still-valid token needs no window (the common reconnect path).
        let access_token = match auth::unexpired_token(&token_path)? {
            Some(token) => token,
            None => {
                // Show a sign-in window instead of leaving the app windowless
                // while a device login runs. Without a display, use the console.
                match login_gui::obtain(cfg.clone(), token_path.clone()) {
                    login_gui::Login::Token(token) => token,
                    login_gui::Login::Cancelled => return Ok(()),
                    login_gui::Login::Failed(error) => return Err(error),
                    login_gui::Login::NoDisplay => {
                        auth::obtain_access_token(&cfg, &token_path, &mut std::io::stdout())?
                    }
                }
            }
        };
        Some(remote_client::Credentials {
            access_token,
            token_path: Some(token_path),
        })
    } else {
        None
    };
    // Direct TCP endpoints may need a VNC password: environment wins,
    // then the `vnc_password` config key (stored with 0600 permissions).
    let vnc_password = url
        .starts_with("vnc://")
        .then(|| vnc_password_from(config.as_deref(), url))
        .flatten();
    remote_client::run(url, credentials, vnc_password)
}

/// VNC password for direct TCP (`vnc://`) endpoints. The environment wins,
/// then the per-host `vnc_password.<host>` entry, then the shared
/// `vnc_password` key. Nothing is printed or logged.
fn vnc_password_from(config: Option<&std::path::Path>, url: &str) -> Option<String> {
    if let Ok(password) = std::env::var("VELINK_VNC_PASSWORD") {
        if !password.is_empty() {
            return Some(password);
        }
    }
    let path = config?;
    let text = std::fs::read_to_string(path).ok()?;
    endpoint::vnc_password_for(&text, url)
}

/// Open the browser on the container platform tab.
pub fn open_containers(dir: Option<String>) -> Result<(), String> {
    platform::enable_dpi_awareness();
    open_browser(browser_gui::BrowserPage::Containers, dir)
}

/// Open the browser on the settings tab.
pub fn open_settings() -> Result<(), String> {
    platform::enable_dpi_awareness();
    open_browser(browser_gui::BrowserPage::Settings, None)
}
