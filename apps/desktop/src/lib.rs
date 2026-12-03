mod auth;
mod containers_gui;
mod containers_ops;
mod endpoint;
mod launcher_gui;
mod platform;
mod remote_client;
mod settings_gui;

use velink_core::{BrowserKind, BrowserLaunch, launch_local_browser};

pub fn run() -> Result<(), String> {
    platform::enable_dpi_awareness();
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if first.as_deref() == Some("settings") {
        if args.next().is_some() {
            return Err("unexpected extra arguments".into());
        }
        return open_settings();
    }
    if first.as_deref() == Some("containers") {
        let dir = args.next();
        if args.next().is_some() {
            return Err("unexpected extra arguments".into());
        }
        return open_containers(dir);
    }
    if first.is_none() {
        return match launcher_gui::open()? {
            Some(launcher_gui::LauncherChoice::Remote) => run_remote(None),
            Some(launcher_gui::LauncherChoice::Containers) => open_containers(None),
            Some(launcher_gui::LauncherChoice::Settings) => run_settings_then_connect(),
            None => Ok(()),
        };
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
/// else the settings window (which connects on Save).
fn run_remote(cli: Option<String>) -> Result<(), String> {
    let config = endpoint::default_config_path();
    let url = match endpoint::configured_endpoint(cli, config.as_deref())? {
        Some(url) => url,
        None => match settings_gui::open(config.clone()) {
            Ok(Some(url)) => url,
            Ok(None) => return Ok(()),
            Err(error) => {
                eprintln!("velink: could not open settings: {error}");
                endpoint::prompt(
                    config.as_deref(),
                    &mut std::io::stdin().lock(),
                    &mut std::io::stdout(),
                )?
            }
        },
    };
    connect_remote(&url, &config)
}

/// Always show the settings window; connect when it saves an endpoint.
fn run_settings_then_connect() -> Result<(), String> {
    let config = endpoint::default_config_path();
    match settings_gui::open(config.clone())? {
        Some(url) => connect_remote(&url, &config),
        None => Ok(()),
    }
}

fn connect_remote(url: &str, config: &Option<std::path::PathBuf>) -> Result<(), String> {
    // Only TLS endpoints are authenticated; ws:// stays unauthenticated (LAN use).
    let credentials = if url.starts_with("wss://") {
        let cfg = auth::AuthConfig::from_environment(config.as_deref());
        let token_path = auth::token_path_from(config.clone())
            .ok_or("cannot determine the config directory for token.json")?;
        let access_token =
            auth::obtain_access_token(&cfg, &token_path, &mut std::io::stdout())?;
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
        .then(|| vnc_password_from(config.as_deref()))
        .flatten();
    remote_client::run(url, credentials, vnc_password)
}

/// VNC password for direct TCP (`vnc://`) endpoints. The environment wins,
/// then the `vnc_password` config key. Nothing is printed or logged.
fn vnc_password_from(config: Option<&std::path::Path>) -> Option<String> {
    if let Ok(password) = std::env::var("VELINK_VNC_PASSWORD") {
        if !password.is_empty() {
            return Some(password);
        }
    }
    let path = config?;
    let text = std::fs::read_to_string(path).ok()?;
    let password = endpoint::config_string(&text, "vnc_password")?;
    (!password.is_empty()).then_some(password)
}

/// Open the container platform window.
pub fn open_containers(dir: Option<String>) -> Result<(), String> {
    platform::enable_dpi_awareness();
    containers_gui::open(endpoint::default_config_path(), dir).map(|_| ())
}

/// Open settings without starting a remote session.
pub fn open_settings() -> Result<(), String> {
    platform::enable_dpi_awareness();
    settings_gui::open(endpoint::default_config_path()).map(|_| ())
}
