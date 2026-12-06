//! Browser-like shell for the desktop app: one window with tabs
//! (Remote / Containers / Settings), an address bar and a status line.
//!
//! Bare `velink-desktop` opens this window. Choosing an endpoint and
//! pressing Connect closes it and hands the URL to the remote viewer
//! (a separate window, like a browser handing a download to an app).
//! Containers and Settings live inside the window as tabs.
use std::{
    cell::RefCell,
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use eframe::egui;

#[cfg(test)]
use super::containers_ops::AppStatus;
use super::containers_ops::{self, ContainersStatus, NewAppKind, NewApplication};
use crate::{
    auth::{self, AuthConfig},
    endpoint, theme,
};

/// Which tab the browser opens on. Remote desktops and the workspace app
/// list live in one `Apps` tab: they are two views of the same desktop, so
/// they share one address bar and one list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrowserPage {
    #[default]
    Containers,
    Settings,
}

/// What the browser window returned.
pub enum BrowserExit {
    /// The user pressed Connect: open the remote viewer for this endpoint.
    Connect(String),
    /// The window was closed without connecting.
    Closed,
}

// ---------------------------------------------------------------------------
// Connect panel (endpoint, password, recents) shown inside the Apps tab
// ---------------------------------------------------------------------------

struct RemoteSection {
    endpoint: String,
    password: String,
    password_saved: bool,
    /// Endpoint `password_saved` was computed for; recomputed on address
    /// change because passwords are stored per host.
    password_endpoint: Option<String>,
    recents: Vec<String>,
    error: Option<String>,
    /// Endpoint the current `error` belongs to, so editing the address clears
    /// a stale message instead of leaving it under a different host.
    error_endpoint: Option<String>,
}

impl RemoteSection {
    fn connect(
        &mut self,
        config: Option<&Path>,
        ctx: &egui::Context,
        exit: &Rc<RefCell<Option<BrowserExit>>>,
    ) {
        let url = match endpoint::validate(self.endpoint.trim()) {
            Ok(url) => url,
            Err(error) => {
                self.error = Some(format!("Invalid endpoint: {error}"));
                self.error_endpoint = Some(self.endpoint.trim().to_owned());
                return;
            }
        };
        if let Some(path) = config {
            // The password is stored per host so two servers with different
            // passwords stop overwriting each other; `vnc_password` stays as
            // the shared fallback for tools that read the config directly.
            let mut updates: Vec<(String, String)> = vec![("endpoint".to_owned(), url.clone())];
            let password = self.password.trim();
            if !password.is_empty() {
                if let Some(key) = endpoint::vnc_password_key(&url) {
                    updates.push((key, password.to_owned()));
                }
                updates.push(("vnc_password".to_owned(), password.to_owned()));
                self.password_saved = true;
                self.password_endpoint = Some(url.clone());
            }
            let updates: Vec<(&str, &str)> = updates
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            if let Err(error) = endpoint::write_config(path, &updates) {
                eprintln!(
                    "velink: warning: cannot save endpoint to {}: {error}",
                    path.display()
                );
            }
            if let Err(error) = endpoint::remember_recent(path, &url) {
                eprintln!("velink: warning: cannot save recent endpoints: {error}");
            } else {
                self.recents.retain(|item| item != &url);
                self.recents.insert(0, url.clone());
                self.recents.truncate(endpoint::MAX_RECENT_ENDPOINTS);
            }
        }
        self.error = None;
        self.error_endpoint = None;
        *exit.borrow_mut() = Some(BrowserExit::Connect(url));
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Refresh `password_saved` for the address currently in the field.
    /// Reads the config only when the address actually changed.
    fn sync_password_state(&mut self, config: Option<&Path>) {
        let current = self.endpoint.trim().to_owned();
        if self.password_endpoint.as_deref() == Some(current.as_str()) {
            return;
        }
        self.password_endpoint = Some(current.clone());
        self.password_saved = config
            .and_then(|path| endpoint::read_config(path).ok())
            .map(|text| endpoint::vnc_password_for(&text, &current).is_some())
            .unwrap_or(false);
    }

    /// Delete the saved VNC password for the current address (and the shared
    /// entry) so the next `vnc://` connection prompts for it instead of
    /// reusing the stored one.
    fn forget_password(&mut self, config: Option<&Path>) {
        if let Some(path) = config {
            let per_host = endpoint::vnc_password_key(&self.endpoint);
            let mut keys: Vec<&str> = vec!["vnc_password"];
            if let Some(key) = per_host.as_deref() {
                keys.push(key);
            }
            if let Err(error) = endpoint::delete_keys(path, &keys) {
                self.error = Some(format!("Could not forget the saved password: {error}"));
                self.error_endpoint = Some(self.endpoint.trim().to_owned());
                return;
            }
        }
        self.password.clear();
        self.password_saved = false;
        self.error = None;
        self.error_endpoint = None;
    }
}

// ---------------------------------------------------------------------------
// Containers tab (worker-thread jobs, as before)
// ---------------------------------------------------------------------------

/// One worker job. Results come back as [`Outcome`] on the next frame.
enum Job {
    Refresh,
    Lock,
    Apply,
    Register(NewApplication),
    Run(String),
    Stop(String),
    Logs(String),
}

enum Outcome {
    Status(Result<StatusSnapshot, String>),
    Done(String, Result<String, String>),
    Logs(String, Result<String, String>),
}

/// GUI-owned status copy. Built on the worker thread so the report itself
/// never has to cross threads.
#[derive(Clone, Debug, Default, PartialEq)]
struct StatusSnapshot {
    workspace: String,
    locked: bool,
    applications: Vec<AppRow>,
    stray: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct AppRow {
    name: String,
    runtime: String,
    /// Registry kind used for grouping and the connect hint.
    kind: AppKind,
    state: String,
    running: Vec<String>,
    is_container: bool,
    /// Ready-to-use address (`vnc://host:port` for desktop containers,
    /// `ws://…`/`https://…` for browser apps).
    target: Option<String>,
}

/// How an application is presented, per the user's mental model:
/// desktop applications containerized and streamed over VNC, remote hosts,
/// plain URLs, or headless containers used from a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AppKind {
    /// A desktop app in a container (`display.mode: vnc`): connects with
    /// `vnc://` and the port is published on loopback.
    Desktop,
    /// A browser-backed app: opens a URL.
    Web,
    /// A host GUI program (compositor display), not remotely reachable from
    /// the desktop app yet.
    HostGui,
    /// A headless container (terminal/service): Run and Logs only.
    Container,
}

impl AppKind {
    fn color(self) -> egui::Color32 {
        match self {
            Self::Desktop => theme::ACCENT,
            Self::Web => theme::SUCCESS,
            Self::HostGui => theme::WARNING,
            Self::Container => egui::Color32::from_rgb(0x8A, 0x94, 0xA6),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop app (VNC)",
            Self::Web => "Web",
            Self::HostGui => "Host GUI",
            Self::Container => "Container (terminal)",
        }
    }
}

/// Containerized desktop apps declare `spec.display.mode: vnc`; everything
/// else in a container is a headless terminal/service.
fn classify(runtime: &str, browser: Option<&str>, gui: bool, display_mode: &str) -> AppKind {
    if browser.is_some() {
        return AppKind::Web;
    }
    if gui {
        return AppKind::HostGui;
    }
    if display_mode == "vnc" {
        return AppKind::Desktop;
    }
    if runtime == "local-container" || runtime == "remote" {
        return AppKind::Container;
    }
    AppKind::HostGui
}

/// Mirror the CLI status states: drifted wins, then container
/// running/stopped/unknown, anything else is ok.
fn summarize(status: &ContainersStatus) -> StatusSnapshot {
    let mut applications: Vec<AppRow> = status
        .applications
        .iter()
        .map(|application| {
            let is_container = application.runtime == "local-container";
            let kind = classify(
                &application.runtime,
                application.browser.as_deref(),
                application.gui,
                &application.display_mode,
            );
            let state = if application.drifted {
                "drifted".to_owned()
            } else if is_container {
                if !application.running_known {
                    "unknown (no container CLI)".to_owned()
                } else if application.running.is_empty() {
                    "stopped".to_owned()
                } else {
                    "running".to_owned()
                }
            } else if application.runtime == "remote" {
                // Remote apps run on exkes; deploy/stop manage them.
                "remote (deploy)".to_owned()
            } else {
                "ok".to_owned()
            };
            AppRow {
                name: application.name.clone(),
                runtime: application.runtime.clone(),
                kind,
                state,
                running: application.running.clone(),
                is_container,
                target: application.target.clone(),
            }
        })
        .collect();
    applications.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| left.name.cmp(&right.name))
    });
    StatusSnapshot {
        workspace: status.workspace.clone(),
        locked: status.locked,
        applications,
        stray: status.stray.clone(),
    }
}

/// Case-insensitive app filter: empty means "show everything", otherwise the
/// name or the kind label must contain the needle.
fn app_matches(app: &AppRow, needle: &str) -> bool {
    needle.is_empty()
        || app.name.to_ascii_lowercase().contains(needle)
        || app.kind.label().to_ascii_lowercase().contains(needle)
}

/// Turn a raw load failure into guidance. A missing workspace is the common
/// case on first launch from Finder or Explorer, so it gets a clear message
/// instead of the OS wording (which is localized and, before the bundled CJK
/// font, rendered as tofu boxes).
fn friendly_error(dir: &str, error: &str) -> String {
    let missing = error.contains("No such file or directory")
        || error.contains("os error 2")
        || error.contains("cannot find")
        || error.contains("見つかりません");
    if missing {
        format!(
            "No workspace in '{dir}': pick a folder containing workspace.yaml, then press Open."
        )
    } else {
        error.to_owned()
    }
}

fn spawn_job(dir: PathBuf, job: Job, sender: mpsc::Sender<Outcome>) {
    thread::spawn(move || {
        let outcome = match job {
            Job::Refresh => match containers_ops::load_status(&dir) {
                Ok(status) => Outcome::Status(Ok(summarize(&status))),
                Err(error) => {
                    Outcome::Status(Err(friendly_error(&dir.display().to_string(), &error)))
                }
            },
            Job::Lock => Outcome::Done("lock".into(), containers_ops::lock(&dir)),
            Job::Apply => Outcome::Done("apply".into(), containers_ops::apply(&dir)),
            Job::Register(app) => {
                let label = format!("register {}", app.name.trim());
                Outcome::Done(label, containers_ops::register_application(&dir, &app))
            }
            Job::Run(application) => {
                let label = format!("run {application}");
                Outcome::Done(label, containers_ops::run_detached(&dir, &application))
            }
            Job::Stop(application) => {
                let label = format!("stop {application}");
                Outcome::Done(label, containers_ops::stop_application(&dir, &application))
            }
            Job::Logs(application) => {
                let text = containers_ops::fetch_logs(&dir, &application, 200);
                Outcome::Logs(application, text)
            }
        };
        let _ = sender.send(outcome);
    });
}

struct ContainersSection {
    dir: String,
    snapshot: Option<StatusSnapshot>,
    log_title: String,
    log_text: String,
    message: Option<Result<String, String>>,
    pending: usize,
    sender: mpsc::Sender<Outcome>,
    receiver: mpsc::Receiver<Outcome>,
    register_open: bool,
    reg_name: String,
    reg_mode: RegMode,
    reg_firefox: bool,
    reg_url: String,
    reg_image: String,
    reg_command: String,
    reg_port: String,
    reg_error: Option<String>,
    /// Case-insensitive filter for the app list (name or kind).
    filter: String,
    /// App whose logs are shown, so the panel can refresh itself.
    log_app: Option<String>,
    /// Last status poll, used for the periodic auto-refresh.
    last_refresh: Option<Instant>,
    /// Directory already written to the config, so polling does not rewrite it.
    saved_dir: Option<String>,
    /// Desktop app the user asked to start and then open: once the status poll
    /// reports it running, the viewer connects automatically.
    connect_when_running: Option<String>,
    /// When to give up waiting for that app to come up.
    connect_deadline: Option<Instant>,
}

impl ContainersSection {
    fn submit(&mut self, job: Job) {
        self.pending += 1;
        if matches!(job, Job::Refresh) {
            self.last_refresh = Some(Instant::now());
        }
        spawn_job(PathBuf::from(&self.dir), job, self.sender.clone());
    }

    /// Keep the list honest without a manual Refresh: poll the workspace while
    /// the Apps tab is visible and nothing else is running.
    fn auto_refresh_due(&self, active: bool) -> bool {
        active
            && self.pending == 0
            && self.snapshot.is_some()
            && self
                .last_refresh
                .map(|at| at.elapsed() >= Duration::from_secs(3))
                .unwrap_or(true)
    }

    fn drain(&mut self, config: Option<&Path>) {
        while let Ok(outcome) = self.receiver.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            match outcome {
                Outcome::Status(Ok(snapshot)) => {
                    self.snapshot = Some(snapshot);
                    // A successful poll clears only success notices; errors
                    // stay on screen until the user acts on them.
                    if matches!(self.message, Some(Ok(_)) | None) {
                        self.message = None;
                    }
                    self.save_dir(config);
                }
                Outcome::Status(Err(error)) => {
                    self.message = Some(Err(error));
                }
                Outcome::Done(label, result) => {
                    // The list may have changed; refresh after mutations.
                    if result.is_ok()
                        && (label.starts_with("run ")
                            || label.starts_with("stop ")
                            || label == "apply"
                            || label == "lock"
                            || label.starts_with("register "))
                    {
                        self.submit(Job::Refresh);
                    }
                    if result.is_err() {
                        if let Some(app) = label.strip_prefix("run ") {
                            if self.connect_when_running.as_deref() == Some(app) {
                                self.connect_when_running = None;
                                self.connect_deadline = None;
                            }
                        }
                    }
                    if result.is_ok() && label.starts_with("register ") {
                        self.register_open = false;
                        self.reg_name.clear();
                        self.reg_url.clear();
                        self.reg_image.clear();
                        self.reg_command.clear();
                        self.reg_error = None;
                    }
                    self.message = Some(result.map(|text| format!("{label}: {text}")));
                }
                Outcome::Logs(application, result) => match result {
                    Ok(text) => {
                        self.log_title = format!("logs: {application}");
                        self.log_text = text;
                        self.log_app = Some(application);
                        self.message = None;
                    }
                    Err(error) => self.message = Some(Err(error)),
                },
            }
        }
    }

    /// Remember the working directory for the next launch. A failure here
    /// must not hide the status itself.
    fn save_dir(&mut self, config: Option<&Path>) {
        let Some(config) = config else { return };
        if self.saved_dir.as_deref() == Some(self.dir.as_str()) {
            return;
        }
        // Remember the value either way: a failure is already warned about and
        // retrying every poll would rewrite the file for nothing.
        self.saved_dir = Some(self.dir.clone());
        if let Err(error) = endpoint::write_config(config, &[("containers_dir", &self.dir)]) {
            eprintln!(
                "velink: warning: cannot save containers_dir to {}: {error}",
                config.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Settings tab
// ---------------------------------------------------------------------------

struct SettingsSection {
    endpoint: String,
    auth: AuthConfig,
    theme: egui::ThemePreference,
    status: Option<Result<&'static str, String>>,
    /// Textual state of the stored OIDC token (never the token itself).
    token_status: String,
}

impl SettingsSection {
    fn load(text: &str) -> Self {
        Self {
            endpoint: endpoint::config_string(text, "endpoint").unwrap_or_default(),
            auth: AuthConfig::resolve(Some(text), None, None),
            theme: theme::preference_from_config(text),
            status: None,
            token_status: String::new(),
        }
    }

    /// Re-read the saved token so the settings tab shows whether a login is
    /// available and how long it lasts.
    fn refresh_token(&mut self, config: Option<&Path>) {
        self.token_status =
            match config.and_then(|config| auth::token_path_from(Some(config.to_path_buf()))) {
                Some(path) => auth::describe_saved_token(&path)
                    .unwrap_or_else(|error| format!("Saved login unreadable: {error}")),
                None => "No saved login".into(),
            };
    }

    fn save(&self, path: &Path) -> Result<String, String> {
        let url = endpoint::validate(self.endpoint.trim())
            .map_err(|error| format!("Invalid endpoint: {error}"))?;
        endpoint::write_config(
            path,
            &[
                ("endpoint", &url),
                ("issuer", self.auth.issuer.trim()),
                ("client_id", self.auth.client_id.trim()),
                ("scope", self.auth.scope.trim()),
                ("theme", theme::preference_key(self.theme)),
            ],
        )
        .map_err(|error| format!("Could not save {}: {error}", path.display()))?;
        Ok(url)
    }
}

fn delete_token(path: &Path) -> Result<&'static str, String> {
    match fs::remove_file(path) {
        Ok(()) => Ok("Saved token deleted."),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok("No saved token."),
        Err(error) => Err(format!("Could not delete {}: {error}", path.display())),
    }
}

// ---------------------------------------------------------------------------
// Browser window
// ---------------------------------------------------------------------------

struct BrowserWindow {
    page: BrowserPage,
    config: Option<PathBuf>,
    remote: RemoteSection,
    containers: ContainersSection,
    settings: SettingsSection,
    exit: Rc<RefCell<Option<BrowserExit>>>,
    /// Last title sent to the window manager, so it changes only on demand.
    window_title: String,
}

/// Split the command line the user typed into argv parts, honouring POSIX
/// quoting so `sh -c "echo hi"` keeps the quoted text as one argument.
/// `'...'` is literal, `"..."` understands `\"` and `\\`, and a backslash
/// outside quotes escapes the next character.
fn split_command(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => match chars.peek().copied() {
                Some(next @ ('"' | '\\')) => {
                    chars.next();
                    current.push(next);
                }
                _ => current.push(c),
            },
            Some(_) => current.push(c),
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    has_token = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                        has_token = true;
                    }
                }
                c if c.is_whitespace() => {
                    if has_token {
                        args.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                c => {
                    current.push(c);
                    has_token = true;
                }
            },
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

/// What the registration form is creating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegMode {
    /// Containerized desktop app, streamed over VNC (`vnc://`).
    Desktop,
    /// Browser-backed app that opens a URL.
    Web,
    /// Container without a display (terminal/service).
    Container,
}

/// Build a registration request from the form, with GUI-side checks for
/// empty fields. Deeper validation lives in `velink_env`.
fn build_registration(
    name: &str,
    mode: RegMode,
    firefox: bool,
    url: &str,
    image: &str,
    command: &str,
    port: &str,
) -> Result<NewApplication, String> {
    if name.trim().is_empty() {
        return Err("name must not be empty".into());
    }
    let kind = match mode {
        RegMode::Web => {
            if url.trim().is_empty() {
                return Err("URL must not be empty".into());
            }
            NewAppKind::Browser {
                browser: if firefox { "firefox" } else { "chromium" }.into(),
                url: url.trim().to_owned(),
            }
        }
        RegMode::Desktop | RegMode::Container => {
            if image.trim().is_empty() {
                return Err(
                    "image must not be empty (e.g. docker.io/library/debian:bookworm)".into(),
                );
            }
            if !image.contains('@') && !image.contains(':') {
                return Err(
                    "image needs a tag or digest (e.g. docker.io/library/debian:bookworm)".into(),
                );
            }
            let vnc_port = if mode == RegMode::Desktop {
                let parsed = if port.trim().is_empty() {
                    5900
                } else {
                    port.trim()
                        .parse::<u16>()
                        .map_err(|_| format!("port must be 1-65535, got {port:?}"))?
                };
                if parsed == 0 {
                    return Err("port must be 1-65535".into());
                }
                Some(parsed)
            } else {
                None
            };
            NewAppKind::Container {
                image: image.trim().to_owned(),
                command: split_command(command),
                vnc_port,
            }
        }
    };
    Ok(NewApplication {
        name: name.trim().to_owned(),
        kind,
    })
}

impl BrowserWindow {
    fn go(&mut self) {
        match self.page {
            BrowserPage::Containers => {
                self.containers.snapshot = None;
                self.containers.submit(Job::Refresh);
            }
            BrowserPage::Settings => self.save_settings(),
        }
    }

    /// Open the viewer for a "Start & Connect" app once the status poll
    /// reports it running. If the poll has settled and it still is not up,
    /// report that instead of waiting forever.
    fn maybe_connect_started_app(&mut self, ctx: &egui::Context, config: Option<&Path>) {
        let Some(name) = self.containers.connect_when_running.clone() else {
            return;
        };
        if self.containers.pending > 0 {
            return; // status poll in flight; decide on the next frame
        }
        let Some(app) = self
            .containers
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.applications.iter().find(|app| app.name == name))
        else {
            self.containers.connect_when_running = None;
            self.containers.connect_deadline = None;
            self.containers.message = Some(Err(format!("{name} disappeared from the workspace.")));
            return;
        };
        if app.state == "running" {
            self.containers.connect_when_running = None;
            self.containers.connect_deadline = None;
            match app.target.clone() {
                Some(target) => {
                    self.remote.endpoint = target;
                    self.remote.error = None;
                    self.remote.error_endpoint = None;
                    self.remote.connect(config, ctx, &self.exit);
                }
                None => {
                    self.containers.message = Some(Err(format!("{name} has no connect address.")));
                }
            }
            return;
        }
        // Not up yet: keep polling until the deadline instead of failing on the
        // first poll, which usually lands while the container is still pulling.
        if self
            .containers
            .connect_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.containers.connect_when_running = None;
            self.containers.connect_deadline = None;
            self.containers.message = Some(Err(format!(
                "{name} did not come up ({}); check Logs.",
                app.state
            )));
            return;
        }
        self.containers.submit(Job::Refresh);
    }

    /// Title bar doubles as a status line: several windows can be open at
    /// once (a viewer plus this one), so say which tab and workspace this is.
    fn update_window_title(&mut self, ctx: &egui::Context) {
        let title = match self.page {
            BrowserPage::Settings => "velink — Settings".to_owned(),
            BrowserPage::Containers => match &self.containers.snapshot {
                Some(snapshot) => format!("velink — Apps · {}", snapshot.workspace),
                None => "velink — Apps".to_owned(),
            },
        };
        if self.window_title != title {
            self.window_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    fn save_settings(&mut self) {
        let Some(config) = self.config.clone() else {
            self.settings.status = Some(Err("Cannot determine the config directory.".into()));
            return;
        };
        match self.settings.save(&config) {
            Ok(url) => {
                // Keep the connect panel in sync so Connect uses the saved endpoint.
                self.remote.endpoint = url;
                self.remote.error = None;
                self.remote.error_endpoint = None;
                self.settings.refresh_token(Some(config.as_path()));
                theme::set_preference(self.settings.theme);
                self.settings.status = Some(Ok("Saved."));
            }
            Err(error) => self.settings.status = Some(Err(error)),
        }
    }

    fn show_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (label, page) in [("Apps", BrowserPage::Containers), ("Settings", BrowserPage::Settings)] {
                let text = egui::RichText::new(label).size(14.0);
                if ui
                    .add_sized(
                        [110.0, 30.0],
                        egui::SelectableLabel::new(self.page == page, text),
                    )
                    .clicked()
                {
                    self.page = page;
                }
            }
        });
        ui.add_space(2.0);
    }

    /// The address bar means the workspace folder on Apps and the config
    /// location on Settings. The remote endpoint field lives with its own
    /// Connect panel below, so both can be edited on the same tab.
    fn show_address_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let (action_label, enter) = match self.page {
                BrowserPage::Containers => {
                    ui.label(egui::RichText::new("Folder").strong());
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut self.containers.dir)
                            .desired_width(ui.available_width() - 220.0)
                            .hint_text("/path/to/workspace (contains workspace.yaml)"),
                    );
                    let enter =
                        field.has_focus() && ui.input(|state| state.key_pressed(egui::Key::Enter));
                    if ui.button("Browse…").clicked() {
                        if let Some(folder) = pick_folder() {
                            self.containers.dir = folder;
                            self.containers.snapshot = None;
                            self.containers.submit(Job::Refresh);
                        }
                    }
                    ("Open", enter)
                }
                BrowserPage::Settings => {
                    let location = self
                        .config
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "(unknown)".to_owned());
                    ui.label(format!("Config: {location}"));
                    ("Save", false)
                }
            };
            let action = ui.add_sized(
                [96.0, 28.0],
                egui::Button::new(
                    egui::RichText::new(action_label)
                        .strong()
                        .color(egui::Color32::WHITE),
                )
                .fill(theme::ACCENT),
            );
            if action.clicked() || enter {
                self.go();
            }
        });
    }

    /// The connect panel: endpoint, password and recent addresses. It lives
    /// inside the Apps tab so connecting and managing apps are one view.
    fn show_remote(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(8.0);
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new("Connect to a remote desktop")
                        .strong()
                        .size(14.0),
                );
                ui.label(
                    egui::RichText::new("Enter an address, then Connect. The viewer opens in a separate window.")
                        .weak()
                        .size(12.5),
                );
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Address").strong().size(13.0));
                let address = ui.add(
                    egui::TextEdit::singleline(&mut self.remote.endpoint)
                        .desired_width(ui.available_width().min(520.0))
                        .hint_text("ws://host:port/vnc, wss://host/vnc or vnc://host[:port]"),
                );
                let address_enter =
                    address.has_focus() && ui.input(|state| state.key_pressed(egui::Key::Enter));
                ui.add_space(4.0);
                self.remote.sync_password_state(self.config.as_deref());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Password").strong().size(13.0));
                    ui.label(
                        egui::RichText::new(if self.remote.password_saved {
                            "· saved"
                        } else {
                            "· not saved"
                        })
                        .weak()
                        .size(12.0),
                    );
                    if self.remote.password_saved && ui.small_button("Forget").clicked() {
                        let config = self.config.clone();
                        self.remote.forget_password(config.as_deref());
                    }
                });
                ui.label(
                    egui::RichText::new("Only for vnc:// with auth; saved to the config on Connect.")
                        .weak()
                        .size(12.0),
                );
                let password_field = ui.add(
                    egui::TextEdit::singleline(&mut self.remote.password)
                        .password(true)
                        .hint_text("VNC password (optional)")
                        .desired_width(ui.available_width().min(420.0)),
                );
                let password_enter = password_field.has_focus()
                    && ui.input(|state| state.key_pressed(egui::Key::Enter));
                if !self.remote.endpoint.trim().is_empty()
                    && endpoint::validate(self.remote.endpoint.trim()).is_err()
                {
                    ui.label(
                        egui::RichText::new("This address looks invalid; Connect will reject it.")
                            .color(theme::WARNING)
                            .size(12.0),
                    );
                }
                ui.add_space(6.0);
                if theme::primary_button(ui, "Connect").clicked()
                    || password_enter
                    || address_enter
                {
                    let config = self.config.clone();
                    self.remote.connect(config.as_deref(), ctx, &self.exit);
                }
            });
        if !self.remote.recents.is_empty() {
            ui.add_space(8.0);
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new("Recent").strong().size(14.0));
                    ui.label(
                        egui::RichText::new("Click an address to connect right away.")
                            .weak()
                            .size(12.0),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        for recent in self.remote.recents.clone() {
                            if ui
                                .button(&recent)
                                .on_hover_text("Connect to this address")
                                .clicked()
                            {
                                self.remote.endpoint = recent;
                                self.remote.error = None;
                                let config = self.config.clone();
                                self.remote.connect(config.as_deref(), ui.ctx(), &self.exit);
                            }
                        }
                    });
                });
        }
        // Editing the address invalidates an error about a different host.
        if self.remote.error.is_some()
            && self.remote.error_endpoint.as_deref() != Some(self.remote.endpoint.trim())
        {
            self.remote.error = None;
            self.remote.error_endpoint = None;
        }
        if let Some(error) = self.remote.error.clone() {
            theme::message_banner(ui, &Some(Err(error)));
        }
    }

    fn show_register(&mut self, ui: &mut egui::Ui) {
        if !self.containers.register_open {
            return;
        }
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new("Register application").strong().size(14.0));
                ui.label(
                    egui::RichText::new("Writes applications/<name>.yaml and adds it to workspace.yaml. A desktop app is an image that runs a VNC server; Connect opens vnc://127.0.0.1:<port>.")
                        .weak()
                        .size(12.0),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.containers.reg_name)
                            .desired_width(200.0)
                            .hint_text("my-app"),
                    );
                    ui.selectable_value(&mut self.containers.reg_mode, RegMode::Desktop, "Desktop app (VNC)");
                    ui.selectable_value(&mut self.containers.reg_mode, RegMode::Web, "Web");
                    ui.selectable_value(&mut self.containers.reg_mode, RegMode::Container, "Container");
                });
                ui.add_space(4.0);
                if self.containers.reg_mode == RegMode::Web {
                    ui.horizontal(|ui| {
                        ui.label("Engine");
                        ui.selectable_value(&mut self.containers.reg_firefox, true, "Firefox");
                        ui.selectable_value(&mut self.containers.reg_firefox, false, "Chromium");
                    });
                    ui.horizontal(|ui| {
                        ui.label("URL");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.containers.reg_url)
                                .desired_width(ui.available_width().min(420.0))
                                .hint_text("https://example.com"),
                        );
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.label("Image");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.containers.reg_image)
                                .desired_width(ui.available_width().min(420.0))
                                .hint_text("docker.io/library/debian:bookworm"),
                        );
                    });
                    if self.containers.reg_mode == RegMode::Desktop {
                        ui.horizontal(|ui| {
                            ui.label("VNC port");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.containers.reg_port)
                                    .desired_width(80.0)
                                    .hint_text("5900"),
                            );
                            ui.label(
                                egui::RichText::new("published to 127.0.0.1; the image must serve VNC here")
                                    .weak()
                                    .size(11.5),
                            );
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label("Command");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.containers.reg_command)
                                .desired_width(ui.available_width().min(420.0))
                                .hint_text("optional, e.g. sh -c \"echo hi\""),
                        );
                        ui.label(
                            egui::RichText::new("Arguments are split like a shell: quotes group words.")
                                .weak()
                                .size(11.5),
                        );
                    });
                }
                if let Some(error) = &self.containers.reg_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let busy = self.containers.pending > 0;
                    if ui
                        .add_enabled(!busy, egui::Button::new("Register"))
                        .clicked()
                    {
                        match build_registration(
                            &self.containers.reg_name,
                            self.containers.reg_mode,
                            self.containers.reg_firefox,
                            &self.containers.reg_url,
                            &self.containers.reg_image,
                            &self.containers.reg_command,
                            &self.containers.reg_port,
                        ) {
                            Ok(app) => {
                                self.containers.reg_error = None;
                                self.containers.submit(Job::Register(app));
                            }
                            Err(error) => self.containers.reg_error = Some(error),
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        self.containers.register_open = false;
                        self.containers.reg_error = None;
                    }
                });
            });
        ui.add_space(4.0);
    }

    fn show_containers(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let busy = self.containers.pending > 0;
            if ui
                .add_enabled(!busy, egui::Button::new("⟳ Refresh"))
                .clicked()
            {
                self.containers.snapshot = None;
                self.containers.submit(Job::Refresh);
            }
            if ui.add_enabled(!busy, egui::Button::new("Lock")).clicked() {
                self.containers.submit(Job::Lock);
            }
            if ui.add_enabled(!busy, egui::Button::new("Apply")).clicked() {
                self.containers.submit(Job::Apply);
            }
            if ui
                .add_enabled(
                    !busy,
                    egui::SelectableLabel::new(self.containers.register_open, "＋ Register"),
                )
                .clicked()
            {
                self.containers.register_open = !self.containers.register_open;
                self.containers.reg_error = None;
            }
            if busy {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label(
                    egui::RichText::new(format!(
                        "working… ({} job{})",
                        self.containers.pending,
                        if self.containers.pending == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ))
                    .weak()
                    .size(12.5),
                );
            }
        });
        ui.add_space(4.0);
        self.show_register(ui);
        if let Some(snapshot) = self.containers.snapshot.clone() {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&snapshot.workspace).strong().size(15.0));
                theme::badge(
                    ui,
                    if snapshot.locked {
                        "locked"
                    } else {
                        "unlocked · run Lock"
                    },
                    if snapshot.locked {
                        theme::SUCCESS
                    } else {
                        theme::WARNING
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} app{}",
                            snapshot.applications.len(),
                            if snapshot.applications.len() == 1 {
                                ""
                            } else {
                                "s"
                            }
                        ))
                        .weak()
                        .size(12.0),
                    );
                });
            });
            ui.add_space(2.0);
            let busy = self.containers.pending > 0;
            if snapshot.applications.len() > 6 {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.containers.filter)
                            .hint_text("Filter apps by name or kind")
                            .desired_width(260.0),
                    );
                    if !self.containers.filter.is_empty() && ui.small_button("Clear").clicked() {
                        self.containers.filter.clear();
                    }
                });
                ui.add_space(2.0);
            }
            let needle = self.containers.filter.trim().to_ascii_lowercase();
            let visible: Vec<AppRow> = snapshot
                .applications
                .iter()
                .filter(|app| app_matches(app, &needle))
                .cloned()
                .collect();
            if visible.is_empty() && !needle.is_empty() {
                ui.label(
                    egui::RichText::new(format!("No app matches \"{}\"", self.containers.filter))
                        .weak()
                        .size(12.5),
                );
            }
            egui::ScrollArea::vertical()
                .max_height(300.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    egui::Grid::new("containers_grid")
                        .num_columns(5)
                        .spacing([12.0, 6.0])
                        .striped(true)
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new("App").strong().size(12.5));
                            ui.label(egui::RichText::new("Kind").strong().size(12.5));
                            ui.label(egui::RichText::new("State").strong().size(12.5));
                            ui.label(egui::RichText::new("Run").strong().size(12.5));
                            ui.label(egui::RichText::new("Manage").strong().size(12.5));
                            ui.end_row();
                            for app in &visible {
                                ui.vertical(|ui| {
                                    let mut details = format!("runtime: {}", app.runtime);
                                    if let Some(target) = &app.target {
                                        details.push_str(&format!("\ntarget: {target}"));
                                    }
                                    ui.label(egui::RichText::new(&app.name).strong())
                                        .on_hover_text(details);
                                    ui.label(egui::RichText::new(&app.runtime).weak().size(11.0));
                                });
                                ui.horizontal(|ui| {
                                    theme::dot(ui, app.kind.color());
                                    ui.label(
                                        egui::RichText::new(app.kind.label()).weak().size(12.0),
                                    );
                                });
                                ui.label(
                                    egui::RichText::new(&app.state)
                                        .color(theme::state_color(&app.state))
                                        .strong()
                                        .size(12.5),
                                );
                                ui.horizontal(|ui| {
                                    if ui.add_enabled(!busy, egui::Button::new("Run")).clicked() {
                                        self.containers.submit(Job::Run(app.name.clone()));
                                    }
                                    // Only desktop apps are reachable with the
                                    // viewer; a web app's URL is not a VNC
                                    // endpoint, so it gets Open instead.
                                    if app.kind == AppKind::Desktop {
                                        if let Some(target) = &app.target {
                                            let running = app.state == "running";
                                            let label = if running {
                                                "Connect"
                                            } else {
                                                "Start & Connect"
                                            };
                                            if ui
                                                .add_enabled(!busy, egui::Button::new(label))
                                                .on_hover_text(if running {
                                                    "Open this desktop app"
                                                } else {
                                                    "Start it, then open the viewer once it is up"
                                                })
                                                .clicked()
                                            {
                                                let config = self.config.clone();
                                                if running {
                                                    self.remote.endpoint = target.clone();
                                                    self.remote.error = None;
                                                    self.remote.connect(
                                                        config.as_deref(),
                                                        ui.ctx(),
                                                        &self.exit,
                                                    );
                                                } else {
                                                    // Start first; `update` connects
                                                    // once the poll says it is running.
                                                    self.containers
                                                        .submit(Job::Run(app.name.clone()));
                                                    self.containers.connect_when_running =
                                                        Some(app.name.clone());
                                                    self.containers.connect_deadline = Some(
                                                        Instant::now() + Duration::from_secs(45),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    if app.kind == AppKind::Web {
                                        if let Some(target) = &app.target {
                                            if ui
                                                .add_enabled(!busy, egui::Button::new("Open"))
                                                .on_hover_text("Open this URL in a browser")
                                                .clicked()
                                                && webbrowser::open(target).is_err()
                                            {
                                                self.containers.message =
                                                    Some(Err(format!("Could not open {target}")));
                                            }
                                        }
                                    }
                                });
                                ui.horizontal(|ui| {
                                    if app.is_container {
                                        if ui
                                            .add_enabled(!busy, egui::Button::new("Stop"))
                                            .clicked()
                                        {
                                            self.containers.submit(Job::Stop(app.name.clone()));
                                        }
                                        if ui.small_button("Logs").clicked() {
                                            self.containers.submit(Job::Logs(app.name.clone()));
                                        }
                                    } else {
                                        ui.label(egui::RichText::new("—").weak());
                                    }
                                });
                                ui.end_row();
                                for running in &app.running {
                                    ui.label(egui::RichText::new("└").weak().size(11.5));
                                    ui.label(egui::RichText::new(running).monospace().size(11.5));
                                    ui.label("");
                                    ui.label("");
                                    ui.label("");
                                    ui.end_row();
                                }
                            }
                        });
                });
            if !snapshot.stray.is_empty() {
                ui.add_space(6.0);
                egui::Frame::NONE
                    .stroke(egui::Stroke::new(1.0_f32, theme::WARNING))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Stray containers: {}",
                                snapshot.stray.join(", ")
                            ))
                            .color(theme::WARNING)
                            .size(12.5),
                        );
                    });
            }
        } else if self.containers.pending == 0 {
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("No workspace loaded")
                                .strong()
                                .size(14.0),
                        );
                        ui.label(
                            egui::RichText::new(
                                "Enter the folder containing workspace.yaml above and press Open.",
                            )
                            .weak()
                            .size(12.5),
                        );
                    });
                });
        }
        if !self.containers.log_text.is_empty() {
            ui.add_space(8.0);
            let title = self.containers.log_title.clone();
            egui::CollapsingHeader::new(egui::RichText::new(title).strong())
                .default_open(true)
                .show(ui, |ui| {
                    let busy = self.containers.pending > 0;
                    ui.horizontal(|ui| {
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(self.containers.log_text.clone());
                            self.containers.message = Some(Ok("Logs copied to clipboard.".into()));
                        }
                        if ui
                            .add_enabled(
                                !busy && self.containers.log_app.is_some(),
                                egui::Button::new("Refresh").small(),
                            )
                            .clicked()
                        {
                            if let Some(app) = self.containers.log_app.clone() {
                                self.containers.submit(Job::Logs(app));
                            }
                        }
                        if ui.small_button("Close").clicked() {
                            self.containers.log_text.clear();
                            self.containers.log_app = None;
                        }
                        ui.label(
                            egui::RichText::new(format!(
                                "{} line{}",
                                self.containers.log_text.lines().count(),
                                if self.containers.log_text.lines().count() == 1 {
                                    ""
                                } else {
                                    "s"
                                }
                            ))
                            .weak()
                            .size(11.5),
                        );
                    });
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.containers.log_text)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(10)
                                    .font(egui::TextStyle::Monospace),
                            );
                        });
                });
        }
        theme::message_banner(ui, &self.containers.message);
    }

    fn settings_field(
        ui: &mut egui::Ui,
        label: &str,
        hint: &str,
        value: &mut String,
        placeholder: &str,
    ) {
        ui.label(egui::RichText::new(label).strong().size(13.0));
        ui.label(egui::RichText::new(hint).weak().size(12.0));
        ui.add(
            egui::TextEdit::singleline(value)
                .hint_text(placeholder)
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);
    }

    fn show_settings(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.label(egui::RichText::new("Appearance").strong().size(14.0));
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Theme").strong().size(13.0));
                for (label, value) in [
                    ("System", egui::ThemePreference::System),
                    ("Light", egui::ThemePreference::Light),
                    ("Dark", egui::ThemePreference::Dark),
                ] {
                    if ui
                        .selectable_value(&mut self.settings.theme, value, label)
                        .changed()
                    {
                        // Apply immediately; Save only persists it to disk.
                        theme::set_preference(self.settings.theme);
                    }
                }
            });
            ui.label(
                egui::RichText::new("Saved when you press Save.")
                    .weak()
                    .size(12.0),
            );
            ui.add_space(8.0);
            ui.label(egui::RichText::new("Connection").strong().size(14.0));
            ui.add_space(2.0);
            Self::settings_field(
                ui,
                "Endpoint",
                "ws://host:port/vnc, wss://host/vnc or vnc://host[:port]",
                &mut self.settings.endpoint,
                "wss://example.org/vnc",
            );
            if !self.settings.endpoint.trim().is_empty()
                && endpoint::validate(self.settings.endpoint.trim()).is_err()
            {
                ui.label(
                    egui::RichText::new("This endpoint looks invalid; Save will reject it.")
                        .color(theme::WARNING)
                        .size(12.0),
                );
            }
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("Authentication (wss only)")
                    .strong()
                    .size(14.0),
            );
            ui.label(
                egui::RichText::new(
                    "Device login in the browser. ws:// and vnc:// stay unauthenticated.",
                )
                .weak()
                .size(12.0),
            );
            ui.add_space(2.0);
            Self::settings_field(
                ui,
                "Issuer",
                "Keycloak realm base URL",
                &mut self.settings.auth.issuer,
                auth::DEFAULT_ISSUER,
            );
            Self::settings_field(
                ui,
                "Client ID",
                "OIDC client for this desktop app",
                &mut self.settings.auth.client_id,
                auth::DEFAULT_CLIENT_ID,
            );
            Self::settings_field(
                ui,
                "Scope",
                "Space-separated OAuth scopes",
                &mut self.settings.auth.scope,
                "openid offline_access",
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Saved login").strong().size(13.0));
                ui.label(
                    egui::RichText::new(&self.settings.token_status)
                        .weak()
                        .size(12.5),
                );
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if theme::primary_button(ui, "Save").clicked() {
                    self.save_settings();
                }
                if ui
                    .add_sized([150.0, 30.0], egui::Button::new("Delete saved token"))
                    .clicked()
                {
                    let status = match self
                        .config
                        .clone()
                        .and_then(|config| auth::token_path_from(Some(config)))
                    {
                        Some(token) => delete_token(&token),
                        None => Err("Cannot determine the config directory.".into()),
                    };
                    self.settings.status = Some(status);
                    let config = self.config.clone();
                    self.settings.refresh_token(config.as_deref());
                }
            });
            let status = self
                .settings
                .status
                .clone()
                .map(|result| result.map(|message| message.to_owned()));
            theme::message_banner(ui, &status);
        });
    }
}

impl eframe::App for BrowserWindow {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        theme::apply(ctx);
        // Esc closes the window unless a text field is being edited, so it does
        // not fight the field's own Escape (which cancels editing).
        if !ctx.wants_keyboard_input() && ctx.input(|state| state.key_pressed(egui::Key::Escape)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // Tab switching and refresh are global shortcuts, but a text field in
        // the middle of an edit keeps them (Ctrl+1 in a URL bar must not jump
        // to another tab).
        if ctx.input(|state| state.modifiers.ctrl) && !ctx.wants_keyboard_input() {
            for (key, page) in [
                (egui::Key::Num1, BrowserPage::Containers),
                (egui::Key::Num2, BrowserPage::Settings),
            ] {
                if ctx.input(|state| state.key_pressed(key)) {
                    self.page = page;
                }
            }
            if ctx.input(|state| state.key_pressed(egui::Key::R))
                && self.page == BrowserPage::Containers
            {
                self.containers.snapshot = None;
                self.containers.submit(Job::Refresh);
            }
        }
        let config = self.config.clone();
        self.containers.drain(config.as_deref());
        if self
            .containers
            .auto_refresh_due(self.page == BrowserPage::Containers)
        {
            self.containers.submit(Job::Refresh);
        }
        self.maybe_connect_started_app(ctx, config.as_deref());
        self.update_window_title(ctx);
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if self.containers.pending > 0 {
                    ui.spinner();
                    ui.label("working…");
                } else {
                    let status = match self.page {
                        BrowserPage::Containers => match &self.containers.snapshot {
                            Some(snapshot) => {
                                let count = snapshot.applications.len();
                                format!(
                                    "{} · {} app{}{} · Ctrl+R refreshes",
                                    snapshot.workspace,
                                    count,
                                    if count == 1 { "" } else { "s" },
                                    if snapshot.locked {
                                        " · locked"
                                    } else {
                                        " · unlocked (run Lock)"
                                    }
                                )
                            }
                            None => "Apps: pick a workspace folder, then Run or Connect. (Ctrl+1/2 switches tabs)".to_owned(),
                        },
                        BrowserPage::Settings => "Settings: saved to the config file.".to_owned(),
                    };
                    ui.label(egui::RichText::new(status).weak());
                }
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            theme::header(
                ui,
                "velink",
                "Remote desktops and containerized apps in one place",
            );
            self.show_tabs(ui);
            ui.separator();
            self.show_address_bar(ui);
            ui.separator();
            match self.page {
                BrowserPage::Containers => {
                    self.show_remote(ui, ctx);
                    ui.separator();
                    self.show_containers(ui);
                }
                BrowserPage::Settings => self.show_settings(ui),
            }
        });
        if self.containers.pending > 0 {
            ctx.request_repaint();
        }
    }
}

/// Native folder picker without new dependencies: AppleScript on macOS,
/// PowerShell on Windows, zenity/kdialog on Linux. Returns `None` when
/// unavailable or cancelled.
fn pick_folder() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Choose a velink workspace folder\")",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!path.is_empty()).then_some(path)
    }
    #[cfg(target_os = "windows")]
    {
        // `-Sta` is required by the WinForms dialog; UTF-8 output keeps
        // non-ASCII paths (Japanese user names) intact.
        let script = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
            Add-Type -AssemblyName System.Windows.Forms; \
            $dialog = New-Object System.Windows.Forms.FolderBrowserDialog; \
            $dialog.Description = 'velink workspace folder'; \
            if ($dialog.ShowDialog() -eq 'OK') { $dialog.SelectedPath }";
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Sta", "-Command", script])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!path.is_empty()).then_some(path)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let candidates: &[(&str, &[&str])] = &[
            ("zenity", &["--file-selection", "--directory"]),
            ("kdialog", &["--getexistingdirectory"]),
        ];
        for (bin, args) in candidates {
            let Ok(output) = std::process::Command::new(bin).args(*args).output() else {
                continue;
            };
            if output.status.success() {
                let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !path.is_empty() {
                    return Some(path);
                }
            }
        }
        None
    }
}

fn home_dir() -> Option<String> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .filter(|value| !value.is_empty())
}

/// Open the browser window. `initial_dir` wins, then the saved
/// `containers_dir` config value, then the home directory. `remote_error`
/// presets the connect-panel error banner (used when a viewer connection
/// fails so the failure is visible instead of exiting silently).
pub fn open(
    config: Option<PathBuf>,
    page: BrowserPage,
    initial_dir: Option<String>,
    remote_error: Option<String>,
) -> Result<BrowserExit, String> {
    let text = config
        .as_deref()
        .map(endpoint::read_config)
        .transpose()
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    theme::set_preference(theme::preference_from_config(&text));
    let dir = initial_dir
        .or_else(|| endpoint::config_string(&text, "containers_dir"))
        .or_else(home_dir)
        .unwrap_or_else(|| ".".to_owned());
    let (sender, receiver) = mpsc::channel();
    let exit: Rc<RefCell<Option<BrowserExit>>> = Rc::new(RefCell::new(None));
    let saved_endpoint = endpoint::config_string(&text, "endpoint").unwrap_or_default();
    let error_endpoint = remote_error
        .is_some()
        .then(|| saved_endpoint.trim().to_owned());
    let mut window = BrowserWindow {
        page,
        config: config.clone(),
        remote: RemoteSection {
            endpoint: saved_endpoint,
            password: String::new(),
            password_saved: false,
            password_endpoint: None,
            recents: endpoint::recent_endpoints(&text),
            error: remote_error,
            error_endpoint,
        },
        containers: ContainersSection {
            dir,
            snapshot: None,
            log_title: String::new(),
            log_text: String::new(),
            message: None,
            pending: 0,
            sender,
            receiver,
            register_open: false,
            reg_name: String::new(),
            reg_mode: RegMode::Desktop,
            reg_firefox: true,
            reg_url: String::new(),
            reg_image: String::new(),
            reg_command: String::new(),
            reg_port: "5900".into(),
            reg_error: None,
            filter: String::new(),
            log_app: None,
            last_refresh: None,
            saved_dir: endpoint::config_string(&text, "containers_dir"),
            connect_when_running: None,
            connect_deadline: None,
        },
        window_title: "velink".to_owned(),
        settings: {
            let mut settings = SettingsSection::load(&text);
            settings.refresh_token(config.as_deref());
            settings
        },
        exit: Rc::clone(&exit),
    };
    window.containers.submit(Job::Refresh);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 640.0])
            .with_min_inner_size([640.0, 440.0]),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native("velink", options, Box::new(|_| Ok(Box::new(window))))
        .map_err(|error| error.to_string())?;
    // run_native only returns after the window closes; without an explicit
    // Connect the user simply closed it.
    Ok(exit.borrow_mut().take().unwrap_or(BrowserExit::Closed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(
        name: &str,
        runtime: &str,
        drifted: bool,
        running: Vec<String>,
        known: bool,
    ) -> AppStatus {
        AppStatus {
            name: name.into(),
            runtime: runtime.into(),
            browser: None,
            gui: false,
            remote: None,
            display_mode: "window".into(),
            target: None,
            drifted,
            running,
            running_known: known,
        }
    }

    fn status(apps: Vec<AppStatus>) -> ContainersStatus {
        ContainersStatus {
            workspace: "ws".into(),
            locked: true,
            applications: apps,
            stray: Vec::new(),
        }
    }

    #[test]
    fn summarize_mirrors_cli_status_states() {
        let snapshot = summarize(&status(vec![
            app(
                "editor",
                "local-container",
                false,
                vec!["velink-editor-1 (abc)".into()],
                true,
            ),
            app("idle", "local-container", false, Vec::new(), true),
            app("browser", "local-native", false, Vec::new(), true),
            app("drifted", "local-container", true, Vec::new(), true),
            app("nocli", "local-container", false, Vec::new(), false),
        ]));
        let state = |name: &str| {
            snapshot
                .applications
                .iter()
                .find(|app| app.name == name)
                .unwrap()
                .state
                .clone()
        };
        assert_eq!(state("editor"), "running");
        assert_eq!(state("idle"), "stopped");
        assert_eq!(state("browser"), "ok");
        assert_eq!(state("drifted"), "drifted");
        assert_eq!(state("nocli"), "unknown (no container CLI)");
    }

    #[test]
    fn only_vnc_displays_are_desktop_apps() {
        let mut terminal = app("term", "local-container", false, Vec::new(), true);
        terminal.display_mode = "window".into();
        let mut desktop = app("desk", "local-container", false, Vec::new(), true);
        desktop.display_mode = "vnc".into();
        desktop.target = Some("vnc://127.0.0.1:5901".into());
        let snapshot = summarize(&status(vec![terminal, desktop]));
        let kind = |name: &str| {
            snapshot
                .applications
                .iter()
                .find(|app| app.name == name)
                .unwrap()
                .kind
        };
        assert_eq!(kind("term"), AppKind::Container);
        assert_eq!(kind("desk"), AppKind::Desktop);
    }

    #[test]
    fn collect_status_reads_a_real_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("applications")).unwrap();
        std::fs::write(
            root.join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: gui\nspec:\n  applications:\n    - ref: applications/term.yaml\n",
        )
        .unwrap();
        std::fs::write(
            root.join("applications/term.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: term\nspec:\n  runtime:\n    placement: local-native\n  browser: firefox\n  url: https://example.com\n",
        )
        .unwrap();
        let snapshot = summarize(&containers_ops::load_status(root).unwrap());
        assert_eq!(snapshot.workspace, "gui");
        assert!(!snapshot.locked);
        assert_eq!(snapshot.applications.len(), 1);
        assert_eq!(snapshot.applications[0].state, "ok");
        containers_ops::lock(root).unwrap();
        let snapshot = summarize(&containers_ops::load_status(root).unwrap());
        assert!(snapshot.locked);
    }

    #[test]
    fn registration_form_builds_valid_requests() {
        assert_eq!(
            split_command("  /bin/sh   -c 'echo hi' "),
            vec!["/bin/sh", "-c", "echo hi"]
        );
        let app = build_registration(
            "docs",
            RegMode::Web,
            true,
            "https://example.org",
            "",
            "",
            "",
        )
        .unwrap();
        assert_eq!(
            app,
            NewApplication {
                name: "docs".into(),
                kind: NewAppKind::Browser {
                    browser: "firefox".into(),
                    url: "https://example.org".into(),
                },
            }
        );
        // Desktop apps publish their VNC port; containers have none.
        let app = build_registration(
            "desk",
            RegMode::Desktop,
            true,
            "",
            "docker.io/library/debian:bookworm",
            "x11vnc -forever",
            "5901",
        )
        .unwrap();
        assert_eq!(
            app,
            NewApplication {
                name: "desk".into(),
                kind: NewAppKind::Container {
                    image: "docker.io/library/debian:bookworm".into(),
                    command: vec!["x11vnc".into(), "-forever".into()],
                    vnc_port: Some(5901),
                },
            }
        );
        let app = build_registration(
            "job",
            RegMode::Container,
            true,
            "",
            "docker.io/library/alpine:3.20",
            "/bin/sh",
            "",
        )
        .unwrap();
        assert_eq!(
            app.kind,
            NewAppKind::Container {
                image: "docker.io/library/alpine:3.20".into(),
                command: vec!["/bin/sh".into()],
                vnc_port: None,
            }
        );
        assert!(
            build_registration("", RegMode::Web, true, "https://example.org", "", "", "").is_err()
        );
        assert!(build_registration("docs", RegMode::Web, true, "", "", "", "").is_err());
        assert!(build_registration("job", RegMode::Container, true, "", "", "", "").is_err());
        // Images must be tagged or pinned, and desktop ports must parse.
        assert!(build_registration("job", RegMode::Container, true, "", "alpine", "", "").is_err());
        assert!(
            build_registration(
                "desk",
                RegMode::Desktop,
                true,
                "",
                "docker.io/library/debian:bookworm",
                "",
                "0"
            )
            .is_err()
        );
    }

    #[test]
    fn command_split_respects_quotes_and_escapes() {
        // Plain tokens collapse runs of whitespace.
        assert_eq!(
            split_command("x11vnc  -forever   -shared"),
            vec!["x11vnc", "-forever", "-shared"]
        );
        // Double quotes keep spaces and support escaped quotes/backslashes.
        assert_eq!(
            split_command(r#"sh -c "echo \"hi there\"""#),
            vec!["sh", "-c", "echo \"hi there\""]
        );
        // Single quotes are literal (no escape processing).
        assert_eq!(split_command("a 'b \\n c'"), vec!["a", "b \\n c"]);
        // Backslash escapes a space outside quotes.
        assert_eq!(split_command(r"one\ two"), vec!["one two"]);
        // Empty quoted argument is kept, empty input is nothing.
        assert_eq!(split_command("cmd '' "), vec!["cmd", ""]);
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn app_filter_matches_name_and_kind() {
        let row = |name: &str, kind: AppKind| AppRow {
            name: name.into(),
            runtime: "local-container".into(),
            kind,
            state: "ok".into(),
            running: Vec::new(),
            is_container: true,
            target: None,
        };
        let desk = row("devbox", AppKind::Desktop);
        let web = row("Docs", AppKind::Web);
        assert!(app_matches(&desk, ""));
        assert!(app_matches(&desk, "dev"));
        assert!(app_matches(&desk, "desktop"));
        assert!(app_matches(&web, "docs"));
        assert!(app_matches(&web, "web"));
        assert!(!app_matches(&web, "devbox"));
        assert!(!app_matches(&desk, "terminal"));
    }

    #[test]
    fn missing_folder_suggests_a_workspace() {
        let error = friendly_error("/home/user", "No such file or directory (os error 2)");
        assert!(error.contains("/home/user"));
        assert!(error.contains("workspace.yaml"));
        // Windows localizes the message; the error code is stable.
        let error = friendly_error(
            "C:\\Users\\kigaw",
            "指定されたファイルが見つかりません。 (os error 2)",
        );
        assert!(error.contains("workspace.yaml"));
        assert_eq!(friendly_error(".", "broken pipe"), "broken pipe");
    }

    #[test]
    fn loads_defaults_and_round_trips_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let settings = SettingsSection::load("");
        assert_eq!(settings.endpoint, "");
        assert_eq!(settings.auth.issuer, auth::DEFAULT_ISSUER);
        assert_eq!(settings.auth.client_id, auth::DEFAULT_CLIENT_ID);
        assert_eq!(settings.auth.scope, "openid offline_access");

        fs::write(&path, "# keep\nother = \"value\"\n").unwrap();
        let mut settings = SettingsSection::load("# keep\nother = \"value\"\n");
        settings.endpoint = " wss://example.org/vnc ".into();
        settings.auth.issuer = "https://example.org/realms/test".into();
        settings.auth.client_id = "other-client".into();
        settings.auth.scope = "openid".into();
        settings.theme = egui::ThemePreference::Dark;
        assert_eq!(settings.save(&path).unwrap(), "wss://example.org/vnc");

        let saved = fs::read_to_string(&path).unwrap();
        let reloaded = SettingsSection::load(&saved);
        assert_eq!(reloaded.endpoint, "wss://example.org/vnc");
        assert_eq!(reloaded.auth, settings.auth);
        assert_eq!(reloaded.theme, egui::ThemePreference::Dark);
        assert!(saved.starts_with("# keep\nother = \"value\"\n"));
    }

    #[test]
    fn invalid_settings_do_not_modify_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let saved = "endpoint = \"ws://example.org/vnc\"\n";
        fs::write(&path, saved).unwrap();
        let mut settings = SettingsSection::load(saved);

        settings.endpoint = "https://example.org/vnc".into();
        assert!(
            settings
                .save(&path)
                .unwrap_err()
                .contains("remote endpoint")
        );
        settings.endpoint = "ws:///vnc".into();
        assert!(
            settings
                .save(&path)
                .unwrap_err()
                .contains("Invalid endpoint")
        );
        settings.endpoint = "ws://example.org/vnc".into();
        settings.auth.scope = "openid\nclient_id = \"bad\"".into();
        assert!(settings.save(&path).unwrap_err().contains("scope"));
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    }

    #[test]
    fn deletes_saved_token_and_reports_absence_or_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token.json");
        assert_eq!(delete_token(&path).unwrap(), "No saved token.");
        fs::write(&path, "{}").unwrap();
        assert_eq!(delete_token(&path).unwrap(), "Saved token deleted.");
        assert!(!path.exists());
        fs::create_dir(&path).unwrap();
        assert!(delete_token(&path).is_err());
    }
}
