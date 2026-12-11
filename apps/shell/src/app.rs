//! Velink Shell: tabs, workspaces, split view and the command palette.
//!
//! Phase 1 keeps the shell independent of the runtime adapters. Content is an
//! internal page until the compositor and web engine land; the model, layout
//! and input rules are the parts that later phases plug into.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::{
    self, Align2, Button, Color32, CornerRadius, Event, Frame, Id, Key, Label, Margin, Modifiers,
    MouseWheelUnit, Order, PointerButton, Pos2, Rect, RichText, Sense, Stroke, TextEdit, Ui,
    UiBuilder, ViewportCommand, WidgetInfo, WidgetType, pos2, vec2,
};
use velink_core::{
    BrowserKind, ContentId, ContentTarget, EnvironmentRef, LaunchRequestId, ManagedWindowId,
    RuntimeInstanceId, SplitAxis, SurfaceId, Tab, TabId, Workspace, WorkspaceId, WorkspaceSet,
};
use velink_term::{
    Color as TermColor, CursorShape as TermCursorShape, MouseMode, Parser as VtParser, PtySession,
    PtySize, Screen as TermScreen, SearchMatch as TermSearchMatch, encode_mouse,
};

use crate::audit::AuditLog;
use crate::bookmarks::{self, Bookmarks};
use crate::browser::BrowserSession;
use crate::commands::{self, Action, Palette, PaletteItem, PaletteMode};
use crate::history::{self, History};
use crate::keymap;
use crate::layout;
use crate::navigation::{self, START_URL, SearchEngine};
use crate::session;
use crate::settings::{self, Settings, Theme};
use crate::shortcuts;
use crate::theme;
use crate::typing;
use velink_runtime::{ContainerRuntime, LaunchSpec};

struct Toast {
    text: String,
    until: f64,
}

struct TextureEntry {
    generation: u64,
    size: (u32, u32),
    texture: egui::TextureHandle,
    /// Last time this texture was drawn or updated, for budget eviction.
    last_used: f64,
}

/// Total pixels kept in window textures (~128 MiB at 4 bytes per pixel).
const TEXTURE_BUDGET_PIXELS: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug)]
struct PopupInfo {
    id: u64,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    grabbed: bool,
}

struct DialogInfo {
    id: u64,
    modal: bool,
}

struct ClosedTab {
    tab: Tab,
    workspace: WorkspaceId,
    index: usize,
}

/// Where a terminal tab reads and writes.
enum TerminalBackend {
    /// A local process on a PTY.
    Local(PtySession),
    /// An exkes runtime relayed through the terminal gateway.
    Remote(velink_runtime::TerminalConnection),
}

/// Live state for one terminal tab: the backend, the incremental VT parser
/// and the screen model. Dropped when the tab closes; a local child is
/// terminated with it and a remote session is closed politely.
struct TerminalState {
    backend: TerminalBackend,
    parser: VtParser,
    screen: TermScreen,
    /// Uncommitted IME composition, drawn at the cursor while composing.
    preedit: String,
    /// Set once a remote session reported exit/close.
    finished: bool,
    /// Last focus state sent to the application (`None` until it first
    /// changes while DECSET 1004 is on).
    focus_reported: Option<bool>,
    /// Text selection anchor (drag start), in visible (row, col) cells.
    /// Only while the application doesn't want the mouse; mouse-reporting
    /// apps get every drag instead.
    sel_anchor: Option<(usize, usize)>,
    /// Current selection end, in visible (row, col) cells.
    sel_end: Option<(usize, usize)>,
    /// Whether a selection drag is in flight.
    sel_dragging: bool,
    /// Quick-find state (Ctrl+Shift+F). `None` while closed.
    find: Option<FindState>,
    /// egui time until which the visual bell flashes. 0 means quiet.
    bell_until: f64,
    /// Font zoom multiplier (Ctrl+plus/minus/0). 1.0 is the default.
    font_scale: f32,
}

/// Quick-find state for a terminal tab: the query, its buffer-space
/// hits in order, and which hit is current.
struct FindState {
    query: String,
    matches: Vec<TermSearchMatch>,
    current: usize,
}

impl TerminalState {
    fn read(&mut self) -> Vec<u8> {
        match &mut self.backend {
            TerminalBackend::Local(pty) => pty.read().unwrap_or_default(),
            TerminalBackend::Remote(connection) => {
                let mut bytes = Vec::new();
                while let Ok(Some(event)) = connection.try_next() {
                    match event {
                        velink_runtime::TerminalEvent::Output(data) => {
                            bytes.extend_from_slice(data.as_bytes())
                        }
                        velink_runtime::TerminalEvent::Exit(_) => {
                            self.finished = true;
                            break;
                        }
                        velink_runtime::TerminalEvent::Error(message) => {
                            bytes.extend_from_slice(message.as_bytes());
                            bytes.extend_from_slice(b"\r\n");
                            self.finished = true;
                            break;
                        }
                        velink_runtime::TerminalEvent::Closed(_) => {
                            self.finished = true;
                            break;
                        }
                    }
                }
                bytes
            }
        }
    }

    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match &mut self.backend {
            TerminalBackend::Local(pty) => pty.write(bytes),
            TerminalBackend::Remote(connection) => connection
                .send_input(&String::from_utf8_lossy(bytes))
                .map_err(std::io::Error::other),
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        match &mut self.backend {
            TerminalBackend::Local(pty) => {
                let _ = pty.resize(PtySize::new(cols, rows));
            }
            TerminalBackend::Remote(connection) => {
                let _ = connection.resize(cols, rows);
            }
        }
    }

    /// Whether the tab is done: a local child exited, or a remote session
    /// reported exit/close.
    fn exited(&mut self) -> bool {
        match &mut self.backend {
            TerminalBackend::Local(pty) => matches!(pty.try_wait(), Ok(Some(_))),
            TerminalBackend::Remote(_) => self.finished,
        }
    }
}

impl Drop for TerminalState {
    /// Closing a suspended terminal must not leave its tree frozen: a stopped
    /// child ignores `SIGTERM`, so run it again before the PTY is dropped.
    ///
    /// Only a child that is still running is thawed: once `try_wait` has
    /// reaped it the pid may belong to someone else.
    fn drop(&mut self) {
        let running = match &mut self.backend {
            TerminalBackend::Local(pty) => matches!(pty.try_wait(), Ok(None)),
            TerminalBackend::Remote(_) => false,
        };
        if !running {
            return;
        }
        if let TerminalBackend::Local(pty) = &self.backend {
            let _ = velink_runtime::resume_pid(pty.pid());
        }
    }
}

struct PopupView {
    texture: egui::TextureId,
    offset: (i32, i32),
    size: (u32, u32),
}

struct DialogView {
    texture: egui::TextureId,
    size: (u32, u32),
    modal: bool,
    popups: Vec<PopupView>,
}

enum PaneContent {
    Internal {
        url: String,
    },
    External {
        url: String,
        texture: Option<egui::TextureId>,
        size: (u32, u32),
        closed: bool,
        popups: Vec<PopupView>,
        dialogs: Vec<DialogView>,
        browser: Option<BrowserKind>,
        environment_app: bool,
    },
    Terminal {
        closed: bool,
    },
}

struct PaneView {
    tab_id: TabId,
    rect: Rect,
    title: String,
    content: PaneContent,
}

pub struct Shell {
    workspaces: WorkspaceSet,
    focused: Option<TabId>,
    next_tab_id: u64,
    next_content_id: u64,
    palette: Option<Palette>,
    chrome_open: bool,
    chrome_hold_until: f64,
    switcher_until: f64,
    show_security: bool,
    toast: Option<Toast>,
    now: f64,
    last_window_title: String,
    session: Option<BrowserSession>,
    textures: HashMap<u64, TextureEntry>,
    closed_tabs: HashSet<TabId>,
    /// Tabs whose application is currently frozen (SS-04). The mark is
    /// runtime-only: it never reaches stored titles, history or the session
    /// file, and it moves with the tab across workspaces.
    suspended_tabs: HashSet<TabId>,
    terminals: HashMap<TabId, TerminalState>,
    last_resize: HashMap<TabId, (u32, u32)>,
    window_tabs: HashMap<u64, TabId>,
    popups: HashMap<u64, Vec<PopupInfo>>,
    dialogs: HashMap<u64, Vec<DialogInfo>>,
    /// Windows last reported to the compositor as on screen. `None` forces
    /// the first report even when nothing is visible.
    visible_windows: Option<HashSet<u64>>,
    /// The visible set is re-sent periodically so a restarted compositor
    /// relearns which windows are hidden.
    next_visibility_check: f64,
    input_focus: Option<u64>,
    sent_modifiers: [bool; 4],
    /// An IME composition is in flight. While set, physical key events belong
    /// to the composition and are not forwarded as keycodes; the committed
    /// text goes through the text-input channel instead.
    ime_composing: bool,
    pointer_inside: bool,
    session_path: PathBuf,
    last_saved: String,
    next_save_check: f64,
    save_failed: bool,
    next_clipboard_check: f64,
    host_clipboard_generation: u64,
    /// Clipboard text a terminal application handed over with OSC 52,
    /// applied to the host clipboard on the next frame.
    pending_clipboard: Option<String>,
    /// `ask` export waiting for the user: (application, bytes). Mirrors
    /// the compositor's pending slot while the approval dialog is up.
    clipboard_approval: Option<(String, u64)>,
    next_cursor_check: f64,
    cursor_name: String,
    dragging_tab: Option<TabId>,
    history: History,
    history_path: PathBuf,
    bookmarks: Bookmarks,
    bookmarks_path: PathBuf,
    settings: Settings,
    settings_path: PathBuf,
    settings_open: bool,
    settings_firefox: String,
    settings_chromium: String,
    settings_theme: Theme,
    settings_search: SearchEngine,
    /// Shortcut overrides being edited in the settings dialog.
    settings_shortcuts: BTreeMap<String, String>,
    fullscreen: bool,
    pending_launches: HashMap<TabId, f64>,
    /// Remote terminals still connecting, one background attempt per tab.
    pending_remote: HashMap<
        TabId,
        std::sync::mpsc::Receiver<Result<velink_runtime::TerminalConnection, String>>,
    >,
    closed_history: Vec<ClosedTab>,
    audit: AuditLog,
}

impl Shell {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let session_path = session::path();
        let history_path = history::path();
        let history = History::load(&history_path);
        let bookmarks_path = bookmarks::path();
        let bookmarks = Bookmarks::load(&bookmarks_path);
        let settings_path = settings::path();
        let settings = Settings::load(&settings_path);
        let settings_shortcuts = settings.shortcuts.clone();
        apply_theme(&cc.egui_ctx, settings.theme);
        let settings_theme = settings.theme;
        let settings_search = settings.search_engine;
        let settings_firefox = settings.firefox_bin.clone().unwrap_or_default();
        let settings_chromium = settings.chromium_bin.clone().unwrap_or_default();
        let restored =
            session::load(&session_path).and_then(|snapshot| session::restore(&snapshot));
        let (workspaces, focused, closed, next_tab_id, next_content_id) = match restored {
            Some(restored) => (
                restored.workspaces,
                restored.focused,
                restored.closed,
                restored.next_tab_id,
                restored.next_content_id,
            ),
            None => (WorkspaceSet::with_default(), None, HashSet::new(), 0, 0),
        };
        let mut shell = Self {
            workspaces,
            focused,
            next_tab_id,
            next_content_id,
            palette: None,
            chrome_open: false,
            chrome_hold_until: 0.0,
            switcher_until: 0.0,
            show_security: false,
            toast: None,
            now: 0.0,
            last_window_title: String::new(),
            session: None,
            textures: HashMap::new(),
            closed_tabs: closed,
            suspended_tabs: HashSet::new(),
            terminals: HashMap::new(),
            last_resize: HashMap::new(),
            window_tabs: HashMap::new(),
            popups: HashMap::new(),
            dialogs: HashMap::new(),
            input_focus: None,
            sent_modifiers: [false; 4],
            ime_composing: false,
            pointer_inside: false,
            session_path,
            last_saved: String::new(),
            next_save_check: 0.0,
            save_failed: false,
            next_clipboard_check: 0.0,
            host_clipboard_generation: 0,
            pending_clipboard: None,
            clipboard_approval: None,
            next_cursor_check: 0.0,
            cursor_name: "default".to_owned(),
            dragging_tab: None,
            history,
            history_path,
            bookmarks,
            bookmarks_path,
            settings,
            settings_path,
            settings_open: false,
            settings_firefox,
            settings_chromium,
            settings_theme,
            settings_search,
            settings_shortcuts: settings_shortcuts.clone(),
            fullscreen: false,
            visible_windows: None,
            next_visibility_check: 0.0,
            pending_launches: HashMap::new(),
            pending_remote: HashMap::new(),
            closed_history: Vec::new(),
            audit: AuditLog::new(),
        };
        // Rejoin a compositor a previous shell detached (SS-03) so its
        // windows come back live. An explicit socket override selects an
        // external compositor instead, which `start` attaches to lazily.
        if std::env::var_os("VELINK_COMPOSITOR_SOCKET").is_none()
            && let Some(session) = BrowserSession::rejoin_detached()
        {
            shell.audit.log(
                "session_rejoin",
                &session.socket_path().display().to_string(),
            );
            shell.session = Some(session);
        }
        if shell
            .workspaces
            .active()
            .is_none_or(|workspace| workspace.browser.tabs().next().is_none())
        {
            shell.focused = None;
            shell.open_internal_tab(START_URL);
        }
        shell.last_saved = shell.snapshot_json();
        // Terminals do not survive a restart: respawn live ones with the
        // same command. Tabs that were closed stay closed.
        let terminal_tabs: Vec<(WorkspaceId, TabId, Vec<String>)> = shell
            .workspaces
            .iter()
            .flat_map(|workspace| {
                let id = workspace.id;
                workspace
                    .browser
                    .tabs()
                    .filter_map(move |tab| match &tab.target {
                        ContentTarget::Terminal { command } => Some((id, tab.id, command.clone())),
                        _ => None,
                    })
            })
            .collect();
        for (_workspace, tab, command) in terminal_tabs {
            if shell.closed_tabs.contains(&tab) {
                continue;
            }
            if shell.spawn_terminal(tab, &command).is_err() {
                shell.closed_tabs.insert(tab);
            }
        }
        // Remote terminals reconnect through their environment; the runtime
        // keeps running between restarts, so this is a fresh session, not a
        // restore of process state.
        let remote_tabs: Vec<(TabId, String, String)> = shell
            .workspaces
            .iter()
            .flat_map(|workspace| {
                workspace
                    .browser
                    .tabs()
                    .filter_map(|tab| match &tab.target {
                        ContentTarget::RemoteTerminal {
                            environment,
                            application,
                        } => Some((tab.id, environment.clone(), application.clone())),
                        _ => None,
                    })
            })
            .collect();
        for (tab, environment, application) in remote_tabs {
            if shell.closed_tabs.contains(&tab) {
                continue;
            }
            shell.start_remote_terminal(tab, &environment, &application);
        }
        shell
    }

    /// Login shell for new terminals, honoring `$SHELL`.
    fn default_shell_command() -> Vec<String> {
        vec![std::env::var("SHELL").unwrap_or_else(|_| "sh".to_owned())]
    }

    /// Open a new terminal tab running `command` (default: login shell).
    fn open_terminal(&mut self, command: Option<Vec<String>>) -> TabId {
        let command = command.unwrap_or_else(Self::default_shell_command);
        self.next_tab_id += 1;
        self.next_content_id += 1;
        let id = TabId(self.next_tab_id);
        let tab = Tab {
            id,
            content_id: ContentId(self.next_content_id),
            title: "Terminal".to_owned(),
            target: ContentTarget::Terminal {
                command: command.clone(),
            },
        };
        self.workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser
            .add_tab(tab)
            .expect("tab IDs are allocated monotonically");
        if self.spawn_terminal(id, &command).is_err() {
            self.closed_tabs.insert(id);
        }
        self.activate_tab(id);
        id
    }

    /// Open a terminal tab on an exkes runtime.
    ///
    /// The runtime and its single-use token are resolved here, not persisted:
    /// on restart the tab reconnects through the same environment/application
    /// pair. `velink deploy` must already have the runtime RUNNING.
    fn open_remote_terminal(&mut self, environment_root: &str, application: &str) -> TabId {
        self.next_tab_id += 1;
        self.next_content_id += 1;
        let id = TabId(self.next_tab_id);
        let tab = Tab {
            id,
            content_id: ContentId(self.next_content_id),
            title: application.to_owned(),
            target: ContentTarget::RemoteTerminal {
                environment: environment_root.to_owned(),
                application: application.to_owned(),
            },
        };
        self.workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser
            .add_tab(tab)
            .expect("tab IDs are allocated monotonically");
        self.start_remote_terminal(id, environment_root, application);
        self.activate_tab(id);
        id
    }

    /// Connect in the background so a slow exkes never blocks the UI.
    ///
    /// The attempt runs on a worker thread and lands in `pending_remote`;
    /// `pump_terminals` adopts it on the next frame. Failures close the tab
    /// with a toast, matching the local spawn path.
    fn start_remote_terminal(&mut self, tab: TabId, environment_root: &str, application: &str) {
        let root = environment_root.to_owned();
        let app = application.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(environment_remote_terminal(Path::new(&root), &app));
        });
        self.pending_remote.insert(tab, rx);
    }

    /// Adopt finished connection attempts. Returns the application name when
    /// a tab failed, so the caller can close it.
    fn drain_remote_terminal(&mut self) {
        let finished: Vec<(TabId, Result<velink_runtime::TerminalConnection, String>)> = self
            .pending_remote
            .iter()
            .filter_map(|(tab, rx)| rx.try_recv().ok().map(|result| (*tab, result)))
            .collect();
        for (tab, result) in finished {
            self.pending_remote.remove(&tab);
            match result {
                Ok(connection) => {
                    let mut state = TerminalState {
                        backend: TerminalBackend::Remote(connection),
                        parser: VtParser::new(),
                        screen: TermScreen::new(80, 24),
                        preedit: String::new(),
                        finished: false,
                        focus_reported: None,
                        sel_anchor: None,
                        sel_end: None,
                        sel_dragging: false,
                        find: None,
                        bell_until: 0.0,
                        font_scale: 1.0,
                    };
                    let banner = state.read();
                    let ops = state.parser.feed(&banner);
                    state.screen.apply_all(&ops);
                    self.terminals.insert(tab, state);
                }
                Err(error) => {
                    self.closed_tabs.insert(tab);
                    self.toast(error);
                }
            }
        }
    }

    /// Start (or restart) the PTY behind a terminal tab.
    fn spawn_terminal(&mut self, tab: TabId, command: &[String]) -> Result<(), String> {
        let argv: Vec<&str> = command.iter().map(String::as_str).collect();
        if argv.is_empty() {
            return Err("terminal command is empty".to_owned());
        }
        let mut pty =
            PtySession::spawn(&argv, PtySize::new(80, 24)).map_err(|error| error.to_string())?;
        // Drain the login banner eagerly so the first frame is not blank.
        let banner = pty.read().unwrap_or_default();
        let mut parser = VtParser::new();
        let mut screen = TermScreen::new(80, 24);
        screen.apply_all(&parser.feed(&banner));
        self.terminals.insert(
            tab,
            TerminalState {
                backend: TerminalBackend::Local(pty),
                parser,
                screen,
                preedit: String::new(),
                finished: false,
                focus_reported: None,
                sel_anchor: None,
                sel_end: None,
                sel_dragging: false,
                find: None,
                bell_until: 0.0,
                font_scale: 1.0,
            },
        );
        Ok(())
    }

    fn snapshot_json(&self) -> String {
        serde_json::to_string(&session::snapshot(
            &self.workspaces,
            self.focused,
            self.next_tab_id,
            self.next_content_id,
        ))
        .unwrap_or_default()
    }

    fn persist_now(&mut self) {
        let json = self.snapshot_json();
        match session::save(&self.session_path, &json) {
            Ok(()) => {
                self.last_saved = json;
                self.save_failed = false;
            }
            Err(error) => {
                if !self.save_failed {
                    self.save_failed = true;
                    self.toast(format!("Could not save session: {error}"));
                }
            }
        }
    }

    fn sync_host_clipboard(&mut self, ctx: &egui::Context) {
        if self.session.is_none() || self.now < self.next_clipboard_check {
            return;
        }
        self.next_clipboard_check = self.now + 0.5;
        let Some(mut session) = self.session.take() else {
            return;
        };
        let update = session.client().clipboard();
        // NA-16 `ask` exports wait here until the user approves them in
        // the dialog drawn by `draw_clipboard_approval`. The dialog mirrors
        // the compositor slot: approving/denying (or expiry there) closes
        // it on the next poll.
        let pending = session.client().pending_export();
        self.session = Some(session);
        if let Ok((generation, text)) = update {
            if generation > self.host_clipboard_generation {
                self.host_clipboard_generation = generation;
                if !text.is_empty() {
                    ctx.copy_text(text);
                }
            }
        }
        if let Ok(pending) = pending {
            self.clipboard_approval = pending.map(|(app, bytes, _)| (app, bytes));
        }
    }

    fn sync_cursor(&mut self, ctx: &egui::Context) {
        let Some((window, pane)) = self.focused_external(ctx.screen_rect()) else {
            return;
        };
        let Some(position) = ctx.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        if self.pointer_target(window, pane, position).is_none() {
            return;
        }
        if self.now >= self.next_cursor_check {
            self.next_cursor_check = self.now + 0.1;
            if let Some(mut session) = self.session.take() {
                if let Ok(name) = session.client().cursor() {
                    self.cursor_name = name;
                }
                self.session = Some(session);
            }
        }
        ctx.set_cursor_icon(egui_cursor(&self.cursor_name));
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
    }

    fn save_settings(&mut self, ctx: &egui::Context) {
        let settings = Settings {
            version: settings::VERSION,
            firefox_bin: Some(self.settings_firefox.clone()),
            chromium_bin: Some(self.settings_chromium.clone()),
            theme: self.settings_theme,
            search_engine: self.settings_search,
            shortcuts: self.settings_shortcuts.clone(),
        }
        .normalized();
        self.settings_firefox = settings.firefox_bin.clone().unwrap_or_default();
        self.settings_chromium = settings.chromium_bin.clone().unwrap_or_default();
        // Blank fields mean "use the default" and are dropped silently; only
        // a non-empty override that does not parse is worth reporting.
        let dropped = self
            .settings_shortcuts
            .iter()
            .filter(|(id, text)| !text.trim().is_empty() && !settings.shortcuts.contains_key(*id))
            .count();
        self.settings_shortcuts = settings.shortcuts.clone();
        self.settings = settings;
        apply_theme(ctx, self.settings.theme);
        match self.settings.save(&self.settings_path) {
            Ok(()) => {
                self.audit.log("settings_saved", "updated");
                if dropped > 0 {
                    self.toast(format!(
                        "Settings saved; {dropped} shortcut(s) reset to the default"
                    ));
                } else {
                    self.toast("Settings saved".to_owned());
                }
            }
            Err(error) => self.toast(format!("Could not save settings: {error}")),
        }
        self.settings_open = false;
    }

    fn shutdown_runtime(&mut self) {
        self.audit.log("runtime_stop", "local");
        self.drop_session();
        self.toast("Browser runtime stopped; reopen tabs to apply settings".to_owned());
    }

    /// The compositor session died (or is being shut down): drop the IPC
    /// connection and every ID that belongs to it.
    ///
    /// Window, surface, texture, focus and pending-launch IDs come from the
    /// dead compositor, whose numbering restarts at 1. They must never
    /// address windows of a future session, or input and frames would go to
    /// unrelated applications. Tabs stay open but marked closed until the
    /// user relaunches them.
    fn drop_session(&mut self) {
        self.session = None;
        self.textures.clear();
        self.last_resize.clear();
        self.window_tabs.clear();
        self.popups.clear();
        self.dialogs.clear();
        self.visible_windows = None;
        self.next_visibility_check = 0.0;
        self.input_focus = None;
        self.sent_modifiers = [false; 4];
        self.pointer_inside = false;
        self.pending_launches.clear();
        self.ime_composing = false;
        let ids: Vec<WorkspaceId> = self
            .workspaces
            .iter()
            .map(|workspace| workspace.id)
            .collect();
        for id in ids {
            if let Some(workspace) = self.workspaces.get_mut(id) {
                for tab in workspace.browser.invalidate_runtime_bindings() {
                    self.closed_tabs.insert(tab);
                }
            }
        }
        // Window tabs lost their processes with the session, so a stale
        // frozen mark must go. Terminal PTYs are owned here and keep theirs.
        self.suspended_tabs
            .retain(|tab| self.terminals.contains_key(tab));
    }

    /// Approval dialog for an `ask` clipboard export (NA-16). While the
    /// compositor holds text back, the dialog names the application and
    /// byte count; Allow publishes it to the host clipboard, Deny drops
    /// it. Expiry on the compositor side closes the dialog on next poll.
    fn draw_clipboard_approval(&mut self, ctx: &egui::Context) {
        let Some((app, bytes)) = self.clipboard_approval.clone() else {
            return;
        };
        let mut decision: Option<bool> = None;
        egui::Area::new(Id::new("velink-clipboard-approval"))
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .order(Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(58, 63, 82)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(16, 16))
                    .show(ui, |ui| {
                        ui.set_width(360.0);
                        ui.label(
                            RichText::new("Clipboard access request")
                                .size(16.0)
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "{app} wants to copy {bytes} bytes to the host clipboard."
                            ))
                            .size(12.0)
                            .color(theme::text()),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Nothing leaves the app until you allow it.")
                                .size(11.0)
                                .color(theme::dim()),
                        );
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui.button("Allow once").clicked() {
                                decision = Some(true);
                            }
                            if ui.button("Deny").clicked() {
                                decision = Some(false);
                            }
                        });
                    });
            });
        let Some(approve) = decision else {
            return;
        };
        let Some(mut session) = self.session.take() else {
            return;
        };
        let resolved = session.client().resolve_export(approve);
        self.session = Some(session);
        if let Ok(true) = resolved {
            self.audit.log(
                if approve {
                    "clipboard_ask_allow"
                } else {
                    "clipboard_ask_deny"
                },
                &format!("{app} ({bytes} bytes)"),
            );
            self.clipboard_approval = None;
        }
    }

    fn draw_settings(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut save = false;
        let mut cancel = false;
        let mut stop_runtime = false;
        let session_running = self.session.is_some();
        egui::Area::new(Id::new("velink-settings"))
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .order(Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(58, 63, 82)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(16, 16))
                    .show(ui, |ui| {
                        ui.set_width((ctx.screen_rect().width() - 80.0).clamp(360.0, 520.0));
                        ui.label(
                            RichText::new("Settings")
                                .size(18.0)
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Browser executables (leave blank to auto-detect)")
                                .size(11.0)
                                .color(theme::dim()),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Firefox path")
                                .size(10.0)
                                .color(theme::faint()),
                        );
                        ui.add(
                            TextEdit::singleline(&mut self.settings_firefox)
                                .hint_text("/usr/bin/firefox")
                                .desired_width(f32::INFINITY),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Chromium path")
                                .size(10.0)
                                .color(theme::faint()),
                        );
                        ui.add(
                            TextEdit::singleline(&mut self.settings_chromium)
                                .hint_text("/usr/bin/google-chrome")
                                .desired_width(f32::INFINITY),
                        );
                        ui.add_space(8.0);
                        ui.label(RichText::new("Theme").size(10.0).color(theme::faint()));
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.settings_theme, Theme::Dark, "Dark");
                            ui.radio_value(&mut self.settings_theme, Theme::Light, "Light");
                        });
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Search engine")
                                .size(10.0)
                                .color(theme::faint()),
                        );
                        ui.horizontal(|ui| {
                            for engine in [
                                SearchEngine::DuckDuckGo,
                                SearchEngine::Google,
                                SearchEngine::Bing,
                            ] {
                                ui.radio_value(&mut self.settings_search, engine, engine.label());
                            }
                        });
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Shortcuts (blank = default)")
                                .size(11.0)
                                .color(theme::dim()),
                        );
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("velink-settings-shortcuts")
                            .max_height(150.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for action in shortcuts::ACTIONS {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(action.label)
                                                .size(10.0)
                                                .color(theme::text()),
                                        );
                                        let entry = self
                                            .settings_shortcuts
                                            .entry(action.id.to_owned())
                                            .or_default();
                                        // Show what fires today: an invalid
                                        // override falls back to the default.
                                        let hint =
                                            shortcuts::resolve(&self.settings.shortcuts, action.id)
                                                .map(shortcuts::format)
                                                .unwrap_or_default();
                                        ui.add(
                                            TextEdit::singleline(entry)
                                                .hint_text(hint)
                                                .desired_width(120.0),
                                        );
                                    });
                                }
                            });
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(
                                "Paths are passed to the browser runtime when it starts. \
                                 Stop the runtime to apply them to new launches.",
                            )
                            .size(10.0)
                            .color(theme::faint()),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.button("Save").clicked() {
                                save = true;
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                            if session_running && ui.button("Stop Runtime").clicked() {
                                stop_runtime = true;
                            }
                        });
                    });
            });
        if save {
            self.save_settings(ctx);
        }
        if cancel {
            self.settings_open = false;
        }
        if stop_runtime {
            self.shutdown_runtime();
            self.settings_open = false;
        }
    }

    fn toggle_bookmark(&mut self) {
        let Some(url) = self.focused_url() else {
            self.toast("No URL to bookmark".to_owned());
            return;
        };
        if url == START_URL || url == "about:blank" {
            self.toast("Nothing to bookmark".to_owned());
            return;
        }
        let title = self
            .focused_tab()
            .map(|tab| tab.title.clone())
            .unwrap_or_else(|| navigation::title_for(&url));
        let added = self.bookmarks.toggle(&title, &url);
        if let Err(error) = self.bookmarks.save(&self.bookmarks_path) {
            eprintln!("velink: could not save bookmarks: {error}");
        }
        self.toast(if added {
            format!("Bookmarked {url}")
        } else {
            "Bookmark removed".to_owned()
        });
    }

    fn update_tab_url(&mut self, tab_id: TabId, url: &str) {
        if let Some(tab) = self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser
            .tab_mut(tab_id)
        {
            tab.title = navigation::title_for(url);
            if let ContentTarget::ExternalBrowser { url: tab_url, .. } = &mut tab.target {
                *tab_url = url.to_owned();
            }
        }
    }

    fn record_history(&mut self, url: &str) {
        self.history.record(&navigation::title_for(url), url);
        if let Err(error) = self.history.save(&self.history_path) {
            eprintln!("velink: could not save history: {error}");
        }
    }

    fn expire_launches(&mut self) {
        if self.pending_launches.is_empty() {
            return;
        }
        let expired: Vec<TabId> = self
            .pending_launches
            .iter()
            .filter(|(_, deadline)| self.now >= **deadline)
            .map(|(tab, _)| *tab)
            .collect();
        if expired.is_empty() {
            return;
        }
        for tab in &expired {
            self.pending_launches.remove(tab);
            self.closed_tabs.insert(*tab);
        }
        self.toast(format!(
            "{} browser tab(s) did not create a window; see VELINK_BROWSER_LOG=1",
            expired.len()
        ));
    }

    fn update_persistence(&mut self) {
        if self.now < self.next_save_check {
            return;
        }
        self.next_save_check = self.now + 1.0;
        if self.snapshot_json() == self.last_saved {
            return;
        }
        self.persist_now();
    }

    fn active_workspace(&self) -> &Workspace {
        self.workspaces
            .active()
            .expect("the shell always has an active workspace")
    }

    fn active_browser(&self) -> &velink_core::BrowserState {
        &self.active_workspace().browser
    }

    fn focused_tab(&self) -> Option<&Tab> {
        self.active_browser().tab(self.focused?)
    }

    fn focused_url(&self) -> Option<String> {
        self.focused_tab()
            .and_then(|tab| tab.target.url())
            .map(str::to_owned)
    }

    fn add_internal_tab(&mut self, url: &str) -> TabId {
        self.next_tab_id += 1;
        self.next_content_id += 1;
        let id = TabId(self.next_tab_id);
        let tab = Tab {
            id,
            content_id: ContentId(self.next_content_id),
            title: navigation::title_for(url),
            target: ContentTarget::InternalPage {
                url: url.to_owned(),
            },
        };
        self.workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser
            .add_tab(tab)
            .expect("tab IDs are allocated monotonically");
        id
    }

    fn open_internal_tab(&mut self, url: &str) -> TabId {
        let id = self.add_internal_tab(url);
        self.activate_tab(id);
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn add_external_tab(
        &mut self,
        launch: u64,
        window: Option<u64>,
        url: String,
        title: String,
        browser: Option<BrowserKind>,
        host_command: Option<Vec<String>>,
        environment_app: Option<(String, String)>,
    ) -> TabId {
        self.next_tab_id += 1;
        self.next_content_id += 1;
        let id = TabId(self.next_tab_id);
        let tab = Tab {
            id,
            content_id: ContentId(self.next_content_id),
            title,
            target: ContentTarget::ExternalBrowser {
                launch_request_id: LaunchRequestId(launch),
                runtime_instance_id: RuntimeInstanceId(1),
                session_id: None,
                window_id: window.map(ManagedWindowId),
                surface_id: window.map(SurfaceId),
                url,
                browser,
                host_command,
                environment_app,
            },
        };
        self.workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser
            .add_tab(tab)
            .expect("tab IDs are allocated monotonically");
        id
    }

    fn reopen_tab(&mut self, tab_id: TabId, browser: BrowserKind) {
        let Some((url, old_window)) = self.active_browser().tab(tab_id).and_then(|tab| {
            matches!(tab.target, ContentTarget::ExternalBrowser { .. }).then(|| {
                (
                    tab.target.url().unwrap_or("about:blank").to_owned(),
                    external_window_id(tab),
                )
            })
        }) else {
            return;
        };
        if self.session.is_none() {
            match BrowserSession::start(&self.settings) {
                Ok(session) => self.session = Some(session),
                Err(error) => {
                    self.toast(format!("Browser runtime unavailable: {error}"));
                    return;
                }
            }
        }
        let ipc_browser = match browser {
            BrowserKind::Firefox => velink_ipc::Browser::Firefox,
            BrowserKind::Chromium => velink_ipc::Browser::Chromium,
        };
        let launch = match self
            .session
            .as_mut()
            .expect("session was created above")
            .client()
            .launch(ipc_browser, &url)
        {
            Ok(launch) => launch,
            Err(error) => {
                self.drop_session();
                self.toast(format!(
                    "Could not start {}: {error}",
                    browser_name(browser)
                ));
                return;
            }
        };
        self.audit.log(
            "browser_reopen",
            &format!("{} {}", browser_name(browser), url),
        );
        self.record_history(&url);
        if let Some(window) = old_window {
            self.textures.remove(&window);
        }
        self.window_tabs.retain(|_, tab| *tab != tab_id);
        if let Some(tab) = self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser
            .tab_mut(tab_id)
        {
            tab.title = format!("{}: starting", browser_name(browser));
            if let ContentTarget::ExternalBrowser {
                launch_request_id,
                window_id,
                surface_id,
                browser: tab_browser,
                ..
            } = &mut tab.target
            {
                *launch_request_id = LaunchRequestId(launch);
                *window_id = None;
                *surface_id = None;
                *tab_browser = Some(browser);
            }
        }
        self.closed_tabs.remove(&tab_id);
        self.suspended_tabs.remove(&tab_id);
        self.last_resize.remove(&tab_id);
        self.pending_launches.insert(tab_id, self.now + 30.0);
        self.activate_tab(tab_id);
        self.toast(format!("Reopening in {}", browser_name(browser)));
        self.chrome_hold_until = self.now + 1.2;
    }

    fn open_browser(&mut self, kind: BrowserKind, private: bool, kiosk: bool) {
        if self.session.is_none() {
            match BrowserSession::start(&self.settings) {
                Ok(session) => self.session = Some(session),
                Err(error) => {
                    self.toast(format!("Browser runtime unavailable: {error}"));
                    return;
                }
            }
        }
        let url = if private {
            "about:blank".to_owned()
        } else {
            self.focused_url()
                .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
                .unwrap_or_else(|| "about:blank".to_owned())
        };
        let browser = match kind {
            BrowserKind::Firefox => velink_ipc::Browser::Firefox,
            BrowserKind::Chromium => velink_ipc::Browser::Chromium,
        };
        let client = self
            .session
            .as_mut()
            .expect("session was created above")
            .client();
        let launched = if kiosk {
            client.launch_kiosk(browser, &url)
        } else if private {
            client.launch_private(browser, &url)
        } else {
            client.launch(browser, &url)
        };
        let launch = match launched {
            Ok(launch) => launch,
            Err(error) => {
                self.drop_session();
                self.toast(format!("Could not start {}: {error}", browser_name(kind)));
                return;
            }
        };
        let title = if kiosk {
            format!("{} Kiosk: starting", browser_name(kind))
        } else if private {
            format!("{} Private: starting", browser_name(kind))
        } else {
            format!("{}: starting", browser_name(kind))
        };
        // Private tabs keep `about:blank` as their rendered address so the
        // requested URL is not written to the session file. History is not
        // recorded either. Kiosk tabs are presentation surfaces: the URL is
        // kept for relaunch, but history stays out as well.
        let tab = self.add_external_tab(launch, None, url.clone(), title, Some(kind), None, None);
        if kiosk {
            self.audit.log("browser_launch_kiosk", browser_name(kind));
        } else if private {
            self.audit.log("browser_launch_private", browser_name(kind));
        } else {
            self.audit
                .log("browser_launch", &format!("{} {}", browser_name(kind), url));
            self.record_history(&url);
        }
        self.pending_launches.insert(tab, self.now + 30.0);
        self.activate_tab(tab);
        if kiosk {
            self.toast(format!("Starting kiosk {}...", browser_name(kind)));
        } else if private {
            self.toast(format!("Starting private {}...", browser_name(kind)));
        } else {
            self.toast(format!("Starting {}...", browser_name(kind)));
        }
        self.chrome_hold_until = self.now + 1.5;
    }

    /// Start a trusted host GUI command on the virtual display. The command
    /// is not sandboxed; this path is for applications the user trusts.
    fn open_host_app(&mut self, program: &str, args: &[String]) {
        if self.session.is_none() {
            match BrowserSession::start(&self.settings) {
                Ok(session) => self.session = Some(session),
                Err(error) => {
                    self.toast(format!("Browser runtime unavailable: {error}"));
                    return;
                }
            }
        }
        let launch = match self
            .session
            .as_mut()
            .expect("session was created above")
            .client()
            .launch_host(program, program, args, &[])
        {
            Ok(launch) => launch,
            Err(error) => {
                self.drop_session();
                self.toast(format!("Could not start {program}: {error}"));
                return;
            }
        };
        let name = program.rsplit('/').next().unwrap_or(program);
        let mut command = Vec::with_capacity(args.len() + 1);
        command.push(program.to_owned());
        command.extend(args.iter().cloned());
        let tab = self.add_external_tab(
            launch,
            None,
            format!("velink://app/{program}"),
            format!("{name}: starting"),
            None,
            Some(command),
            None,
        );
        // Arguments are not audited: they can contain tokens or paths.
        self.audit
            .log("host_launch", &format!("{program} ({} args)", args.len()));
        self.pending_launches.insert(tab, self.now + 30.0);
        self.activate_tab(tab);
        self.toast(format!("Starting {name}..."));
        self.chrome_hold_until = self.now + 1.5;
    }

    /// Relaunch a host app tab whose window is gone. The command is stored
    /// on the tab (and in the session file) so restarts do not lose it.
    fn relaunch_host_app(&mut self, tab_id: TabId) {
        let Some((command, old_window)) = self.active_browser().tab(tab_id).and_then(|tab| {
            let ContentTarget::ExternalBrowser {
                host_command: Some(command),
                ..
            } = &tab.target
            else {
                return None;
            };
            Some((command.clone(), external_window_id(tab)))
        }) else {
            return;
        };
        let Some((program, args)) = command.split_first() else {
            self.toast("This app has no launch command".to_owned());
            return;
        };
        if self.session.is_none() {
            match BrowserSession::start(&self.settings) {
                Ok(session) => self.session = Some(session),
                Err(error) => {
                    self.toast(format!("Browser runtime unavailable: {error}"));
                    return;
                }
            }
        }
        let launch = match self
            .session
            .as_mut()
            .expect("session was created above")
            .client()
            .launch_host(program, program, args, &[])
        {
            Ok(launch) => launch,
            Err(error) => {
                self.drop_session();
                self.toast(format!("Could not start {program}: {error}"));
                return;
            }
        };
        let name = program.rsplit('/').next().unwrap_or(program);
        if let Some(window) = old_window {
            self.textures.remove(&window);
            self.popups.remove(&window);
            self.dialogs.remove(&window);
        }
        self.window_tabs.retain(|_, tab| *tab != tab_id);
        if let Some(tab) = self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser
            .tab_mut(tab_id)
        {
            tab.title = format!("{name}: starting");
            if let ContentTarget::ExternalBrowser {
                launch_request_id,
                window_id,
                surface_id,
                ..
            } = &mut tab.target
            {
                *launch_request_id = LaunchRequestId(launch);
                *window_id = None;
                *surface_id = None;
            }
        }
        self.closed_tabs.remove(&tab_id);
        self.pending_launches.insert(tab_id, self.now + 30.0);
        self.suspended_tabs.remove(&tab_id);
        self.activate_tab(tab_id);
        self.audit.log("host_relaunch", program);
        self.toast(format!("Starting {name}..."));
        self.chrome_hold_until = self.now + 1.5;
    }

    /// Validate and attach a `workspace.yaml` directory to this UI workspace
    /// (WS-07). The path is stored with the environment name so the session
    /// file can show it without re-reading the manifest.
    /// Ask the compositor to launch a manifest application on its virtual
    /// display. Secrets are resolved by the compositor, not sent by the shell.
    fn request_environment_launch(&mut self, environment: &str, application: &str) -> Option<u64> {
        if self.session.is_none() {
            match BrowserSession::start(&self.settings) {
                Ok(session) => self.session = Some(session),
                Err(error) => {
                    self.toast(format!("Browser runtime unavailable: {error}"));
                    return None;
                }
            }
        }
        match self
            .session
            .as_mut()
            .expect("session was created above")
            .client()
            .launch_environment(environment, application)
        {
            Ok(launch) => Some(launch),
            Err(error) => {
                self.drop_session();
                self.toast(format!("Could not start {application}: {error}"));
                None
            }
        }
    }

    fn launch_environment_app(&mut self, environment: &str, application: &str) {
        // Remote applications get a terminal tab: screen transport (VDSP) is
        // not implemented, and the gateway already gives us an interactive
        // session.
        if is_remote_application(Path::new(environment), application) {
            self.open_remote_terminal(environment, application);
            self.audit.log(
                "environment_remote_terminal",
                &format!("{application} ({environment})"),
            );
            self.chrome_hold_until = self.now + 1.5;
            return;
        }
        // CLI-only container apps run in a terminal tab instead of waiting
        // for a Wayland window that will never appear.
        match self.environment_terminal_command(environment, application) {
            Ok(Some(command)) => {
                let tab = self.open_terminal(Some(command));
                if let Some(tab) = self
                    .workspaces
                    .active_mut()
                    .and_then(|workspace| workspace.browser.tab_mut(tab))
                {
                    tab.title = application.to_owned();
                }
                self.audit.log(
                    "environment_terminal",
                    &format!("{application} ({environment})"),
                );
                self.toast(format!("{application}: terminal"));
                self.chrome_hold_until = self.now + 1.5;
                return;
            }
            Ok(None) => {}
            Err(error) => {
                self.toast(error);
                return;
            }
        }
        let Some(launch) = self.request_environment_launch(environment, application) else {
            return;
        };
        let tab = self.add_external_tab(
            launch,
            None,
            format!("velink://env/{application}"),
            format!("{application}: starting"),
            None,
            None,
            Some((environment.to_owned(), application.to_owned())),
        );
        self.audit.log(
            "environment_launch",
            &format!("{application} ({environment})"),
        );
        self.pending_launches.insert(tab, self.now + 30.0);
        self.activate_tab(tab);
        self.toast(format!("Starting {application}..."));
        self.chrome_hold_until = self.now + 1.5;
    }

    /// A terminal command for a CLI-only container application.
    ///
    /// `Ok(None)` means the app needs the GUI path (browser or Wayland
    /// window). Errors are shown to the user instead of falling through,
    /// because the compositor would wait forever for a window.
    fn environment_terminal_command(
        &self,
        root: &str,
        application: &str,
    ) -> Result<Option<Vec<String>>, String> {
        let runtime = ContainerRuntime::from_env();
        environment_terminal_command(Path::new(root), application, &runtime)
    }

    fn relaunch_environment_app(&mut self, tab_id: TabId) {
        let Some((environment, application, old_window)) =
            self.active_browser().tab(tab_id).and_then(|tab| {
                let ContentTarget::ExternalBrowser {
                    environment_app: Some((environment, application)),
                    ..
                } = &tab.target
                else {
                    return None;
                };
                Some((
                    environment.clone(),
                    application.clone(),
                    external_window_id(tab),
                ))
            })
        else {
            return;
        };
        let Some(launch) = self.request_environment_launch(&environment, &application) else {
            return;
        };
        if let Some(window) = old_window {
            self.textures.remove(&window);
            self.popups.remove(&window);
            self.dialogs.remove(&window);
        }
        self.window_tabs.retain(|_, tab| *tab != tab_id);
        if let Some(tab) = self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser
            .tab_mut(tab_id)
        {
            tab.title = format!("{application}: starting");
            if let ContentTarget::ExternalBrowser {
                launch_request_id,
                window_id,
                surface_id,
                ..
            } = &mut tab.target
            {
                *launch_request_id = LaunchRequestId(launch);
                *window_id = None;
                *surface_id = None;
            }
        }
        self.closed_tabs.remove(&tab_id);
        self.suspended_tabs.remove(&tab_id);
        self.pending_launches.insert(tab_id, self.now + 30.0);
        self.activate_tab(tab_id);
        self.audit.log(
            "environment_relaunch",
            &format!("{application} ({environment})"),
        );
        self.toast(format!("Starting {application}..."));
        self.chrome_hold_until = self.now + 1.5;
    }

    fn associate_environment(&mut self, input: &str) {
        let input = input.trim();
        if input.is_empty() {
            self.toast("Environment path is empty".to_owned());
            return;
        }
        let expanded = if let Some(rest) = input.strip_prefix("~/") {
            match std::env::var_os("HOME") {
                Some(home) => PathBuf::from(home).join(rest),
                None => PathBuf::from(input),
            }
        } else {
            PathBuf::from(input)
        };
        let path = match expanded.canonicalize() {
            Ok(path) => path,
            Err(error) => {
                self.toast(format!("Cannot open {}: {error}", expanded.display()));
                return;
            }
        };
        match velink_env::Environment::load(&path) {
            Ok(environment) => {
                let name = environment.workspace().metadata.name.clone();
                let reference = EnvironmentRef {
                    path: path.to_string_lossy().into_owned(),
                    name: name.clone(),
                };
                if let Some(workspace) = self.workspaces.active_mut() {
                    workspace.environment = Some(reference);
                }
                self.audit
                    .log("environment_associate", &path.to_string_lossy());
                self.toast(format!("Environment: {name}"));
            }
            Err(error) => self.toast(format!("Not an environment: {error}")),
        }
    }

    fn clear_environment(&mut self) {
        if let Some(workspace) = self.workspaces.active_mut() {
            workspace.environment = None;
        }
        self.audit.log("environment_clear", "");
        self.toast("Environment association cleared".to_owned());
    }

    /// Show `target` in the focused pane, replacing a background tab if needed.
    fn activate_tab(&mut self, target: TabId) {
        let current = self.focused;
        let browser = &mut self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser;
        if browser.tab(target).is_none() {
            return;
        }
        if let Some(current) = current {
            if current != target && browser.show_tab(current, target).is_err() {
                return;
            }
        }
        self.focused = Some(target);
    }

    fn close_tab(&mut self, id: TabId) {
        if let Some(tab) = self.active_browser().tab(id).cloned() {
            self.audit.log(
                "tab_close",
                &format!("{} {}", tab.title, tab.target.url().unwrap_or("")),
            );
            let index = self.active_browser().tab_index(id).unwrap_or(0);
            let workspace = self
                .workspaces
                .active_id()
                .expect("the shell always has an active workspace");
            self.closed_history.push(ClosedTab {
                tab,
                workspace,
                index,
            });
            if self.closed_history.len() > 20 {
                self.closed_history.remove(0);
            }
        }
        let window = self.active_browser().tab(id).and_then(external_window_id);
        if let Some(window) = window {
            if let Some(session) = self.session.as_mut() {
                let _ = session.client().close_window(window);
            }
            self.textures.remove(&window);
        }
        self.last_resize.remove(&id);
        self.closed_tabs.remove(&id);
        self.suspended_tabs.remove(&id);
        self.pending_launches.remove(&id);
        // Dropping the receiver makes the still-running connect thread's send
        // fail silently; the session is discarded with the tab.
        self.pending_remote.remove(&id);
        self.window_tabs.retain(|_, tab| *tab != id);
        // Dropping the state terminates the PTY child process.
        self.terminals.remove(&id);

        let was_focused = self.focused == Some(id);
        let empty = {
            let browser = &mut self
                .workspaces
                .active_mut()
                .expect("the shell always has an active workspace")
                .browser;
            if browser.close_tab(id).is_err() {
                return;
            }
            if was_focused {
                self.focused = browser
                    .layout()
                    .and_then(|layout| layout.leaves().first().copied());
            }
            browser.tabs().next().is_none()
        };
        if empty {
            self.focused = None;
            self.open_internal_tab(START_URL);
        }
    }

    fn restore_closed_tab(&mut self) {
        let Some(closed) = self.closed_history.pop() else {
            self.toast("No closed tab to restore".to_owned());
            return;
        };
        let mut tab = closed.tab;
        let workspace = if self.workspaces.get(closed.workspace).is_some() {
            closed.workspace
        } else {
            self.workspaces
                .active_id()
                .expect("the shell always has an active workspace")
        };
        if self.workspaces.switch(workspace).is_err() {
            return;
        }
        self.focused = self
            .workspaces
            .active()
            .and_then(|workspace| workspace.browser.layout())
            .and_then(|layout| layout.leaves().first().copied());
        if let ContentTarget::ExternalBrowser {
            launch_request_id,
            window_id,
            surface_id,
            ..
        } = &mut tab.target
        {
            *launch_request_id = LaunchRequestId(0);
            *window_id = None;
            *surface_id = None;
            self.closed_tabs.insert(tab.id);
            self.suspended_tabs.remove(&tab.id);
        }
        let id = tab.id;
        let inserted = self
            .workspaces
            .get_mut(workspace)
            .expect("workspace was checked")
            .browser
            .insert_tab_at(tab, closed.index);
        if inserted.is_err() {
            self.toast("Could not restore the tab".to_owned());
            return;
        }
        self.activate_tab(id);
        self.pending_launches.remove(&id);
        self.audit.log("tab_restore", &format!("{id:?}"));
        self.toast("Restored tab".to_owned());
    }

    fn cycle_tab(&mut self, step: isize) {
        let ids: Vec<TabId> = self
            .active_browser()
            .tabs_in_order()
            .iter()
            .map(|tab| tab.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let index = self
            .focused
            .and_then(|focused| ids.iter().position(|id| *id == focused))
            .unwrap_or(0);
        let length = ids.len() as isize;
        let target = ids[(index as isize + step).rem_euclid(length) as usize];
        self.switcher_until = self.now + 1.2;
        self.activate_tab(target);
    }

    fn select_tab(&mut self, index: usize) {
        let ids: Vec<TabId> = self
            .active_browser()
            .tabs_in_order()
            .iter()
            .map(|tab| tab.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let index = index.min(ids.len() - 1);
        self.switcher_until = self.now + 1.2;
        self.activate_tab(ids[index]);
    }

    fn move_tab(&mut self, delta: isize) {
        let Some(focused) = self.focused else {
            return;
        };
        let browser = &mut self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser;
        let Some(index) = browser.tab_index(focused) else {
            return;
        };
        let len = browser.tabs_in_order().len() as isize;
        if len < 2 {
            return;
        }
        let target = (index as isize + delta).clamp(0, len - 1) as usize;
        if target == index || browser.move_tab(focused, target).is_err() {
            return;
        }
        self.chrome_hold_until = self.now + 1.2;
        self.toast(format!("Tab moved to {}", target + 1));
    }

    fn move_tab_to(&mut self, tab: TabId, index: usize) {
        let browser = &mut self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser;
        if browser.move_tab(tab, index).is_err() {
            return;
        }
        self.chrome_hold_until = self.now + 1.2;
        self.toast(format!("Tab moved to {}", index + 1));
    }

    fn move_tab_to_pane(&mut self, tab: TabId, target: TabId, axis: SplitAxis, new_first: bool) {
        let browser = &mut self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser;
        if browser
            .move_tab_to_pane(tab, target, axis, 0.5, new_first)
            .is_err()
        {
            self.toast("Could not move this tab".to_owned());
            return;
        }
        self.focused = Some(tab);
        self.chrome_hold_until = self.now + 1.2;
    }

    /// Move `tab` into another workspace (WS-09). The tab keeps its content,
    /// window binding and pending launch: only the owning workspace changes,
    /// so a running application is not disturbed. When the focused tab leaves,
    /// focus falls back to the first visible tab of this workspace; when the
    /// source pane is left without a visible tab, the first remaining tab is
    /// shown again.
    fn move_tab_to_workspace(&mut self, tab: TabId, workspace: WorkspaceId) {
        let target_name = self
            .workspaces
            .get(workspace)
            .map(|target| target.name.clone())
            .unwrap_or_default();
        if self
            .workspaces
            .move_tab_to_workspace(tab, workspace)
            .is_err()
        {
            self.toast("Could not move this tab".to_owned());
            return;
        }
        if self.focused == Some(tab) {
            let fallback = self
                .workspaces
                .active()
                .and_then(|active| active.browser.layout())
                .and_then(|layout| layout.leaves().first().copied())
                .or_else(|| {
                    self.workspaces.active().and_then(|active| {
                        active.browser.tabs_in_order().first().map(|next| next.id)
                    })
                });
            if let Some(next) = fallback {
                let browser = &mut self
                    .workspaces
                    .active_mut()
                    .expect("the shell always has an active workspace")
                    .browser;
                if browser.layout().is_none() {
                    let _ = browser.set_layout(velink_core::LayoutNode::Leaf { tab_id: next });
                }
                self.focused = Some(next);
            } else {
                self.focused = None;
                self.open_internal_tab(START_URL);
            }
        }
        self.audit
            .log("tab_move_workspace", &format!("{tab:?} -> {target_name}"));
        self.persist_now();
        self.toast(format!("Tab moved to {target_name}"));
    }

    fn split(&mut self, axis: SplitAxis) {
        let Some(current) = self.focused else {
            return;
        };
        let new_tab = self.add_internal_tab(START_URL);
        let browser = &mut self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser;
        if browser.split_tab(current, new_tab, axis, 0.5).is_err() {
            self.toast("Could not split this pane".to_owned());
            return;
        }
        self.focused = Some(new_tab);
        self.chrome_hold_until = self.now + 1.2;
    }

    fn new_workspace(&mut self) {
        let name = format!("Workspace {}", self.workspaces.len() + 1);
        let Ok(id) = self.workspaces.create(name) else {
            self.toast("Could not create a workspace".to_owned());
            return;
        };
        let _ = self.workspaces.switch(id);
        self.focused = None;
        self.open_internal_tab(START_URL);
        self.chrome_hold_until = self.now + 1.2;
    }

    fn switch_workspace(&mut self, id: WorkspaceId) {
        if self.workspaces.switch(id).is_err() {
            return;
        }
        self.focused = self
            .workspaces
            .active()
            .and_then(|workspace| workspace.browser.layout())
            .and_then(|layout| layout.leaves().first().copied());
        if self.focused.is_none() {
            self.open_internal_tab(START_URL);
        }
        self.chrome_hold_until = self.now + 1.2;
    }

    fn close_workspace(&mut self, id: WorkspaceId) {
        let was_active = self.workspaces.active_id() == Some(id);
        let tabs: Vec<(TabId, Option<u64>)> = self
            .workspaces
            .get(id)
            .map(|workspace| {
                workspace
                    .browser
                    .tabs()
                    .map(|tab| (tab.id, external_window_id(tab)))
                    .collect()
            })
            .unwrap_or_default();
        match self.workspaces.remove(id) {
            Ok(_) => {
                for (tab, window) in tabs {
                    if let Some(window) = window {
                        self.textures.remove(&window);
                    }
                    self.last_resize.remove(&tab);
                    self.closed_tabs.remove(&tab);
                    self.suspended_tabs.remove(&tab);
                    self.pending_launches.remove(&tab);
                    self.window_tabs.retain(|_, bound| *bound != tab);
                }
                if was_active {
                    self.focused = self
                        .workspaces
                        .active()
                        .and_then(|workspace| workspace.browser.layout())
                        .and_then(|layout| layout.leaves().first().copied());
                    if self.focused.is_none() {
                        self.open_internal_tab(START_URL);
                    }
                }
                self.toast("Workspace closed".to_owned());
            }
            Err(_) => self.toast("The last workspace cannot be closed".to_owned()),
        }
    }

    fn navigate(&mut self, input: &str) {
        let url = match navigation::normalize_with(input, self.settings.search_engine) {
            Ok(url) => url,
            Err(error) => {
                self.toast(format!("Cannot open: {error}"));
                return;
            }
        };
        let Some(focused) = self.focused else {
            self.open_internal_tab(&url);
            self.audit.log("navigate", &url);
            self.record_history(&url);
            self.toast(format!("Opened {url}"));
            return;
        };
        let target = self
            .active_browser()
            .tab(focused)
            .map(|tab| tab.target.clone());
        if let Some(ContentTarget::ExternalBrowser {
            window_id,
            host_command,
            ..
        }) = target
        {
            if host_command.is_some() {
                self.toast("Host apps have no address; open a new tab".to_owned());
                return;
            }
            let Some(window) = window_id.map(|id| id.0) else {
                self.toast("Browser is not running; reopen the tab first".to_owned());
                return;
            };
            let Some(mut session) = self.session.take() else {
                self.toast("Browser runtime is not running".to_owned());
                return;
            };
            let Some(requests) = navigation_requests(window, &url) else {
                self.session = Some(session);
                self.toast(
                    "URL contains characters that cannot be typed into the browser".to_owned(),
                );
                return;
            };
            let result = session.client().batch(&requests);
            self.session = Some(session);
            match result {
                Ok(()) => {
                    self.sent_modifiers[0] = false;
                    self.update_tab_url(focused, &url);
                    self.audit.log("navigate", &url);
                    self.record_history(&url);
                    self.toast(format!("Navigating to {url}"));
                }
                Err(error) => {
                    self.drop_session();
                    self.toast(format!("Navigation failed: {error}"));
                }
            }
            return;
        }
        let browser = &mut self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser;
        if let Some(tab) = browser.tab_mut(focused) {
            tab.title = navigation::title_for(&url);
            tab.target = ContentTarget::InternalPage { url: url.clone() };
        }
        self.audit.log("navigate", &url);
        self.record_history(&url);
        self.toast(format!("Requested {url} (web engine not connected)"));
    }

    fn open_palette(&mut self, mode: PaletteMode) {
        self.palette = Some(match mode {
            PaletteMode::Command => Palette::command(),
            PaletteMode::Url => {
                let prefill = self
                    .focused_url()
                    .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
                    .unwrap_or_default();
                Palette::url(prefill)
            }
            PaletteMode::WorkspaceName => Palette::workspace_name(
                self.workspaces
                    .active()
                    .map(|workspace| workspace.name.clone())
                    .unwrap_or_default(),
            ),
            PaletteMode::HostApp => Palette::host_app(),
            PaletteMode::EnvironmentPath => Palette::environment_path(
                self.workspaces
                    .active()
                    .and_then(|workspace| workspace.environment.as_ref())
                    .map(|environment| environment.path.clone())
                    .unwrap_or_default(),
            ),
        });
        self.chrome_open = true;
    }

    fn toast(&mut self, text: String) {
        self.toast = Some(Toast {
            text,
            until: self.now + 2.4,
        });
    }

    fn execute(&mut self, action: Action, ctx: &egui::Context) {
        self.palette = None;
        match action {
            Action::NewTab => {
                self.open_internal_tab(START_URL);
                self.chrome_hold_until = self.now + 1.2;
            }
            Action::NewTerminal => {
                self.open_terminal(None);
                self.chrome_hold_until = self.now + 1.2;
            }
            Action::OpenBrowser(kind) => self.open_browser(kind, false, false),
            Action::OpenPrivateBrowser(kind) => self.open_browser(kind, true, false),
            Action::OpenKioskBrowser(kind) => self.open_browser(kind, false, true),
            Action::PromptHostApp => {
                self.palette = Some(Palette::host_app());
                self.chrome_open = true;
            }
            Action::OpenHostApp { program, args } => self.open_host_app(&program, &args),
            Action::RelaunchHostApp(tab) => self.relaunch_host_app(tab),
            Action::OpenWorkspaceBrowser => {
                let kind = self
                    .workspaces
                    .active()
                    .and_then(|workspace| workspace.preferred_browser)
                    .unwrap_or(BrowserKind::Chromium);
                self.open_browser(kind, false, false);
            }
            Action::SetWorkspaceBrowser(kind) => {
                if let Some(workspace) = self.workspaces.active_mut() {
                    workspace.preferred_browser = kind;
                }
                self.toast(match kind {
                    Some(kind) => format!("Workspace browser: {}", browser_name(kind)),
                    None => "Workspace browser: automatic".to_owned(),
                });
            }
            Action::CloseFocusedTab => {
                if let Some(focused) = self.focused {
                    self.close_tab(focused);
                }
            }
            Action::CloseTab(id) => self.close_tab(id),
            Action::RestoreClosedTab => self.restore_closed_tab(),
            Action::ActivateTab(id) => self.activate_tab(id),
            Action::ReopenTab { tab, browser } => self.reopen_tab(tab, browser),
            Action::NextTab => self.cycle_tab(1),
            Action::PreviousTab => self.cycle_tab(-1),
            Action::MoveTabLeft => self.move_tab(-1),
            Action::MoveTabRight => self.move_tab(1),
            Action::ReorderTab { tab, index } => self.move_tab_to(tab, index),
            Action::MoveTabToWorkspace { tab, workspace } => {
                self.move_tab_to_workspace(tab, workspace);
            }
            Action::MoveTabToPane {
                tab,
                target,
                axis,
                new_first,
            } => self.move_tab_to_pane(tab, target, axis, new_first),
            Action::FocusUrl => self.open_palette(PaletteMode::Url),
            Action::Navigate(input) => self.navigate(&input),
            Action::Split(axis) => self.split(axis),
            Action::NewWorkspace => self.new_workspace(),
            Action::SwitchWorkspace(id) => self.switch_workspace(id),
            Action::CloseWorkspace(id) => self.close_workspace(id),
            Action::NextWorkspace => {
                if self.workspaces.next_workspace().is_some() {
                    let id = self.workspaces.active_id().expect("active workspace");
                    self.switch_workspace(id);
                }
            }
            Action::PreviousWorkspace => {
                if self.workspaces.previous_workspace().is_some() {
                    let id = self.workspaces.active_id().expect("active workspace");
                    self.switch_workspace(id);
                }
            }
            Action::ToggleSecurity => self.show_security = !self.show_security,
            Action::ToggleBookmark => self.toggle_bookmark(),
            Action::RenameWorkspacePrompt => {
                let name = self
                    .workspaces
                    .active()
                    .map(|workspace| workspace.name.clone())
                    .unwrap_or_default();
                self.palette = Some(Palette::workspace_name(name));
                self.chrome_open = true;
            }
            Action::RenameWorkspace(name) => {
                let Some(id) = self.workspaces.active_id() else {
                    return;
                };
                match self.workspaces.rename(id, &name) {
                    Ok(()) => {
                        self.audit.log("workspace_rename", &name);
                        self.toast("Workspace renamed".to_owned());
                    }
                    Err(_) => self.toast("Workspace name must not be empty".to_owned()),
                }
            }
            Action::OpenSettings => {
                self.palette = None;
                self.settings_firefox = self.settings.firefox_bin.clone().unwrap_or_default();
                self.settings_chromium = self.settings.chromium_bin.clone().unwrap_or_default();
                self.settings_theme = self.settings.theme;
                self.settings_search = self.settings.search_engine;
                self.settings_shortcuts = self.settings.shortcuts.clone();
                self.settings_open = true;
            }
            Action::AssociateEnvironmentPrompt => {
                self.open_palette(PaletteMode::EnvironmentPath);
            }
            Action::AssociateEnvironment(path) => self.associate_environment(&path),
            Action::ClearEnvironment => self.clear_environment(),
            Action::LaunchEnvironmentApp {
                environment,
                application,
            } => self.launch_environment_app(&environment, &application),
            Action::RelaunchEnvironmentApp(tab) => self.relaunch_environment_app(tab),
            Action::ToggleFullscreen => self.toggle_fullscreen(ctx),
            Action::ClearHistory => {
                self.history.clear();
                if let Err(error) = self.history.save(&self.history_path) {
                    eprintln!("velink: could not save history: {error}");
                }
                self.toast("History cleared".to_owned());
            }
            Action::ClearBookmarks => {
                self.bookmarks.clear();
                if let Err(error) = self.bookmarks.save(&self.bookmarks_path) {
                    eprintln!("velink: could not save bookmarks: {error}");
                }
                self.toast("Bookmarks cleared".to_owned());
            }
            Action::Detach => self.detach_session(ctx),
            Action::Suspend => self.set_suspended(true),
            Action::Resume => self.set_suspended(false),
            Action::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
    }

    /// Leave the compositor (and its windows) running and close the shell
    /// (SS-03). The record file written by [`BrowserSession::detach`] lets
    /// the next start rejoin the same windows instead of spawning a new
    /// compositor; quitting stops everything as before.
    fn detach_session(&mut self, ctx: &egui::Context) {
        let Some(mut session) = self.session.take() else {
            self.toast("No browser runtime to detach".to_owned());
            return;
        };
        match session.detach() {
            Ok(socket) => {
                self.audit
                    .log("session_detach", &socket.display().to_string());
                // `owned` is now false, so dropping the session below only
                // disconnects; the snapshot keeps the window bindings the
                // rejoining shell needs.
                drop(session);
                self.persist_now();
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Err(error) => {
                self.session = Some(session);
                self.toast(format!("Could not detach: {error}"));
            }
        }
    }

    /// Freeze or thaw the process behind the focused tab (SS-04 / SS-05).
    ///
    /// A window tab goes through the compositor, which knows the runtime
    /// handle; a local terminal owns its PTY in this process, so its tree is
    /// signalled directly.
    /// Title as shown in the tab bar, palette and window chrome.
    fn shown_title(&self, tab: &Tab) -> String {
        display_title(&tab.title, self.suspended_tabs.contains(&tab.id))
    }

    fn set_suspended(&mut self, suspend: bool) {
        let verb = if suspend { "Suspend" } else { "Resume" };
        let Some(tab) = self.focused else {
            self.toast(format!("{verb}: no focused tab"));
            return;
        };
        if let Some(state) = self.terminals.get_mut(&tab) {
            let pid = match &state.backend {
                TerminalBackend::Local(pty) => pty.pid(),
                TerminalBackend::Remote(_) => {
                    self.toast(format!("{verb}: remote terminals are managed by exkes"));
                    return;
                }
            };
            let result = if suspend {
                velink_runtime::suspend_pid(pid)
            } else {
                velink_runtime::resume_pid(pid)
            };
            match result {
                Ok(()) => {
                    Self::mark_suspended(&mut self.suspended_tabs, tab, suspend);
                    self.audit
                        .log("terminal_suspend", &format!("{tab:?} suspend={suspend}"));
                    self.toast(if suspend {
                        "Terminal suspended".to_owned()
                    } else {
                        "Terminal resumed".to_owned()
                    });
                }
                Err(error) => self.toast(format!("{verb} failed: {error}")),
            }
            return;
        }
        let Some(window) = self.active_browser().tab(tab).and_then(external_window_id) else {
            self.toast(format!("{verb}: this tab has no application process"));
            return;
        };
        let Some(session) = self.session.as_mut() else {
            self.toast(format!("{verb}: no browser runtime"));
            return;
        };
        let result = if suspend {
            session.client().suspend(window)
        } else {
            session.client().resume(window)
        };
        match result {
            Ok(()) => {
                Self::mark_suspended(&mut self.suspended_tabs, tab, suspend);
                self.audit
                    .log("app_suspend", &format!("{window} suspend={suspend}"));
                self.toast(if suspend {
                    "Application suspended".to_owned()
                } else {
                    "Application resumed".to_owned()
                });
            }
            Err(error) => self.toast(format!("{verb} failed: {error}")),
        }
    }

    /// Record or clear the frozen mark. Only successful suspend/resume calls
    /// reach here, so the mark always reflects the real process state.
    fn mark_suspended(suspended: &mut HashSet<TabId>, tab: TabId, suspend: bool) {
        if suspend {
            suspended.insert(tab);
        } else {
            suspended.remove(&tab);
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let palette_open = self.palette.is_some();
        if pressed(ctx, Modifiers::NONE, Key::Escape) {
            if self.settings_open {
                self.settings_open = false;
            } else if palette_open {
                self.palette = None;
            } else {
                self.chrome_open = false;
            }
            return;
        }
        if self.settings_open {
            return;
        }
        if self.action_pressed(ctx, "settings.open") {
            self.palette = None;
            self.settings_firefox = self.settings.firefox_bin.clone().unwrap_or_default();
            self.settings_chromium = self.settings.chromium_bin.clone().unwrap_or_default();
            self.settings_theme = self.settings.theme;
            self.settings_search = self.settings.search_engine;
            self.settings_shortcuts = self.settings.shortcuts.clone();
            self.settings_open = true;
            return;
        }
        if self.action_pressed(ctx, "fullscreen.toggle") {
            self.toggle_fullscreen(ctx);
            return;
        }
        if self.action_pressed(ctx, "palette.command") {
            if palette_open {
                self.palette = None;
            } else {
                self.open_palette(PaletteMode::Command);
            }
            return;
        }
        if palette_open {
            // Typing into the palette must not trigger shell shortcuts.
            return;
        }

        if self.action_pressed(ctx, "workspace.new") {
            self.new_workspace();
        } else if self.action_pressed(ctx, "split.vertical") {
            self.split(SplitAxis::Vertical);
        } else if self.action_pressed(ctx, "security.toggle") {
            self.show_security = !self.show_security;
        } else if self.action_pressed(ctx, "bookmark.toggle") {
            self.toggle_bookmark();
        } else if self.action_pressed(ctx, "tab.reopen") {
            self.restore_closed_tab();
        } else if self.action_pressed(ctx, "workspace.rename") {
            let name = self
                .workspaces
                .active()
                .map(|workspace| workspace.name.clone())
                .unwrap_or_default();
            self.palette = Some(Palette::workspace_name(name));
            self.chrome_open = true;
        } else if self.action_pressed(ctx, "tab.move_left") {
            self.move_tab(-1);
        } else if self.action_pressed(ctx, "tab.move_right") {
            self.move_tab(1);
        } else if self.action_pressed(ctx, "tab.previous") {
            self.cycle_tab(-1);
        } else if self.action_pressed(ctx, "tab.new") {
            self.open_internal_tab(START_URL);
            self.chrome_hold_until = self.now + 1.2;
        } else if self.action_pressed(ctx, "tab.close") {
            if let Some(focused) = self.focused {
                self.close_tab(focused);
            }
        } else if self.action_pressed(ctx, "url.focus") {
            self.open_palette(PaletteMode::Url);
        } else if self.action_pressed(ctx, "split.horizontal") {
            self.split(SplitAxis::Horizontal);
        } else if self.action_pressed(ctx, "tab.next") {
            self.cycle_tab(1);
        } else if self.action_pressed(ctx, "app.suspend") {
            self.execute(Action::Suspend, ctx);
        } else if self.action_pressed(ctx, "app.resume") {
            self.execute(Action::Resume, ctx);
        } else if self.action_pressed(ctx, "session.detach") {
            self.execute(Action::Detach, ctx);
        } else if self.action_pressed(ctx, "app.quit") {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else {
            for (key, index) in [
                (Key::Num1, 0),
                (Key::Num2, 1),
                (Key::Num3, 2),
                (Key::Num4, 3),
                (Key::Num5, 4),
                (Key::Num6, 5),
                (Key::Num7, 6),
                (Key::Num8, 7),
            ] {
                if pressed(ctx, Modifiers::CTRL, key) {
                    self.select_tab(index);
                    return;
                }
            }
            if pressed(ctx, Modifiers::CTRL, Key::Num9) {
                self.select_tab(usize::MAX);
            }
        }
    }

    /// Whether the configured binding for `action` fired. Unresolvable
    /// actions never fire, so a bad override cannot panic the shell.
    fn action_pressed(&mut self, ctx: &egui::Context, action: &str) -> bool {
        let Some(binding) = shortcuts::resolve(&self.settings.shortcuts, action) else {
            return false;
        };
        pressed(ctx, binding.modifiers, binding.key)
    }

    fn update_chrome_state(&mut self, ctx: &egui::Context) {
        let pointer = ctx.input(|input| input.pointer.hover_pos());
        let near_top = pointer.is_some_and(|position| position.y < 6.0);
        let inside_bar = pointer.is_some_and(|position| position.y < 54.0);
        if near_top {
            self.chrome_open = true;
        }
        if !inside_bar && self.now >= self.chrome_hold_until {
            self.chrome_open = false;
        }
    }

    fn chrome_visible(&self, ctx: &egui::Context) -> bool {
        self.chrome_open
            || self.palette.is_some()
            || self.now < self.chrome_hold_until
            || ctx.input(|input| input.modifiers.ctrl)
    }

    fn upload_frame(&mut self, ctx: &egui::Context, window: u64, frame: velink_ipc::Frame) {
        let width = frame.header.width as usize;
        let height = frame.header.height as usize;
        if width == 0 || height == 0 {
            return;
        }
        let (region_x, region_y, region_width, region_height) = frame.header.region();
        if region_width == 0 || region_height == 0 {
            return;
        }
        let Some(rgba) = frame.to_rgba_opaque() else {
            return;
        };
        let full =
            region_x == 0 && region_y == 0 && region_width == width && region_height == height;
        let image = egui::ColorImage::from_rgba_unmultiplied([region_width, region_height], &rgba);
        if let Some(entry) = self.textures.get_mut(&window) {
            if full {
                entry.texture.set(image, egui::TextureOptions::LINEAR);
                entry.size = (width as u32, height as u32);
            } else if entry.size == (width as u32, height as u32) {
                entry.texture.set_partial(
                    [region_x, region_y],
                    image,
                    egui::TextureOptions::LINEAR,
                );
            } else {
                // No texture of this size: leave the generation alone so the
                // next poll asks for a full frame.
                return;
            }
            entry.generation = frame.header.generation;
            entry.last_used = self.now;
        } else if full {
            let texture = ctx.load_texture(
                format!("velink-frame-{window}"),
                image,
                egui::TextureOptions::LINEAR,
            );
            self.textures.insert(
                window,
                TextureEntry {
                    generation: frame.header.generation,
                    size: (width as u32, height as u32),
                    texture,
                    last_used: self.now,
                },
            );
        }
    }

    /// Drop the least recently used hidden textures until the pixel budget
    /// is met. Visible textures are never evicted; they are re-fetched as a
    /// full frame when shown again.
    fn enforce_texture_budget(&mut self, visible: &HashSet<u64>) {
        let sizes: HashMap<u64, (u64, f64)> = self
            .textures
            .iter()
            .map(|(id, entry)| {
                (
                    *id,
                    (
                        u64::from(entry.size.0) * u64::from(entry.size.1),
                        entry.last_used,
                    ),
                )
            })
            .collect();
        for id in texture_evictions(&sizes, visible, TEXTURE_BUDGET_PIXELS) {
            self.textures.remove(&id);
        }
    }

    /// Fetch a frame, asking for the whole surface when no texture of the
    /// right size exists yet. Partial frames only make sense on top of one.
    fn fetch_window_frame(
        &mut self,
        session: &mut BrowserSession,
        window: &velink_ipc::WindowInfo,
    ) -> std::io::Result<Option<velink_ipc::Frame>> {
        let needs_full = self
            .textures
            .get(&window.id)
            .is_none_or(|entry| entry.size != (window.width, window.height));
        if needs_full {
            session.client().frame_full(window.id)
        } else {
            session.client().frame(window.id)
        }
    }

    fn sync_browser(&mut self, ctx: &egui::Context) {
        if self.session.is_none() {
            return;
        }
        let mut session = self.session.take().expect("session was checked");
        let windows = match session.client().list_windows() {
            Ok(windows) => windows,
            Err(error) => {
                self.drop_session();
                drop(session);
                self.toast(format!("Browser runtime stopped: {error}"));
                return;
            }
        };

        let tabs: Vec<(TabId, u64, Option<u64>)> = self
            .active_browser()
            .tabs_in_order()
            .iter()
            .filter_map(|tab| match &tab.target {
                ContentTarget::ExternalBrowser {
                    launch_request_id,
                    window_id,
                    ..
                } => Some((tab.id, launch_request_id.0, window_id.map(|id| id.0))),
                ContentTarget::InternalPage { .. }
                | ContentTarget::Terminal { .. }
                | ContentTarget::RemoteTerminal { .. } => None,
            })
            .collect();
        let visible: HashSet<TabId> = self
            .active_browser()
            .layout()
            .map(|layout| layout.leaves().into_iter().collect())
            .unwrap_or_default();
        let visible_windows: HashSet<u64> = self
            .active_browser()
            .visible_tabs()
            .iter()
            .filter_map(|tab| external_window_id(tab))
            .collect();

        let mut bound: Vec<(TabId, u64)> = Vec::new();
        let mut associations: Vec<(u64, TabId)> = Vec::new();
        let mut failure: Option<String> = None;
        for (tab_id, launch, window_id) in tabs {
            let window = match window_id {
                Some(id) => windows.iter().find(|window| window.id == id),
                None => windows.iter().find(|window| window.launch == Some(launch)),
            };
            let Some(window) = window else {
                // No matching window: either the binding died with its
                // session (drop_session clears it and marks the tab closed)
                // or the launch is still in flight. Only keep waiting while
                // the launch is pending; otherwise the tab can never bind.
                if window_id.is_some() || !self.pending_launches.contains_key(&tab_id) {
                    self.closed_tabs.insert(tab_id);
                }
                continue;
            };
            self.closed_tabs.remove(&tab_id);
            if window.generation > 0 {
                self.pending_launches.remove(&tab_id);
            }
            bound.push((tab_id, window.id));

            {
                let browser = &mut self
                    .workspaces
                    .active_mut()
                    .expect("the shell always has an active workspace")
                    .browser;
                if let Some(tab) = browser.tab_mut(tab_id) {
                    if let ContentTarget::ExternalBrowser {
                        window_id,
                        surface_id,
                        ..
                    } = &mut tab.target
                    {
                        if window_id.is_none() {
                            *window_id = Some(ManagedWindowId(window.id));
                            *surface_id = Some(SurfaceId(window.id));
                            associations.push((window.id, tab_id));
                        }
                    }
                    if !window.title.is_empty() && tab.title != window.title {
                        tab.title.clone_from(&window.title);
                    }
                }
            }

            if !visible.contains(&tab_id) {
                continue;
            }
            let current = self.textures.get(&window.id).map(|entry| entry.generation);
            if current == Some(window.generation) {
                continue;
            }
            match self.fetch_window_frame(&mut session, window) {
                Ok(Some(frame)) => self.upload_frame(ctx, window.id, frame),
                Ok(None) => {}
                Err(error) => {
                    failure = Some(error.to_string());
                    break;
                }
            }
        }

        if let Some(message) = failure {
            self.drop_session();
            drop(session);
            self.toast(format!("Browser runtime stopped: {message}"));
            return;
        }

        for (window, tab) in associations {
            self.window_tabs.insert(window, tab);
        }

        // A browser can open additional toplevels (new windows, dialogs).
        // Give each ordinary window a tab; dialogs belong to their parent.
        for window in &windows {
            if window.popup || window.dialog || !window.mapped || window.generation == 0 {
                continue;
            }
            if self.window_tabs.contains_key(&window.id) || window.launch.is_some() {
                continue;
            }
            let title = if window.title.is_empty() {
                "Browser window".to_owned()
            } else {
                window.title.clone()
            };
            let tab = self.add_external_tab(
                0,
                Some(window.id),
                "about:blank".to_owned(),
                title,
                None,
                None,
                None,
            );
            self.window_tabs.insert(window.id, tab);
        }

        let mut popups: HashMap<u64, Vec<PopupInfo>> = HashMap::new();
        let mut live: HashSet<u64> = HashSet::new();
        let by_id: HashMap<u64, &velink_ipc::WindowInfo> =
            windows.iter().map(|window| (window.id, window)).collect();
        for window in &windows {
            live.insert(window.id);
            if !window.popup || !window.mapped {
                continue;
            } // Flatten nested popups (submenus) onto the owning toplevel.
            let mut x = window.x;
            let mut y = window.y;
            let mut parent = window.parent;
            let mut depth = 0;
            while let Some(id) = parent {
                let Some(info) = by_id.get(&id) else {
                    parent = None;
                    break;
                };
                if !info.popup {
                    break;
                }
                x += info.x;
                y += info.y;
                parent = info.parent;
                depth += 1;
                if depth > 16 {
                    parent = None;
                    break;
                }
            }
            let Some(root) = parent else {
                continue;
            };
            if !by_id.get(&root).is_some_and(|info| !info.popup) {
                continue;
            }
            if !visible_windows.contains(&root) {
                continue;
            }
            popups.entry(root).or_default().push(PopupInfo {
                id: window.id,
                x,
                y,
                width: window.width,
                height: window.height,
                grabbed: window.grabbed,
            });
        }
        for list in popups.values_mut() {
            list.sort_by_key(|popup| popup.id);
        }
        for info in popups.values().flatten() {
            let Some(window) = windows.iter().find(|window| window.id == info.id) else {
                continue;
            };
            let current = self.textures.get(&window.id).map(|entry| entry.generation);
            if current == Some(window.generation) {
                continue;
            }
            if let Ok(Some(frame)) = self.fetch_window_frame(&mut session, window) {
                self.upload_frame(ctx, window.id, frame);
            }
        }
        self.textures.retain(|window, _| live.contains(window));
        self.popups = popups;

        // Dialogs are toplevels with a parent: they never get a tab and are
        // drawn centered over the owning tab. Nested dialogs attach to the
        // nearest ordinary toplevel.
        let mut dialogs: HashMap<u64, Vec<DialogInfo>> = HashMap::new();
        for window in &windows {
            if !window.dialog || window.popup || window.generation == 0 {
                continue;
            }
            let mut parent = window.parent;
            let mut depth = 0;
            while let Some(id) = parent {
                let Some(info) = by_id.get(&id) else {
                    parent = None;
                    break;
                };
                if !info.popup && !info.dialog {
                    break;
                }
                parent = info.parent;
                depth += 1;
                if depth > 16 {
                    parent = None;
                    break;
                }
            }
            let Some(root) = parent else {
                continue;
            };
            if !by_id
                .get(&root)
                .is_some_and(|info| !info.popup && !info.dialog)
            {
                continue;
            }
            if !visible_windows.contains(&root) {
                continue;
            }
            dialogs.entry(root).or_default().push(DialogInfo {
                id: window.id,
                modal: window.modal,
            });
        }
        for list in dialogs.values_mut() {
            list.sort_by_key(|dialog| dialog.id);
        }
        for dialog in dialogs.values().flatten() {
            let Some(window) = windows.iter().find(|window| window.id == dialog.id) else {
                continue;
            };
            let current = self.textures.get(&window.id).map(|entry| entry.generation);
            if current == Some(window.generation) {
                continue;
            }
            if let Ok(Some(frame)) = self.fetch_window_frame(&mut session, window) {
                self.upload_frame(ctx, window.id, frame);
            }
        }
        self.dialogs = dialogs;

        // Hidden tabs should not keep animating. Report the window set that
        // is actually drawn (visible tab roots plus their popups/dialogs).
        let mut roots = visible_windows.clone();
        for (tab, window) in &bound {
            if visible.contains(tab) {
                roots.insert(*window);
            }
        }
        let shown = shown_windows(&windows, &roots);
        for window in &shown {
            if let Some(entry) = self.textures.get_mut(window) {
                entry.last_used = self.now;
            }
        }
        self.enforce_texture_budget(&shown);
        if self.visible_windows.as_ref() != Some(&shown) || self.now >= self.next_visibility_check {
            let mut ids: Vec<u64> = shown.iter().copied().collect();
            ids.sort_unstable();
            if session.client().set_visible(&ids).is_ok() {
                self.visible_windows = Some(shown);
                self.next_visibility_check = self.now + 2.0;
            }
        }

        let desired = self
            .focused_tab()
            .and_then(external_window_id)
            .map(|base| self.keyboard_target(base));
        if desired != self.input_focus {
            if let Some(previous) = self.input_focus {
                if self.ime_composing {
                    let _ = session.client().request(&velink_ipc::Request::Preedit {
                        window: previous,
                        text: String::new(),
                        cursor: 0,
                    });
                    self.ime_composing = false;
                }
                for (index, code) in [29_u32, 42, 56, 125].into_iter().enumerate() {
                    if self.sent_modifiers[index] {
                        let _ = session.client().request(&velink_ipc::Request::Key {
                            window: previous,
                            keycode: code,
                            pressed: false,
                        });
                    }
                }
                let _ = session
                    .client()
                    .request(&velink_ipc::Request::PointerLeave { window: previous });
            }
            self.sent_modifiers = [false; 4];
            self.pointer_inside = false;
            if let Some(window) = desired {
                let _ = session
                    .client()
                    .request(&velink_ipc::Request::Focus { window });
            }
            self.input_focus = desired;
        }

        if let Some(layout) = self.active_browser().layout() {
            let panes = layout::panes(layout, ctx.screen_rect());
            for pane in panes {
                let Some((_, window)) = bound.iter().find(|(tab, _)| *tab == pane.tab_id) else {
                    continue;
                };
                let width = pane.rect.width().round().max(64.0) as u32;
                let height = pane.rect.height().round().max(64.0) as u32;
                if self.last_resize.get(&pane.tab_id) == Some(&(width, height)) {
                    continue;
                }
                if session.client().resize(*window, width, height).is_ok() {
                    self.last_resize.insert(pane.tab_id, (width, height));
                }
            }
        }

        self.session = Some(session);
    }

    fn focused_external(&self, area: Rect) -> Option<(u64, Rect)> {
        let tab = self.focused_tab()?;
        let window = external_window_id(tab)?;
        let panes = layout::panes(self.active_browser().layout()?, area);
        let pane = panes.into_iter().find(|pane| pane.tab_id == tab.id)?;
        Some((window, pane.rect))
    }

    fn focused_terminal(&self, area: Rect) -> Option<(TabId, Rect)> {
        let tab = self.focused_tab()?;
        if !matches!(tab.target, ContentTarget::Terminal { .. }) {
            return None;
        }
        let panes = layout::panes(self.active_browser().layout()?, area);
        let pane = panes.into_iter().find(|pane| pane.tab_id == tab.id)?;
        Some((tab.id, pane.rect))
    }

    fn window_layout(&self, window: u64, pane: Rect) -> (Rect, f32) {
        let (width, height) = self
            .textures
            .get(&window)
            .map(|entry| entry.size)
            .unwrap_or((0, 0));
        if width == 0 || height == 0 {
            return (pane, 1.0);
        }
        let scale = (pane.width() / width as f32).min(pane.height() / height as f32);
        (
            Rect::from_center_size(
                pane.center(),
                vec2(width as f32 * scale, height as f32 * scale),
            ),
            scale,
        )
    }

    fn popup_rect(&self, popup: &PopupInfo, image: Rect, scale: f32) -> Rect {
        let (width, height) = self
            .textures
            .get(&popup.id)
            .map(|entry| entry.size)
            .unwrap_or((popup.width, popup.height));
        Rect::from_min_size(
            pos2(
                image.left() + popup.x as f32 * scale,
                image.top() + popup.y as f32 * scale,
            ),
            vec2(width as f32 * scale, height as f32 * scale),
        )
    }

    /// Terminal input: printable text and IME commits go to the PTY as
    /// bytes; special keys map to escape sequences. Physical keys are
    /// suppressed while an IME composition is in flight.
    fn capture_terminal_input(&mut self, ctx: &egui::Context, tab: TabId, rect: Rect) {
        ctx.output_mut(|output| {
            output.ime = Some(egui::output::IMEOutput {
                rect,
                cursor_rect: Rect::from_min_size(
                    pos2(rect.left(), rect.bottom() - 2.0),
                    vec2(2.0, 2.0),
                ),
            });
        });
        let events = ctx.input(|input| input.events.clone());
        // Alt+key also arrives as a plain text event on some platforms;
        // the key branch encodes it with an ESC prefix instead.
        let alt_held = ctx.input(|input| input.modifiers.alt);
        let mut committed: Vec<String> = Vec::new();
        for event in &events {
            if let Event::Ime(egui::ImeEvent::Commit(text)) = event {
                if !text.is_empty() {
                    committed.push(text.clone());
                }
            }
        }
        let mut output: Vec<u8> = Vec::new();
        // Mouse tracking (DECSET 1000/1002/1003) reports the pointer to
        // the application; without it the events keep their UI meaning.
        if let Some((mode, sgr, cols, rows)) = self.terminals.get(&tab).map(|state| {
            (
                state.screen.mouse_mode(),
                state.screen.mouse_sgr(),
                state.screen.cols(),
                state.screen.rows(),
            )
        }) {
            // Mouse-report geometry must match the drawn glyphs, so it
            // uses the same zoomed font.
            let zoom = self
                .terminals
                .get(&tab)
                .map(|state| state.font_scale)
                .unwrap_or(1.0);
            let font_id = egui::FontId::monospace(TERM_FONT_SIZE * zoom);
            let (char_width, row_height) = ctx.fonts(|fonts| {
                (
                    fonts.glyph_width(&font_id, 'M').max(1.0),
                    fonts.row_height(&font_id).max(1.0),
                )
            });
            let geom = TermGeometry {
                origin: pos2(rect.left() + 4.0, rect.top() + 4.0),
                char_width,
                row_height,
                cols,
                rows,
            };
            let (hover, held) = ctx.input(|input| {
                let held = if input.pointer.primary_down() {
                    Some(0)
                } else if input.pointer.middle_down() {
                    Some(1)
                } else if input.pointer.secondary_down() {
                    Some(2)
                } else {
                    None
                };
                (input.pointer.hover_pos(), held)
            });
            output.extend_from_slice(&terminal_mouse_reports(
                mode, sgr, geom, hover, held, &events,
            ));
        }
        let mut scroll: i32 = 0;
        for event in events {
            match event {
                Event::Ime(ime) => {
                    self.ime_composing = ime_composing(&ime, self.ime_composing);
                    match ime {
                        egui::ImeEvent::Commit(text) => {
                            output.extend_from_slice(text.as_bytes());
                            if let Some(state) = self.terminals.get_mut(&tab) {
                                state.preedit.clear();
                            }
                        }
                        egui::ImeEvent::Preedit(text) => {
                            if let Some(state) = self.terminals.get_mut(&tab) {
                                state.preedit = text;
                            }
                        }
                        egui::ImeEvent::Enabled | egui::ImeEvent::Disabled => {}
                    }
                }
                Event::Text(text) => {
                    // While quick-find is open, typing edits the query
                    // instead of reaching the application.
                    if self
                        .terminals
                        .get(&tab)
                        .is_some_and(|state| state.find.is_some())
                    {
                        if let Some(state) = self.terminals.get_mut(&tab) {
                            if let Some(find) = &mut state.find {
                                find.query.push_str(&text);
                            }
                            refresh_find(&mut *state);
                            reveal_find_match(&mut *state);
                        }
                        continue;
                    }
                    // Skip text that already arrived as an IME commit, and
                    // text produced by Alt+key: the key event already sent
                    // the ESC-prefixed form.
                    if alt_held {
                        continue;
                    }
                    if !committed.iter().any(|commit| commit == &text) {
                        output.extend_from_slice(text.as_bytes());
                    }
                }
                Event::Paste(text) => {
                    // Bracketed paste when the application asked for it;
                    // raw paste otherwise, keeping every copied byte.
                    if self
                        .terminals
                        .get(&tab)
                        .is_some_and(|state| state.screen.bracketed_paste())
                    {
                        output.extend_from_slice(b"\x1b[200~");
                        output.extend_from_slice(text.as_bytes());
                        output.extend_from_slice(b"\x1b[201~");
                    } else {
                        output.extend_from_slice(text.as_bytes());
                    }
                }
                Event::Key {
                    key,
                    pressed,
                    modifiers,
                    ..
                } => {
                    if !pressed {
                        continue;
                    }
                    if matches!(key, Key::F) && modifiers.ctrl && modifiers.shift {
                        // Quick-find opens on Ctrl+Shift+F and takes over
                        // typing until Escape closes it.
                        if let Some(state) = self.terminals.get_mut(&tab) {
                            state.find = Some(FindState {
                                query: String::new(),
                                matches: Vec::new(),
                                current: 0,
                            });
                        }
                        continue;
                    }
                    if self
                        .terminals
                        .get(&tab)
                        .is_some_and(|state| state.find.is_some())
                    {
                        let mut handled = true;
                        if let Some(state) = self.terminals.get_mut(&tab) {
                            match key {
                                Key::Escape => state.find = None,
                                Key::Backspace => {
                                    if let Some(find) = &mut state.find {
                                        find.query.pop();
                                    }
                                    refresh_find(&mut *state);
                                }
                                Key::Enter => {
                                    if let Some(find) = &state.find
                                        && !find.matches.is_empty()
                                    {
                                        let len = find.matches.len();
                                        let next = if modifiers.shift {
                                            find.current.checked_sub(1).unwrap_or(len - 1)
                                        } else {
                                            (find.current + 1) % len
                                        };
                                        if let Some(find) = &mut state.find {
                                            find.current = next;
                                        }
                                        reveal_find_match(&mut *state);
                                    }
                                }
                                _ => handled = false,
                            }
                        }
                        if handled {
                            continue;
                        }
                    }
                    if is_selection_copy(key, modifiers) {
                        // Ctrl+Shift+C copies the selection. With none it
                        // falls through, so plain Ctrl+C still interrupts.
                        let text = self.terminals.get(&tab).and_then(|state| {
                            let (anchor, end) = state.sel_anchor.zip(state.sel_end)?;
                            Some(state.screen.selected_text(anchor, end))
                        });
                        if let Some(text) = text.filter(|text| !text.is_empty()) {
                            ctx.copy_text(text);
                            continue;
                        }
                    }
                    if let Some(step) = zoom_step(key, modifiers) {
                        // Font zoom never reaches the application.
                        if let Some(state) = self.terminals.get_mut(&tab) {
                            state.font_scale = zoom_scale(state.font_scale, step);
                        }
                        continue;
                    }
                    if matches!(key, Key::PageUp | Key::PageDown)
                        && modifiers.shift
                        && !modifiers.ctrl
                        && !modifiers.command
                    {
                        // Shift+PageUp/PageDown scrolls history; the plain
                        // keys go to the application (less, vim, ...).
                        let rows = self
                            .terminals
                            .get(&tab)
                            .map(|state| state.screen.rows() as i32 - 1)
                            .unwrap_or(24)
                            .max(1);
                        scroll += if key == Key::PageUp { rows } else { -rows };
                        continue;
                    }
                    let app_cursor_keys = self
                        .terminals
                        .get(&tab)
                        .is_some_and(|state| state.screen.app_cursor_keys());
                    if let Some(bytes) =
                        terminal_key_bytes(key, modifiers, self.ime_composing, app_cursor_keys)
                    {
                        output.extend_from_slice(&bytes);
                    }
                }
                _ => {}
            }
        }
        if scroll != 0 {
            if let Some(state) = self.terminals.get_mut(&tab) {
                state.screen.scroll(scroll);
            }
        }
        if output.is_empty() {
            return;
        }
        if let Some(state) = self.terminals.get_mut(&tab) {
            let _ = state.write(&output);
        }
    }

    fn keyboard_target(&self, base: u64) -> u64 {
        let mut window = base;
        for _ in 0..16 {
            if let Some(popup) = self
                .popups
                .get(&window)
                .and_then(|popups| popups.iter().rev().find(|popup| popup.grabbed))
            {
                return popup.id;
            }
            let Some(dialog) = self
                .dialogs
                .get(&window)
                .and_then(|dialogs| dialogs.iter().rev().find(|dialog| dialog.modal))
            else {
                break;
            };
            window = dialog.id;
        }
        window
    }

    fn pointer_target(
        &self,
        base: u64,
        pane: Rect,
        position: egui::Pos2,
    ) -> Option<(u64, f64, f64)> {
        let (image, scale) = self.window_layout(base, pane);
        self.hit_window(base, image, scale, position, 0)
    }

    /// Resolve the window under `position`, honoring dialogs and menus.
    /// Returns the window and surface-local coordinates.
    fn hit_window(
        &self,
        window: u64,
        image: Rect,
        scale: f32,
        position: egui::Pos2,
        depth: usize,
    ) -> Option<(u64, f64, f64)> {
        if depth > 16 || scale <= 0.0 {
            return None;
        }
        // Dialogs sit above their parent, and their menus above them.
        if let Some(dialogs) = self.dialogs.get(&window) {
            for dialog in dialogs.iter().rev() {
                let (width, height) = self
                    .textures
                    .get(&dialog.id)
                    .map(|entry| entry.size)
                    .unwrap_or((0, 0));
                if width == 0 || height == 0 {
                    continue;
                }
                let rect = Rect::from_center_size(
                    image.center(),
                    vec2(width as f32 * scale, height as f32 * scale),
                );
                if let Some(hit) = self.hit_popup(dialog.id, rect, scale, position) {
                    return Some(hit);
                }
                if rect.contains(position) {
                    return Some((
                        dialog.id,
                        ((position.x - rect.left()) / scale) as f64,
                        ((position.y - rect.top()) / scale) as f64,
                    ));
                }
            }
            // A modal dialog swallows input outside its own rectangle.
            if dialogs.iter().any(|dialog| dialog.modal) {
                return None;
            }
        }
        if let Some(hit) = self.hit_popup(window, image, scale, position) {
            return Some(hit);
        }
        image.contains(position).then(|| {
            (
                window,
                ((position.x - image.left()) / scale) as f64,
                ((position.y - image.top()) / scale) as f64,
            )
        })
    }

    fn hit_popup(
        &self,
        window: u64,
        image: Rect,
        scale: f32,
        position: egui::Pos2,
    ) -> Option<(u64, f64, f64)> {
        let popups = self.popups.get(&window)?;
        if let Some(grabbed) = popups.iter().rev().find(|popup| popup.grabbed) {
            let rect = self.popup_rect(grabbed, image, scale);
            return Some((
                grabbed.id,
                ((position.x - rect.left()) / scale) as f64,
                ((position.y - rect.top()) / scale) as f64,
            ));
        }
        for popup in popups.iter().rev() {
            let rect = self.popup_rect(popup, image, scale);
            if rect.contains(position) {
                return Some((
                    popup.id,
                    ((position.x - rect.left()) / scale) as f64,
                    ((position.y - rect.top()) / scale) as f64,
                ));
            }
        }
        None
    }

    fn queue_modifier_changes(
        &mut self,
        requests: &mut Vec<velink_ipc::Request>,
        window: u64,
        modifiers: Modifiers,
    ) {
        const CODES: [u32; 4] = [29, 42, 56, 125];
        let wanted = [
            modifiers.ctrl,
            modifiers.shift,
            modifiers.alt,
            modifiers.mac_cmd,
        ];
        for (index, code) in CODES.into_iter().enumerate() {
            if wanted[index] != self.sent_modifiers[index] {
                requests.push(velink_ipc::Request::Key {
                    window,
                    keycode: code,
                    pressed: wanted[index],
                });
                self.sent_modifiers[index] = wanted[index];
            }
        }
    }

    fn release_modifiers(&mut self) {
        if self.sent_modifiers.iter().all(|pressed| !pressed) {
            return;
        }
        let Some(window) = self.input_focus else {
            self.sent_modifiers = [false; 4];
            return;
        };
        let Some(mut session) = self.session.take() else {
            self.sent_modifiers = [false; 4];
            return;
        };
        for (index, code) in [29_u32, 42, 56, 125].into_iter().enumerate() {
            if self.sent_modifiers[index] {
                let _ = session.client().request(&velink_ipc::Request::Key {
                    window,
                    keycode: code,
                    pressed: false,
                });
            }
        }
        self.sent_modifiers = [false; 4];
        self.session = Some(session);
    }

    fn capture_input(&mut self, ctx: &egui::Context) {
        if self.palette.is_some() {
            self.release_modifiers();
            self.ime_composing = false;
            return;
        }
        if self.settings_open {
            self.release_modifiers();
            self.ime_composing = false;
            return;
        }
        if !ctx.input(|input| input.focused) {
            self.release_modifiers();
            self.ime_composing = false;
            return;
        }
        if let Some((tab, rect)) = self.focused_terminal(ctx.screen_rect()) {
            self.capture_terminal_input(ctx, tab, rect);
            return;
        }
        let Some((window, rect)) = self.focused_external(ctx.screen_rect()) else {
            self.release_modifiers();
            self.ime_composing = false;
            return;
        };
        // Ask the OS input method to target this window. The composition
        // result comes back as IME events below and is forwarded through the
        // text-input channel; other widgets (palette, settings) set their
        // own IME state when they have focus instead.
        ctx.output_mut(|output| {
            output.ime = Some(egui::output::IMEOutput {
                rect,
                cursor_rect: Rect::from_min_size(
                    pos2(rect.left(), rect.bottom() - 2.0),
                    vec2(2.0, 2.0),
                ),
            });
        });
        let Some(mut session) = self.session.take() else {
            return;
        };

        let modifiers = ctx.input(|input| input.modifiers);
        let hover = ctx.input(|input| input.pointer.hover_pos());
        let events = ctx.input(|input| input.events.clone());
        let mut requests = Vec::new();
        let mut pointer_inside = self.pointer_inside;
        let mut clipboard = None;
        let keyboard = self.keyboard_target(window);
        self.queue_modifier_changes(&mut requests, keyboard, modifiers);

        for event in events {
            match event {
                Event::Ime(ime) => {
                    let keyboard = self.keyboard_target(window);
                    requests.extend(ime_requests(keyboard, &ime));
                    self.ime_composing = ime_composing(&ime, self.ime_composing);
                }
                Event::Copy => {
                    let keyboard = self.keyboard_target(window);
                    queue_ctrl_shortcut(&mut requests, keyboard, 46);
                    self.sent_modifiers[0] = false;
                }
                Event::Cut => {
                    let keyboard = self.keyboard_target(window);
                    queue_ctrl_shortcut(&mut requests, keyboard, 45);
                    self.sent_modifiers[0] = false;
                }
                Event::Paste(text) => {
                    clipboard = Some(text);
                    let keyboard = self.keyboard_target(window);
                    queue_ctrl_shortcut(&mut requests, keyboard, 47);
                    self.sent_modifiers[0] = false;
                }
                Event::Key {
                    key,
                    physical_key,
                    pressed,
                    modifiers,
                    ..
                } => {
                    // While the IME owns the keystrokes, forwarding them as
                    // keycodes as well would double every composed character.
                    if self.ime_composing {
                        continue;
                    }
                    let keyboard = self.keyboard_target(window);
                    self.queue_modifier_changes(&mut requests, keyboard, modifiers);
                    if let Some(keycode) = keymap::evdev(physical_key.unwrap_or(key)) {
                        requests.push(velink_ipc::Request::Key {
                            window: keyboard,
                            keycode,
                            pressed,
                        });
                    }
                }
                Event::PointerMoved(position) => {
                    if let Some((target, x, y)) = self.pointer_target(window, rect, position) {
                        push_motion(&mut requests, target, x, y);
                        pointer_inside = true;
                    } else if pointer_inside {
                        requests.push(velink_ipc::Request::PointerLeave { window });
                        pointer_inside = false;
                    }
                }
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                    ..
                } => {
                    if let Some((target, x, y)) = self.pointer_target(window, rect, pos) {
                        let keyboard = self.keyboard_target(window);
                        self.queue_modifier_changes(&mut requests, keyboard, modifiers);
                        push_motion(&mut requests, target, x, y);
                        requests.push(velink_ipc::Request::PointerButton {
                            window: target,
                            button: evdev_button(button),
                            pressed,
                            x,
                            y,
                        });
                    }
                }
                Event::MouseWheel { unit, delta, .. } => {
                    if let Some((target, x, y)) =
                        hover.and_then(|position| self.pointer_target(window, rect, position))
                    {
                        let factor = match unit {
                            MouseWheelUnit::Point => 0.3,
                            MouseWheelUnit::Line => 15.0,
                            MouseWheelUnit::Page => 120.0,
                        };
                        push_motion(&mut requests, target, x, y);
                        requests.push(velink_ipc::Request::PointerAxis {
                            window: target,
                            x,
                            y,
                            vertical: -f64::from(delta.y) * factor,
                            horizontal: -f64::from(delta.x) * factor,
                        });
                    }
                }
                Event::Touch { id, phase, pos, .. } => {
                    if let Some((target, x, y)) = self.pointer_target(window, rect, pos) {
                        let phase = match phase {
                            egui::TouchPhase::Start => velink_ipc::TouchPhase::Down,
                            egui::TouchPhase::Move => velink_ipc::TouchPhase::Motion,
                            egui::TouchPhase::End => velink_ipc::TouchPhase::Up,
                            egui::TouchPhase::Cancel => velink_ipc::TouchPhase::Cancel,
                        };
                        requests.push(velink_ipc::Request::Touch {
                            window: target,
                            slot: (id.0 % 1024) as u32,
                            phase,
                            x,
                            y,
                        });
                    }
                }
                Event::PointerGone if pointer_inside => {
                    requests.push(velink_ipc::Request::PointerLeave { window });
                    pointer_inside = false;
                }
                _ => {}
            }
        }

        let modifiers = ctx.input(|input| input.modifiers);
        let keyboard = self.keyboard_target(window);
        self.queue_modifier_changes(&mut requests, keyboard, modifiers);

        if let Some(text) = clipboard {
            self.audit
                .log("clipboard_set", &format!("{} bytes", text.len()));
            let _ = session.client().set_clipboard(&text);
        }

        if session.client().batch(&requests).is_err() {
            self.drop_session();
        } else {
            self.session = Some(session);
            self.pointer_inside = pointer_inside;
        }
    }

    fn popup_views(&self, window: u64) -> Vec<PopupView> {
        self.popups
            .get(&window)
            .map(|popups| {
                popups
                    .iter()
                    .filter_map(|popup| {
                        let entry = self.textures.get(&popup.id)?;
                        Some(PopupView {
                            texture: entry.texture.id(),
                            offset: (popup.x, popup.y),
                            size: entry.size,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn dialog_views(&self, window: u64) -> Vec<DialogView> {
        self.dialogs
            .get(&window)
            .map(|dialogs| {
                dialogs
                    .iter()
                    .filter_map(|dialog| {
                        let entry = self.textures.get(&dialog.id)?;
                        Some(DialogView {
                            texture: entry.texture.id(),
                            size: entry.size,
                            modal: dialog.modal,
                            popups: self.popup_views(dialog.id),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn panes(&self, area: Rect) -> Vec<PaneView> {
        let Some(layout) = self.active_browser().layout() else {
            return Vec::new();
        };
        layout::panes(layout, area)
            .into_iter()
            .filter_map(|pane| {
                let tab = self.active_browser().tab(pane.tab_id)?;
                let content = match &tab.target {
                    ContentTarget::InternalPage { url } => {
                        PaneContent::Internal { url: url.clone() }
                    }
                    ContentTarget::Terminal { .. } | ContentTarget::RemoteTerminal { .. } => {
                        PaneContent::Terminal {
                            closed: self.closed_tabs.contains(&tab.id),
                        }
                    }
                    ContentTarget::ExternalBrowser {
                        url,
                        window_id,
                        browser,
                        environment_app,
                        ..
                    } => {
                        let window = window_id.map(|id| id.0);
                        let texture = window.and_then(|id| self.textures.get(&id));
                        let popups = window.map(|id| self.popup_views(id)).unwrap_or_default();
                        let dialogs = window.map(|id| self.dialog_views(id)).unwrap_or_default();
                        PaneContent::External {
                            url: url.clone(),
                            texture: texture.map(|entry| entry.texture.id()),
                            size: texture.map(|entry| entry.size).unwrap_or((0, 0)),
                            closed: self.closed_tabs.contains(&tab.id),
                            popups,
                            dialogs,
                            browser: *browser,
                            environment_app: environment_app.is_some(),
                        }
                    }
                };
                Some(PaneView {
                    tab_id: pane.tab_id,
                    rect: pane.rect,
                    title: self.shown_title(tab),
                    content,
                })
            })
            .collect()
    }

    fn draw_content(&mut self, ctx: &egui::Context) {
        let area = ctx.screen_rect();
        let panes = self.panes(area);
        let focused = self.focused;
        let mut pending: Option<Action> = None;

        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::bg()))
            .show(ctx, |ui| {
                for pane in &panes {
                    if pane.rect.width() < 2.0 || pane.rect.height() < 2.0 {
                        continue;
                    }
                    let is_focused = focused == Some(pane.tab_id);
                    ui.scope_builder(UiBuilder::new().max_rect(pane.rect), |ui| {
                        ui.set_clip_rect(pane.rect);
                        match &pane.content {
                            PaneContent::Terminal { closed } => {
                                self.draw_terminal_pane(
                                    ui,
                                    pane.tab_id,
                                    pane.rect,
                                    is_focused,
                                    *closed,
                                );
                            }
                            _ => {
                                draw_page(
                                    ui,
                                    pane.tab_id,
                                    pane.rect,
                                    &pane.title,
                                    &pane.content,
                                    is_focused,
                                    &mut pending,
                                );
                            }
                        }
                        let response = ui.interact(
                            pane.rect,
                            Id::new(("velink-pane", pane.tab_id.0)),
                            Sense::click(),
                        );
                        let label = pane_accessible_label(&pane.title, &pane.content);
                        response
                            .widget_info(|| WidgetInfo::labeled(WidgetType::Other, true, &label));
                        if response.clicked() && !is_focused {
                            pending = Some(Action::ActivateTab(pane.tab_id));
                        }
                    });
                }
            });

        if let Some(action) = pending {
            self.execute(action, ctx);
        }
    }

    /// Tell each terminal whether it holds the focus (DECSET 1004).
    ///
    /// The report goes out only when the answer changes, and only to
    /// applications that asked for it, so a plain shell never sees the
    /// sequences.
    fn sync_terminal_focus(&mut self, ctx: &egui::Context) {
        let window_focused = ctx.input(|input| input.focused);
        // Palette and settings are modal: they take focus away from the
        // terminal underneath them.
        let modal_open = self.palette.is_some() || self.settings_open;
        let focused_tab = if window_focused && !modal_open {
            self.focused
        } else {
            None
        };
        let ids: Vec<TabId> = self.terminals.keys().copied().collect();
        for id in ids {
            let Some(state) = self.terminals.get_mut(&id) else {
                continue;
            };
            if !state.screen.focus_report() {
                // The application stopped asking; start over so the next
                // opt-in gets a fresh first report.
                state.focus_reported = None;
                continue;
            }
            let focused = focused_tab == Some(id);
            if state.focus_reported == Some(focused) {
                continue;
            }
            state.focus_reported = Some(focused);
            let report = if focused {
                b"\x1b[I".as_slice()
            } else {
                b"\x1b[O"
            };
            let _ = state.write(report);
        }
    }

    /// Read all terminal output, apply it to the screens and close tabs
    /// whose process exited. Runs once per frame, before input and drawing.
    /// Returns true while at least one terminal is still running.
    fn pump_terminals(&mut self) -> bool {
        self.drain_remote_terminal();
        let ids: Vec<TabId> = self.terminals.keys().copied().collect();
        let mut titles: Vec<(TabId, String)> = Vec::new();
        for id in ids {
            let exited = {
                let Some(state) = self.terminals.get_mut(&id) else {
                    continue;
                };
                let bytes = state.read();
                let ops = state.parser.feed(&bytes);
                state.screen.apply_all(&ops);
                // OSC 52 lets the application set the clipboard without
                // going through the selection; take the last write.
                for op in &ops {
                    if let velink_term::Op::SetClipboard(text) = op {
                        self.pending_clipboard = Some(text.clone());
                    }
                }
                // BEL rings the visual bell: flash the pane border in
                // `draw_terminal_pane` for a short moment.
                if ops.iter().any(|op| matches!(op, velink_term::Op::Bell)) {
                    state.bell_until = self.now + 0.4;
                }
                // DSR: answer the application's cursor-position query so
                // prompts can redraw correctly. 1-based, `CSI row ; col R`.
                if ops
                    .iter()
                    .any(|op| matches!(op, velink_term::Op::RequestCursorPosition))
                {
                    let cursor = state.screen.cursor();
                    let reply = cursor_position_reply(cursor.row, cursor.col);
                    let _ = state.write(reply.as_bytes());
                }
                // DA: identify the terminal so full-screen applications
                // know which capabilities to rely on.
                for op in &ops {
                    if let velink_term::Op::RequestDeviceAttributes { secondary } = op {
                        let reply = device_attributes_reply(*secondary);
                        let _ = state.write(reply.as_bytes());
                    }
                }
                // Status and text-area queries: answer in place so an
                // application waiting on the reply does not stall.
                if ops
                    .iter()
                    .any(|op| matches!(op, velink_term::Op::RequestStatusReport))
                {
                    let _ = state.write(b"\x1b[0n");
                }
                if ops
                    .iter()
                    .any(|op| matches!(op, velink_term::Op::RequestTextAreaSize))
                {
                    let reply = text_area_size_reply(state.screen.rows(), state.screen.cols());
                    let _ = state.write(reply.as_bytes());
                }
                // DECRQM: report each queried mode state so tmux and
                // full-screen applications stop probing.
                for op in &ops {
                    if let velink_term::Op::RequestModeReport { private, mode } = op {
                        let state_value = state.screen.mode_report_state(*private, *mode);
                        let reply = mode_state_reply(*private, *mode, state_value);
                        let _ = state.write(reply.as_bytes());
                    }
                }
                // Dynamic colors: answer palette and default-color queries
                // with the effective color, so probing never stalls.
                for op in &ops {
                    match op {
                        velink_term::Op::QueryPalette { index } => {
                            let rgb = state
                                .screen
                                .palette_override(*index)
                                .unwrap_or_else(|| builtin_palette_rgb(*index));
                            let _ = state.write(
                                format!("\x1b]4;{};{}\x07", index, format_x11_color(rgb))
                                    .as_bytes(),
                            );
                        }
                        velink_term::Op::QueryDefaultColor { code } => {
                            let rgb = match code {
                                10 => state
                                    .screen
                                    .default_fg_override()
                                    .unwrap_or([220, 220, 220]),
                                _ => {
                                    let page = theme::page_bg();
                                    state.screen.default_bg_override().unwrap_or([
                                        page.r(),
                                        page.g(),
                                        page.b(),
                                    ])
                                }
                            };
                            let _ = state.write(
                                format!("\x1b]{};{}\x07", code, format_x11_color(rgb)).as_bytes(),
                            );
                        }
                        _ => {}
                    }
                }
                if let Some(title) = state.screen.title() {
                    titles.push((id, title.to_owned()));
                }
                state.exited()
            };
            if exited {
                self.terminals.remove(&id);
                self.closed_tabs.insert(id);
            }
        }
        // OSC 0/2 titles from the application rename the tab. Empty
        // titles fall back to the default label.
        for (id, title) in titles {
            let display = if title.is_empty() {
                "Terminal".to_owned()
            } else {
                format!("Terminal: {title}")
            };
            let workspace_ids: Vec<WorkspaceId> = self
                .workspaces
                .iter()
                .map(|workspace| workspace.id)
                .collect();
            for workspace_id in workspace_ids {
                if let Some(workspace) = self.workspaces.get_mut(workspace_id) {
                    if let Some(tab) = workspace.browser.tab_mut(id) {
                        if matches!(tab.target, ContentTarget::Terminal { .. })
                            && tab.title != display
                        {
                            tab.title = display.clone();
                        }
                    }
                }
            }
        }
        !self.terminals.is_empty() || !self.pending_remote.is_empty()
    }

    fn draw_terminal_pane(
        &mut self,
        ui: &mut Ui,
        tab: TabId,
        rect: Rect,
        focused: bool,
        closed: bool,
    ) {
        let Some(state) = self.terminals.get_mut(&tab).filter(|_| !closed) else {
            // A remote tab with no session yet is still connecting; a closed
            // one is done and only offers a reopen.
            let connecting = !closed && self.pending_remote.contains_key(&tab);
            draw_terminal_exited(ui, rect, connecting);
            return;
        };
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::page_bg());

        let font_id = egui::FontId::monospace(TERM_FONT_SIZE * state.font_scale);
        let (char_width, row_height) = ui.ctx().fonts(|fonts| {
            (
                fonts.glyph_width(&font_id, 'M').max(1.0),
                fonts.row_height(&font_id).max(1.0),
            )
        });
        let cols = ((rect.width() - 8.0) / char_width).floor().max(1.0) as usize;
        let rows = ((rect.height() - 8.0) / row_height).floor().max(1.0) as usize;
        if cols != state.screen.cols() || rows != state.screen.rows() {
            state.screen.resize(cols, rows);
            state.resize(cols as u16, rows as u16);
            // Cell coordinates change, so a selection would point at
            // the wrong text: drop it.
            state.sel_anchor = None;
            state.sel_end = None;
            state.sel_dragging = false;
        }
        // Quick-find hits recompute every frame while open so new
        // output and scrollback trims stay accurate; the current
        // index is kept, and jumps happen only on navigation.
        if state.find.is_some() {
            refresh_find(&mut *state);
        }

        let origin = pos2(rect.left() + 4.0, rect.top() + 4.0);
        let painter = ui.painter().clone();
        // Blink phase is loop-invariant; whether any blinked cell was
        // drawn decides if a wake-up repaint is scheduled below.
        let now = ui.ctx().input(|input| input.time);
        let blink_on = blink_visible(now);
        let mut saw_blink = false;
        for row in 0..state.screen.rows() {
            let Some(line) = state.screen.visible_line(row) else {
                continue;
            };
            // `col` is the cell under the cursor; `run_start` is where the
            // current run began. They differ because a wide character is
            // two cells but only one `char`, and its spacer cell lands in
            // the middle of the run.
            let mut col = 0;
            let mut run_start = 0;
            let mut run = String::new();
            let mut run_fg = TermColor::Default;
            let mut run_bg = TermColor::Default;
            let mut run_bold = false;
            let mut run_dim = false;
            let mut run_underline = false;
            let mut run_inverse = false;
            let mut run_strike = false;
            let mut run_ul = TermColor::Default;
            let mut run_link: Option<u32> = None;
            let mut run_blink = false;
            let mut run_conceal = false;
            let mut run_overline = false;
            let mut run_sel = false;
            let mut run_find: Option<bool> = None;
            // Selection in top-to-bottom order for the per-cell check.
            let sel = state
                .sel_anchor
                .zip(state.sel_end)
                .map(|(a, b)| if a <= b { (a, b) } else { (b, a) });
            // Buffer line of the first visible row, for find hits.
            let history = state
                .screen
                .scrollback_len()
                .saturating_sub(state.screen.scroll_offset());
            let screen = &state.screen;
            let flush_run = |col: &mut usize,
                             run_start: &mut usize,
                             run: &mut String,
                             fg: TermColor,
                             bg: TermColor,
                             bold: bool,
                             dim: bool,
                             underline: bool,
                             inverse: bool,
                             strike: bool,
                             ul: TermColor,
                             link: Option<u32>,
                             blink: bool,
                             conceal: bool,
                             overline: bool,
                             selected: bool,
                             find_hit: Option<bool>| {
                if run.is_empty() {
                    return;
                }
                // Width in cells, not chars: a wide glyph covers two.
                let width = *col - *run_start;
                let at = pos2(
                    origin.x + *run_start as f32 * char_width,
                    origin.y + row as f32 * row_height,
                );
                let (fg, bg) = resolve_inverse(fg, bg, inverse);
                // A default background paints only when the application set
                // one with `OSC 11`; otherwise the theme shows through.
                let bg_paint = match bg {
                    TermColor::Default => screen
                        .default_bg_override()
                        .map(|[r, g, b]| Color32::from_rgb(r, g, b)),
                    other => Some(ansi_color(other, false, screen)),
                };
                // Selected runs sit on the accent wash so the range is
                // visible whatever colors the application set. Find hits
                // override the run colors instead: the current hit sits
                // on solid accent with page text, the rest on a wash.
                let (text_color, bg_paint) = if selected {
                    (
                        apply_dim(ansi_color(fg, bold, screen), dim),
                        Some(theme::accent().gamma_multiply(0.45)),
                    )
                } else {
                    let text_color = if link.is_some() {
                        // Linked runs get the accent color and an underline
                        // even without SGR 4, the way browsers show links.
                        theme::accent()
                    } else {
                        apply_dim(ansi_color(fg, bold, screen), dim)
                    };
                    match find_hit {
                        Some(true) => (theme::page_bg(), Some(theme::accent())),
                        Some(false) => (text_color, Some(theme::accent().gamma_multiply(0.3))),
                        None => (text_color, bg_paint),
                    }
                };
                if let Some(color) = bg_paint {
                    painter.rect_filled(
                        Rect::from_min_size(at, vec2(width as f32 * char_width, row_height)),
                        CornerRadius::ZERO,
                        color,
                    );
                }
                // Blinking text hides on the off phase, concealed text
                // never shows; the background stays either way, the way
                // terminals blank only the glyphs.
                let show = glyph_visible(blink, blink_on, conceal);
                if show {
                    painter.text(
                        at,
                        Align2::LEFT_TOP,
                        std::mem::take(run),
                        font_id.clone(),
                        text_color,
                    );
                } else {
                    run.clear();
                }
                let span = width as f32 * char_width;
                if (underline || link.is_some()) && show {
                    painter.line_segment(
                        [
                            pos2(at.x, at.y + row_height - 2.0),
                            pos2(at.x + span, at.y + row_height - 2.0),
                        ],
                        Stroke::new(1.0_f32, underline_color(ul, text_color, screen)),
                    );
                }
                if overline && show {
                    painter.line_segment(
                        [pos2(at.x, at.y + 1.0), pos2(at.x + span, at.y + 1.0)],
                        Stroke::new(1.0_f32, underline_color(ul, text_color, screen)),
                    );
                }
                if strike && show {
                    painter.line_segment(
                        [
                            pos2(at.x, at.y + row_height * 0.55),
                            pos2(at.x + span, at.y + row_height * 0.55),
                        ],
                        Stroke::new(1.0_f32, text_color),
                    );
                }
                *run_start = *col;
            };
            // Find hits on this row, for the highlight runs: each hit
            // is (start column, length, whether current).
            let buf_line = history + row;
            let mut row_find: Vec<(usize, usize, bool)> = Vec::new();
            if let Some(find) = &state.find {
                for (index, hit) in find.matches.iter().enumerate() {
                    if hit.line == buf_line {
                        row_find.push((hit.col, hit.len, index == find.current));
                    }
                }
            }
            for cell in line.iter() {
                if cell.ch == '\0' {
                    // The spacer half of a wide character: consume the
                    // column, keep the run going.
                    col += 1;
                    continue;
                }
                // Selection is a run boundary so the wash starts and
                // ends exactly on the selected cells. Find hits split
                // runs the same way for their highlight.
                let selected =
                    sel.is_some_and(|(start, end)| (row, col) >= start && (row, col) <= end);
                let find_hit = row_find
                    .iter()
                    .find(|(start, len, _)| col >= *start && col < start + len)
                    .map(|(_, _, current)| *current);
                if cell.fg != run_fg
                    || cell.bg != run_bg
                    || cell.bold != run_bold
                    || cell.dim != run_dim
                    || cell.blink != run_blink
                    || cell.underline != run_underline
                    || cell.inverse != run_inverse
                    || cell.strikethrough != run_strike
                    || cell.ul != run_ul
                    || cell.conceal != run_conceal
                    || cell.overline != run_overline
                    || cell.link != run_link
                    || selected != run_sel
                    || find_hit != run_find
                {
                    flush_run(
                        &mut col,
                        &mut run_start,
                        &mut run,
                        run_fg,
                        run_bg,
                        run_bold,
                        run_dim,
                        run_underline,
                        run_inverse,
                        run_strike,
                        run_ul,
                        run_link,
                        run_blink,
                        run_conceal,
                        run_overline,
                        run_sel,
                        run_find,
                    );
                    run_fg = cell.fg;
                    run_bg = cell.bg;
                    run_bold = cell.bold;
                    run_dim = cell.dim;
                    run_blink = cell.blink;
                    run_conceal = cell.conceal;
                    run_overline = cell.overline;
                    run_underline = cell.underline;
                    run_inverse = cell.inverse;
                    run_strike = cell.strikethrough;
                    run_ul = cell.ul;
                    run_link = cell.link;
                    run_sel = selected;
                    run_find = find_hit;
                }
                run.push(cell.ch);
                saw_blink |= cell.blink;
                col += 1;
            }
            flush_run(
                &mut col,
                &mut run_start,
                &mut run,
                run_fg,
                run_bg,
                run_bold,
                run_dim,
                run_underline,
                run_inverse,
                run_strike,
                run_ul,
                run_link,
                run_blink,
                run_conceal,
                run_overline,
                run_sel,
                run_find,
            );
        }

        // Quick-find bar: an overlay on the first row, so the grid
        // underneath keeps its geometry while searching.
        if let Some(find) = &state.find {
            let label = find_bar_text(&find.query, find.current, find.matches.len());
            let text_width: f32 = ui.ctx().fonts(|fonts| {
                label
                    .chars()
                    .map(|ch| fonts.glyph_width(&font_id, ch))
                    .sum()
            });
            let bar = Rect::from_min_size(
                origin,
                vec2((text_width + 16.0).min(rect.width()), row_height + 6.0),
            );
            ui.painter()
                .rect_filled(bar, CornerRadius::ZERO, theme::panel());
            ui.painter().rect_stroke(
                bar,
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, theme::accent()),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                pos2(origin.x + 8.0, origin.y + 3.0),
                Align2::LEFT_TOP,
                label,
                font_id.clone(),
                ansi_color(TermColor::Default, false, &state.screen),
            );
        }

        // Visual bell: flash the pane border briefly after BEL.
        if now < state.bell_until {
            ui.painter().rect_stroke(
                rect.shrink(2.0),
                CornerRadius::ZERO,
                Stroke::new(2.0_f32, theme::accent()),
                egui::StrokeKind::Inside,
            );
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64((state.bell_until - now).max(0.05)));
        }

        // A blinking cursor needs the same wake-ups as blinking text
        // so it toggles even with no other activity.
        let cursor_tick = focused
            && state.screen.is_live()
            && state.screen.cursor_visible()
            && state.screen.cursor_blink();
        if saw_blink || cursor_tick {
            // Keep blinking: wake up at the next on/off edge so the
            // glyphs toggle even with no other activity.
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(0.5 - (now % 0.5)));
        }

        // Hyperlinks (OSC 8): hovering a linked cell shows its URL, and
        // Ctrl+click (or Cmd+click) opens it. A plain click keeps doing
        // whatever it did before (focus, mouse reports), so links never
        // hijack normal terminal input.
        let hover_link = ui.ctx().input(|input| {
            input.pointer.hover_pos().and_then(|pos| {
                let col = ((pos.x - origin.x) / char_width).floor() as i32;
                let row = ((pos.y - origin.y) / row_height).floor() as i32;
                (col >= 0 && row >= 0).then_some((row as usize, col as usize))
            })
        });
        if let Some((row, col)) = hover_link {
            let url = state
                .screen
                .visible_line(row)
                .and_then(|line| line.get(col))
                .and_then(|cell| cell.link)
                .and_then(|id| state.screen.link_uri(id));
            if let Some(url) = url {
                egui::show_tooltip_at_pointer(
                    ui.ctx(),
                    ui.layer_id(),
                    Id::new(("term-link", tab.0)),
                    |ui| {
                        ui.label(url);
                    },
                );
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                let open = ui.ctx().input(|input| {
                    input.pointer.button_clicked(PointerButton::Primary)
                        && (input.modifiers.ctrl || input.modifiers.command)
                });
                if open && link_open_allowed(url) {
                    open_link(url);
                }
            }
        }

        // Text selection: dragging the primary button selects visible
        // cells, but only while the application doesn't want the mouse
        // (mouse-reporting apps get every drag instead).
        if state.screen.mouse_mode() == MouseMode::Off {
            let (down, hover) = ui
                .ctx()
                .input(|input| (input.pointer.primary_down(), input.pointer.hover_pos()));
            if down {
                if let Some(pos) = hover {
                    let col = ((pos.x - origin.x) / char_width).floor() as i32;
                    let row = ((pos.y - origin.y) / row_height).floor() as i32;
                    if col >= 0 && row >= 0 {
                        // Clamp to the grid so dragging past the edge
                        // extends to the last cell instead of vanishing.
                        let cell = (
                            (row as usize).min(state.screen.rows().saturating_sub(1)),
                            (col as usize).min(state.screen.cols().saturating_sub(1)),
                        );
                        if !state.sel_dragging {
                            state.sel_dragging = true;
                            state.sel_anchor = Some(cell);
                        }
                        state.sel_end = Some(cell);
                    }
                }
            } else if state.sel_dragging {
                state.sel_dragging = false;
                // A plain click clears the selection.
                if state.sel_anchor == state.sel_end {
                    state.sel_anchor = None;
                    state.sel_end = None;
                }
            }
        } else {
            state.sel_dragging = false;
        }

        if focused && state.screen.is_live() && state.screen.cursor_visible() {
            let cursor = state.screen.cursor();
            let at = pos2(
                origin.x + cursor.col as f32 * char_width,
                origin.y + cursor.row as f32 * row_height,
            );
            let cursor_rect = cursor_rect(at, char_width, row_height, state.screen.cursor_shape());
            // A blinking cursor hides on the off phase, the same wave as
            // blinking text; the IME preedit still draws.
            if !state.screen.cursor_blink() || blink_visible(now) {
                ui.painter().rect_filled(
                    cursor_rect,
                    CornerRadius::ZERO,
                    Color32::from_rgb(200, 200, 200).gamma_multiply(0.7),
                );
            }
            if !state.preedit.is_empty() {
                let (preedit, underline) = {
                    let text = state.preedit.clone();
                    let width = text.chars().count() as f32 * char_width;
                    let rect = Rect::from_min_size(
                        pos2(
                            origin.x + cursor.col as f32 * char_width,
                            origin.y + cursor.row as f32 * row_height,
                        ),
                        vec2(width, row_height),
                    );
                    (text, rect)
                };
                ui.painter().text(
                    underline.left_top(),
                    Align2::LEFT_TOP,
                    preedit,
                    font_id,
                    Color32::from_rgb(30, 30, 30),
                );
                ui.painter().rect_stroke(
                    underline,
                    CornerRadius::ZERO,
                    Stroke::new(1.0_f32, Color32::from_rgb(200, 200, 200)),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }

    fn draw_chrome(&mut self, ctx: &egui::Context) {
        let area = ctx.screen_rect();
        let active_id = self.workspaces.active_id();
        let workspace_name = self
            .workspaces
            .active()
            .map(|workspace| workspace.name.clone())
            .unwrap_or_default();
        let workspaces: Vec<(WorkspaceId, String, bool)> = self
            .workspaces
            .iter()
            .map(|workspace| {
                (
                    workspace.id,
                    workspace.name.clone(),
                    Some(workspace.id) == active_id,
                )
            })
            .collect();
        let tabs: Vec<(TabId, String, bool)> = self
            .active_browser()
            .tabs_in_order()
            .iter()
            .map(|tab| (tab.id, self.shown_title(tab), Some(tab.id) == self.focused))
            .collect();
        let mut pending: Option<Action> = None;
        let dragging = self.dragging_tab;
        let mut drag_started: Option<TabId> = None;
        let mut reorder: Option<(TabId, usize)> = None;
        // While dragging a tab, the pane under the pointer is a drop target.
        let pointer = ctx.input(|input| input.pointer.hover_pos());
        let released = ctx.input(|input| input.pointer.any_released());
        let drop = match (dragging, pointer) {
            (Some(tab), Some(position)) if position.y > area.top() + 42.0 => {
                self.active_browser().layout().and_then(|layout| {
                    layout::panes(layout, area)
                        .into_iter()
                        .find(|pane| pane.tab_id != tab && pane.rect.contains(position))
                        .map(|pane| {
                            let (axis, new_first) = drop_zone(pane.rect, position);
                            (
                                tab,
                                pane.tab_id,
                                axis,
                                new_first,
                                drop_rect(pane.rect, axis, new_first),
                            )
                        })
                })
            }
            _ => None,
        };

        egui::Area::new(Id::new("velink-chrome"))
            .order(Order::Foreground)
            .fixed_pos(area.left_top())
            .show(ctx, |ui| {
                ui.set_width(area.width());
                Frame::new()
                    .fill(theme::chrome_bg())
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_min_width((area.width() - 20.0).max(0.0));
                        ui.horizontal(|ui| {
                            ui.menu_button(
                                RichText::new(format!("Workspace: {workspace_name}"))
                                    .size(12.0)
                                    .color(theme::dim()),
                                |ui| {
                                    for (id, name, active) in &workspaces {
                                        if ui.selectable_label(*active, name).clicked() {
                                            pending = Some(Action::SwitchWorkspace(*id));
                                            ui.close_menu();
                                        }
                                    }
                                    ui.separator();
                                    if ui.button("New Workspace").clicked() {
                                        pending = Some(Action::NewWorkspace);
                                        ui.close_menu();
                                    }
                                    if workspaces.len() > 1 {
                                        ui.separator();
                                        for (id, name, _) in &workspaces {
                                            if ui.button(format!("Close {name}")).clicked() {
                                                pending = Some(Action::CloseWorkspace(*id));
                                                ui.close_menu();
                                            }
                                        }
                                    }
                                },
                            );
                            ui.separator();
                            let max_tab_width = (area.width() - 300.0).max(120.0);
                            egui::ScrollArea::horizontal()
                                .id_salt("velink-tabs")
                                .max_width(max_tab_width)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        for (index, (id, title, selected)) in
                                            tabs.iter().enumerate()
                                        {
                                            let frame = Frame::new()
                                                .fill(if *selected {
                                                    theme::tab_active()
                                                } else {
                                                    Color32::TRANSPARENT
                                                })
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::symmetric(8, 3));
                                            frame.show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    let response = ui.add(
                                                        Label::new(
                                                            RichText::new(title)
                                                                .size(12.0)
                                                                .color(theme::text()),
                                                        )
                                                        .sense(Sense::click_and_drag()),
                                                    );
                                                    if response.clicked() {
                                                        pending = Some(Action::ActivateTab(*id));
                                                    }
                                                    response.widget_info(|| {
                                                        tab_accessible_info(title, *selected)
                                                    });
                                                    if response.drag_started() {
                                                        drag_started = Some(*id);
                                                    }
                                                    if dragging.is_some_and(|drag| drag != *id)
                                                        && response.hovered()
                                                    {
                                                        let rect = response.rect;
                                                        let right = ui.input(|input| {
                                                            input.pointer.hover_pos().is_some_and(
                                                                |position| {
                                                                    position.x > rect.center().x
                                                                },
                                                            )
                                                        });
                                                        let x = if right {
                                                            rect.right()
                                                        } else {
                                                            rect.left()
                                                        };
                                                        ui.painter().line_segment(
                                                            [
                                                                pos2(x, rect.top()),
                                                                pos2(x, rect.bottom()),
                                                            ],
                                                            Stroke::new(2.0_f32, theme::accent()),
                                                        );
                                                        if ui.input(|input| {
                                                            input.pointer.any_released()
                                                        }) {
                                                            reorder = Some((
                                                                dragging.expect("checked above"),
                                                                index,
                                                            ));
                                                        }
                                                    }
                                                    let close = ui.add(
                                                        Button::new(RichText::new("x").size(9.0))
                                                            .frame(false),
                                                    );
                                                    close.widget_info(|| {
                                                        WidgetInfo::labeled(
                                                            WidgetType::Button,
                                                            true,
                                                            format!("Close {title}"),
                                                        )
                                                    });
                                                    if close.clicked() {
                                                        pending = Some(Action::CloseTab(*id));
                                                    }
                                                });
                                            });
                                        }
                                    });
                                });
                            if ui
                                .add(Button::new(RichText::new("+").size(14.0)).frame(false))
                                .clicked()
                            {
                                pending = Some(Action::NewTab);
                            }
                        });
                    });
            });

        if let Some((_, _, _, _, highlight)) = drop {
            let painter = ctx.layer_painter(egui::LayerId::new(
                Order::Foreground,
                Id::new("velink-drop-hint"),
            ));
            painter.rect_filled(
                highlight,
                CornerRadius::same(4),
                theme::accent().gamma_multiply(0.18),
            );
            painter.rect_stroke(
                highlight.shrink(1.0),
                CornerRadius::same(4),
                Stroke::new(2.0_f32, theme::accent()),
                egui::StrokeKind::Inside,
            );
        }
        if let Some(id) = drag_started {
            self.dragging_tab = Some(id);
        }
        if let Some((tab, index)) = reorder {
            pending = Some(Action::ReorderTab { tab, index });
        }
        if released {
            if let Some((tab, target, axis, new_first, _)) = drop {
                pending = Some(Action::MoveTabToPane {
                    tab,
                    target,
                    axis,
                    new_first,
                });
            }
            self.dragging_tab = None;
        }
        if let Some(action) = pending {
            self.execute(action, ctx);
        }
    }

    fn draw_security(&mut self, ctx: &egui::Context) {
        let Some(url) = self.focused_url() else {
            return;
        };
        let (label, host) = navigation::security_label(&url);
        let environment = self
            .workspaces
            .active()
            .and_then(|workspace| workspace.environment.clone());
        let expanded = self.show_security;
        let color = match label {
            "VELINK" => theme::accent(),
            "NOT SECURE" => theme::danger(),
            _ => theme::dim(),
        };
        let mut clicked = false;

        egui::Area::new(Id::new("velink-security"))
            .anchor(Align2::RIGHT_BOTTOM, [-14.0, -14.0])
            .order(Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 52, 66)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            if ui
                                .add(
                                    Label::new(
                                        RichText::new(format!("{label} | {host}"))
                                            .size(10.0)
                                            .color(color),
                                    )
                                    .sense(Sense::click()),
                                )
                                .clicked()
                            {
                                clicked = true;
                            }
                            if expanded {
                                ui.label(
                                    RichText::new(
                                        "Origin requested by this tab. Page content is not loaded.",
                                    )
                                    .size(10.0)
                                    .color(theme::faint()),
                                );
                                ui.label(
                                    RichText::new("Velink Engine: phase 05 (not connected)")
                                        .size(10.0)
                                        .color(theme::faint()),
                                );
                                let environment = environment
                                    .as_ref()
                                    .map(|environment| {
                                        format!(
                                            "Environment: {} ({})",
                                            environment.name, environment.path
                                        )
                                    })
                                    .unwrap_or_else(|| "Environment: not associated".to_owned());
                                ui.label(
                                    RichText::new(environment).size(10.0).color(theme::faint()),
                                );
                            }
                        });
                    });
            });

        if clicked {
            self.show_security = !self.show_security;
        }
    }

    fn draw_toast(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.toast else {
            return;
        };
        if self.now >= toast.until {
            self.toast = None;
            return;
        }
        egui::Area::new(Id::new("velink-toast"))
            .anchor(Align2::CENTER_BOTTOM, [0.0, -56.0])
            .order(Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 52, 66)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 7))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&toast.text).size(11.0).color(theme::text()));
                    });
            });
    }

    fn draw_switcher(&mut self, ctx: &egui::Context) {
        if self.now >= self.switcher_until {
            return;
        }
        let tabs: Vec<(String, bool)> = self
            .active_browser()
            .tabs_in_order()
            .iter()
            .map(|tab| (self.shown_title(tab), Some(tab.id) == self.focused))
            .collect();
        egui::Area::new(Id::new("velink-switcher"))
            .anchor(Align2::CENTER_TOP, [0.0, 64.0])
            .order(Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 52, 66)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (title, selected) in &tabs {
                                Frame::new()
                                    .fill(if *selected {
                                        theme::tab_active()
                                    } else {
                                        Color32::TRANSPARENT
                                    })
                                    .corner_radius(CornerRadius::same(5))
                                    .inner_margin(Margin::symmetric(7, 3))
                                    .show(ui, |ui| {
                                        ui.label(RichText::new(title).size(11.0).color(
                                            if *selected {
                                                theme::text()
                                            } else {
                                                theme::dim()
                                            },
                                        ));
                                    });
                            }
                        });
                    });
            });
    }

    fn draw_palette(&mut self, ctx: &egui::Context) {
        let mut items = commands::static_items();
        let workspaces: Vec<(WorkspaceId, String, bool)> = self
            .workspaces
            .iter()
            .map(|workspace| {
                (
                    workspace.id,
                    workspace.name.clone(),
                    Some(workspace.id) == self.workspaces.active_id(),
                )
            })
            .collect();
        items.extend(commands::dynamic_items(
            workspaces.iter().cloned(),
            self.active_browser()
                .tabs_in_order()
                .iter()
                .map(|tab| (tab.id, self.shown_title(tab), Some(tab.id) == self.focused)),
        ));
        let focused = self.focused.and_then(|id| {
            self.active_browser()
                .tab(id)
                .map(|tab| (id, self.shown_title(tab)))
        });
        items.extend(commands::move_tab_items(focused, workspaces.into_iter()));
        items.extend(commands::history_items(
            self.history
                .recent(20)
                .map(|entry| (entry.title.clone(), entry.url.clone())),
        ));
        items.extend(commands::bookmark_items(
            self.bookmarks
                .recent(20)
                .map(|entry| (entry.title.clone(), entry.url.clone())),
        ));
        let environment = self
            .workspaces
            .active()
            .and_then(|workspace| workspace.environment.as_ref())
            .map(|environment| (environment.name.clone(), environment.path.clone()));
        items.extend(commands::environment_items(
            environment
                .as_ref()
                .map(|(name, path)| (name.as_str(), path.as_str())),
        ));
        if let Some((name, path)) = &environment {
            if let Ok(manifest) = velink_env::Environment::load(Path::new(path)) {
                items.extend(commands::environment_app_items(
                    path,
                    name,
                    manifest.application_names(),
                ));
            }
        }
        let Some(palette) = &mut self.palette else {
            return;
        };
        let outcome = draw_palette(ctx, palette, &items, self.settings.search_engine);
        if let Some(action) = outcome {
            self.execute(action, ctx);
        }
    }

    fn update_window_title(&mut self, ctx: &egui::Context) {
        let title = self
            .focused_tab()
            .map(|tab| format!("{} - Velink", self.shown_title(tab)))
            .unwrap_or_else(|| "Velink".to_owned());
        if title != self.last_window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.last_window_title = title;
        }
    }
}

impl eframe::App for Shell {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.now = ctx.input(|input| input.time);
        self.update_chrome_state(ctx);
        self.handle_shortcuts(ctx);
        self.sync_browser(ctx);
        self.sync_host_clipboard(ctx);
        let terminals_alive = self.pump_terminals();
        if let Some(text) = self.pending_clipboard.take() {
            self.audit
                .log("clipboard_set", &format!("{} bytes (osc52)", text.len()));
            ctx.copy_text(text);
        }
        self.capture_input(ctx);
        self.sync_terminal_focus(ctx);
        self.sync_cursor(ctx);
        self.expire_launches();
        self.draw_content(ctx);
        self.draw_security(ctx);
        if self.chrome_visible(ctx) {
            self.draw_chrome(ctx);
        }
        self.draw_toast(ctx);
        self.draw_switcher(ctx);
        self.draw_palette(ctx);
        self.draw_settings(ctx);
        self.draw_clipboard_approval(ctx);
        self.update_window_title(ctx);
        self.update_persistence();

        if self.toast.is_some()
            || self.now < self.switcher_until
            || self.now < self.chrome_hold_until
            || self.session.is_some()
            || terminals_alive
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if !self.terminals.is_empty() {
            // Exited terminals waiting to be viewed: poll slowly.
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let json = self.snapshot_json();
        if let Err(error) = session::save(&self.session_path, &json) {
            eprintln!("velink: could not save session: {error}");
        }
    }
}

fn apply_theme(ctx: &egui::Context, theme: Theme) {
    theme::set(theme);
    let dark = theme == Theme::Dark;
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = theme::bg();
    visuals.window_fill = theme::panel();
    visuals.extreme_bg_color = if dark {
        Color32::from_rgb(12, 14, 19)
    } else {
        Color32::WHITE
    };
    visuals.override_text_color = Some(theme::text());
    visuals.widgets.inactive.bg_fill = if dark {
        Color32::from_rgb(33, 36, 48)
    } else {
        Color32::from_rgb(226, 229, 235)
    };
    visuals.widgets.hovered.bg_fill = if dark {
        Color32::from_rgb(45, 49, 64)
    } else {
        Color32::from_rgb(214, 218, 226)
    };
    visuals.widgets.active.bg_fill = if dark {
        Color32::from_rgb(52, 57, 74)
    } else {
        Color32::from_rgb(202, 207, 217)
    };
    visuals.selection.bg_fill = theme::accent().gamma_multiply(if dark { 0.35 } else { 0.2 });
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = vec2(6.0, 6.0);
    style.spacing.button_padding = vec2(8.0, 4.0);
    ctx.set_style(style);
}

fn pressed(ctx: &egui::Context, modifiers: Modifiers, key: Key) -> bool {
    ctx.input_mut(|input| input.consume_key(modifiers, key))
}

fn browser_name(kind: BrowserKind) -> &'static str {
    match kind {
        BrowserKind::Firefox => "Firefox",
        BrowserKind::Chromium => "Chromium",
    }
}

fn egui_cursor(name: &str) -> egui::CursorIcon {
    match name {
        "none" => egui::CursorIcon::None,
        "context-menu" => egui::CursorIcon::ContextMenu,
        "help" => egui::CursorIcon::Help,
        "pointer" => egui::CursorIcon::PointingHand,
        "progress" => egui::CursorIcon::Progress,
        "wait" => egui::CursorIcon::Wait,
        "cell" => egui::CursorIcon::Cell,
        "crosshair" => egui::CursorIcon::Crosshair,
        "text" => egui::CursorIcon::Text,
        "vertical-text" => egui::CursorIcon::VerticalText,
        "alias" => egui::CursorIcon::Alias,
        "copy" => egui::CursorIcon::Copy,
        "move" => egui::CursorIcon::Move,
        "no-drop" => egui::CursorIcon::NoDrop,
        "not-allowed" => egui::CursorIcon::NotAllowed,
        "grab" => egui::CursorIcon::Grab,
        "grabbing" => egui::CursorIcon::Grabbing,
        "all-scroll" => egui::CursorIcon::AllScroll,
        "col-resize" | "ew-resize" | "e-resize" | "w-resize" => egui::CursorIcon::ResizeHorizontal,
        "row-resize" | "ns-resize" | "n-resize" | "s-resize" => egui::CursorIcon::ResizeVertical,
        "nwse-resize" | "nw-resize" | "se-resize" => egui::CursorIcon::ResizeNwSe,
        "nesw-resize" | "ne-resize" | "sw-resize" => egui::CursorIcon::ResizeNeSw,
        "zoom-in" => egui::CursorIcon::ZoomIn,
        "zoom-out" => egui::CursorIcon::ZoomOut,
        _ => egui::CursorIcon::Default,
    }
}

fn external_window_id(tab: &Tab) -> Option<u64> {
    match &tab.target {
        ContentTarget::ExternalBrowser {
            window_id: Some(id),
            ..
        } => Some(id.0),
        _ => None,
    }
}

/// Title as shown in the UI for a tab. A suspended tab keeps a mark so a
/// frozen application is visible as frozen. Stored titles, history entries
/// and the session file always keep the unmarked text.
fn display_title(title: &str, suspended: bool) -> String {
    if suspended {
        format!("[paused] {title}")
    } else {
        title.to_owned()
    }
}

fn evdev_button(button: PointerButton) -> u32 {
    match button {
        PointerButton::Primary => 0x110,
        PointerButton::Secondary => 0x111,
        PointerButton::Middle => 0x112,
        PointerButton::Extra1 => 0x113,
        PointerButton::Extra2 => 0x114,
    }
}

/// Standard 16-color ANSI palette on a dark background.
/// Swap foreground and background when the inverse (SGR 7) attribute is
/// set, so selection-like highlighting renders without extra state.
fn resolve_inverse(fg: TermColor, bg: TermColor, inverse: bool) -> (TermColor, TermColor) {
    if inverse { (bg, fg) } else { (fg, bg) }
}

/// Shape the cursor rectangle: a full block, a bottom underline, or a
/// left bar, matching DECSCUSR.
fn cursor_rect(at: egui::Pos2, char_width: f32, row_height: f32, shape: TermCursorShape) -> Rect {
    match shape {
        TermCursorShape::Block => Rect::from_min_size(at, vec2(char_width, row_height)),
        TermCursorShape::Underline => {
            Rect::from_min_size(pos2(at.x, at.y + row_height - 2.0), vec2(char_width, 2.0))
        }
        TermCursorShape::Bar => Rect::from_min_size(at, vec2(2.0, row_height)),
    }
}

/// Reply to a mode query (DECRPM): `CSI ? Pm ; state $ y` for DEC
/// private modes, `CSI Pm ; state $ y` for ANSI ones. `state` is 1 set,
/// 2 reset, 0 not recognized.
fn mode_state_reply(private: bool, mode: u16, state: u8) -> String {
    if private {
        format!("\x1b[?{mode};{state}$y")
    } else {
        format!("\x1b[{mode};{state}$y")
    }
}

/// Reply to a text-area size query: `CSI 8 ; rows ; cols t`.
fn text_area_size_reply(rows: usize, cols: usize) -> String {
    format!("\x1b[8;{rows};{cols}t")
}

/// Reply to a device attributes query: a VT102 for DA1, and an xterm
/// version for DA2. Both are what tmux, vim and ncurses probe for.
fn device_attributes_reply(secondary: bool) -> String {
    if secondary {
        "\x1b[>0;10;1c".to_owned()
    } else {
        "\x1b[?6c".to_owned()
    }
}

/// Reply to a DSR 6 query: `CSI row ; col R`, both 1-based.
fn cursor_position_reply(row: usize, col: usize) -> String {
    format!("\x1b[{};{}R", row + 1, col + 1)
}

/// Reduce the text opacity for faint text (SGR 2), leaving the color
/// untouched when the flag is off.
fn apply_dim(color: Color32, dim: bool) -> Color32 {
    if dim {
        color.gamma_multiply(0.6)
    } else {
        color
    }
}

/// Built-in palette entry without overrides: the classic 16, then the
/// 6x6x6 cube and the grayscale ramp. Used for `OSC 4 ; ?` replies.
fn builtin_palette_rgb(index: u8) -> [u8; 3] {
    const NORMAL: [[u8; 3]; 8] = [
        [128, 128, 128], // black as gray so it stays readable
        [205, 49, 49],
        [13, 188, 121],
        [229, 229, 16],
        [36, 114, 200],
        [188, 63, 188],
        [17, 168, 205],
        [229, 229, 229],
    ];
    const BRIGHT: [[u8; 3]; 8] = [
        [102, 102, 102],
        [241, 76, 76],
        [35, 220, 142],
        [245, 245, 67],
        [59, 142, 234],
        [214, 112, 214],
        [41, 184, 219],
        [255, 255, 255],
    ];
    if index < 8 {
        NORMAL[index as usize]
    } else if index < 16 {
        BRIGHT[(index as usize) % 8]
    } else if index < 232 {
        let level = |component: u8| {
            if component == 0 {
                0
            } else {
                55 + 40 * component
            }
        };
        let cube = index - 16;
        [level(cube / 36), level((cube % 36) / 6), level(cube % 6)]
    } else {
        let gray = 8 + 10 * (index - 232);
        [gray, gray, gray]
    }
}

/// Base terminal font size in points; multiplied by the tab zoom.
const TERM_FONT_SIZE: f32 = 14.0;

/// Zoom step for a key press: `+1` in, `-1` out, `Some(0)` resets.
/// Anything else falls through so applications keep their keys.
fn zoom_step(key: Key, modifiers: Modifiers) -> Option<i32> {
    if !(modifiers.ctrl || modifiers.command) || modifiers.alt {
        return None;
    }
    match key {
        Key::Plus => Some(1),
        // `+` is Shift+= on many layouts.
        Key::Equals if modifiers.shift => Some(1),
        Key::Minus => Some(-1),
        Key::Num0 => Some(0),
        _ => None,
    }
}

/// Apply a zoom step, clamped so text stays readable. `0` resets.
fn zoom_scale(scale: f32, step: i32) -> f32 {
    if step == 0 {
        1.0
    } else {
        (scale * 1.1f32.powi(step)).clamp(0.5, 3.0)
    }
}

/// Whether a key press copies the terminal selection: Ctrl+Shift+C.
/// Plain Ctrl+C (no Shift) is left alone so it still interrupts.
fn is_selection_copy(key: Key, modifiers: Modifiers) -> bool {
    matches!(key, Key::C) && modifiers.ctrl && modifiers.shift
}

/// Recompute a tab's quick-find hits for its current query, keeping
/// the current index inside the new list.
fn refresh_find(state: &mut TerminalState) {
    let Some(find) = &mut state.find else {
        return;
    };
    find.matches = state.screen.search(&find.query);
    find.current = find.current.min(find.matches.len().saturating_sub(1));
}

/// Scroll the view so the current quick-find hit lands mid-screen.
fn reveal_find_match(state: &mut TerminalState) {
    let (line, rows) = match &state.find {
        Some(find) => match find.matches.get(find.current) {
            Some(hit) => (hit.line, state.screen.rows()),
            None => return,
        },
        None => return,
    };
    let offset = state.screen.scroll_offset_for_line(line, rows / 2);
    state.screen.set_scroll_offset(offset);
}

/// One-line status for the quick-find bar.
fn find_bar_text(query: &str, current: usize, total: usize) -> String {
    if total == 0 {
        format!("Find: {query}  (no matches — Esc to close)")
    } else {
        format!(
            "Find: {query}  {}/{}  (Enter next, Esc close)",
            current + 1,
            total
        )
    }
}

/// Underline stroke color: the SGR 58 color when set, otherwise the
/// run's text color.
fn underline_color(ul: TermColor, text_color: Color32, screen: &TermScreen) -> Color32 {
    match ul {
        TermColor::Default => text_color,
        other => ansi_color(other, false, screen),
    }
}

/// Whether a run's glyphs paint: concealed text never does, blinking
/// text only on the on phase. Backgrounds and washes paint regardless.
fn glyph_visible(blink: bool, blink_on: bool, conceal: bool) -> bool {
    (!blink || blink_on) && !conceal
}

/// Whether blinking text shows at `now` (egui seconds). A 1 Hz square
/// wave: half a second on, half a second off, like hardware terminals.
fn blink_visible(now: f64) -> bool {
    now % 1.0 < 0.5
}

/// Whether a terminal hyperlink may be opened. Only local-safe
/// schemes go to the OS handler on Ctrl+click; anything else (notably
/// `javascript:`) is ignored so a crafted URI cannot run on click.
fn link_open_allowed(url: &str) -> bool {
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    matches!(scheme.as_str(), "http" | "https" | "mailto" | "file")
}

/// Open a terminal hyperlink in the desktop handler, detached.
fn open_link(url: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Format a color the way `OSC 4` / `OSC 10` replies do.
fn format_x11_color([r, g, b]: [u8; 3]) -> String {
    format!(
        "rgb:{:04x}/{:04x}/{:04x}",
        r as u16 * 257,
        g as u16 * 257,
        b as u16 * 257
    )
}

fn ansi_color(color: TermColor, bold: bool, screen: &TermScreen) -> Color32 {
    const NORMAL: [[u8; 3]; 8] = [
        [128, 128, 128], // black as gray so it stays readable
        [205, 49, 49],
        [13, 188, 121],
        [229, 229, 16],
        [36, 114, 200],
        [188, 63, 188],
        [17, 168, 205],
        [229, 229, 229],
    ];
    const BRIGHT: [[u8; 3]; 8] = [
        [102, 102, 102],
        [241, 76, 76],
        [35, 220, 142],
        [245, 245, 67],
        [59, 142, 234],
        [214, 112, 214],
        [41, 184, 219],
        [255, 255, 255],
    ];
    // An `OSC 4` override wins over the built-in entry, bold or not.
    if let TermColor::Indexed(index) = color
        && let Some([r, g, b]) = screen.palette_override(index)
    {
        return Color32::from_rgb(r, g, b);
    }
    match color {
        TermColor::Default if bold => Color32::WHITE,
        TermColor::Default => {
            // An `OSC 10` override replaces the default foreground.
            let [r, g, b] = screen.default_fg_override().unwrap_or([220, 220, 220]);
            Color32::from_rgb(r, g, b)
        }
        TermColor::Indexed(index) if index < 16 => {
            let [r, g, b] = if bold || index >= 8 {
                BRIGHT[(index as usize) % 8]
            } else {
                NORMAL[index as usize]
            };
            Color32::from_rgb(r, g, b)
        }
        // 6x6x6 color cube: 16 + 36r + 6g + b.
        TermColor::Indexed(index) if index < 232 => {
            let level = |component: u8| {
                if component == 0 {
                    0
                } else {
                    55 + 40 * component
                }
            };
            let cube = index - 16;
            Color32::from_rgb(level(cube / 36), level((cube % 36) / 6), level(cube % 6))
        }
        // Grayscale ramp: 8, 18, ..., 238.
        TermColor::Indexed(index) => {
            let gray = 8 + 10 * (index - 232);
            Color32::from_rgb(gray, gray, gray)
        }
        TermColor::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

fn draw_terminal_exited(ui: &mut Ui, rect: Rect, connecting: bool) {
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, theme::page_bg());
    let text = if connecting {
        "connecting to the remote runtime…"
    } else {
        "terminal exited — reopen it from the palette"
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        egui::FontId::monospace(13.0),
        Color32::from_rgb(150, 150, 150),
    );
}

/// Map a physical key press to terminal input bytes, or `None` to ignore it.
/// While `composing` is true the keystroke belongs to the IME composition and
/// the committed text arrives separately.
/// Where the terminal's cell grid sits on screen, so pointer positions
/// can be turned into 0-based cells.
#[derive(Clone, Copy, Debug)]
struct TermGeometry {
    origin: Pos2,
    char_width: f32,
    row_height: f32,
    cols: usize,
    rows: usize,
}

impl TermGeometry {
    fn cell(&self, pos: Pos2) -> Option<(u16, u16)> {
        if pos.x < self.origin.x || pos.y < self.origin.y {
            return None;
        }
        let col = ((pos.x - self.origin.x) / self.char_width).floor();
        let row = ((pos.y - self.origin.y) / self.row_height).floor();
        if col < 0.0 || row < 0.0 {
            return None;
        }
        let (col, row) = (col as usize, row as usize);
        (col < self.cols && row < self.rows).then_some((col as u16, row as u16))
    }
}

/// xterm's button number for an egui pointer button.
fn xterm_button(button: PointerButton) -> Option<u8> {
    match button {
        PointerButton::Primary => Some(0),
        PointerButton::Middle => Some(1),
        PointerButton::Secondary => Some(2),
        _ => None,
    }
}

/// Encode pointer events as mouse reports for a terminal that enabled
/// mouse tracking. Returns an empty vector while tracking is off, so the
/// pointer keeps its normal meaning (selecting text, clicking panes).
fn terminal_mouse_reports(
    mode: MouseMode,
    sgr: bool,
    geom: TermGeometry,
    hover: Option<Pos2>,
    held: Option<u8>,
    events: &[Event],
) -> Vec<u8> {
    if mode == MouseMode::Off {
        return Vec::new();
    }
    let mut out = Vec::new();
    for event in events {
        let (pos, button, pressed) = match event {
            Event::PointerButton {
                pos,
                button,
                pressed,
                ..
            } => match xterm_button(*button) {
                Some(code) => (*pos, code, *pressed),
                None => continue,
            },
            Event::PointerMoved(pos) => {
                // 1000 keeps motion to itself; 1002 only reports drags.
                if mode == MouseMode::Press {
                    continue;
                }
                if mode == MouseMode::Drag && held.is_none() {
                    continue;
                }
                // Motion carries the held button, or 3 when none is down.
                (*pos, held.unwrap_or(3) + 32, true)
            }
            Event::MouseWheel { delta, .. } => {
                // The wheel reports as buttons 64 (up) and 65 (down).
                match hover {
                    Some(pos) => (pos, if delta.y > 0.0 { 64 } else { 65 }, true),
                    None => continue,
                }
            }
            _ => continue,
        };
        if let Some((col, row)) = geom.cell(pos) {
            out.extend_from_slice(&encode_mouse(sgr, button, col, row, pressed));
        }
    }
    out
}

fn terminal_key_bytes(
    key: Key,
    modifiers: Modifiers,
    composing: bool,
    app_cursor_keys: bool,
) -> Option<Vec<u8>> {
    use velink_term::Key as TermKey;
    if composing {
        return None;
    }
    if modifiers.command || modifiers.mac_cmd {
        return None;
    }
    // Shell shortcuts (copy/paste, new tab, ...) run earlier in the frame
    // and keep Ctrl+Shift combinations to themselves.
    if modifiers.ctrl && modifiers.shift {
        return None;
    }
    let mods = velink_term::Modifiers {
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        shift: modifiers.shift,
    };
    let term_key = match key {
        Key::Enter => TermKey::Enter,
        Key::Backspace => TermKey::Backspace,
        Key::Tab => TermKey::Tab,
        Key::Escape => TermKey::Escape,
        Key::ArrowUp => TermKey::Up,
        Key::ArrowDown => TermKey::Down,
        Key::ArrowRight => TermKey::Right,
        Key::ArrowLeft => TermKey::Left,
        Key::Home => TermKey::Home,
        Key::End => TermKey::End,
        Key::Insert => TermKey::Insert,
        Key::Delete => TermKey::Delete,
        Key::PageUp => TermKey::PageUp,
        Key::PageDown => TermKey::PageDown,
        Key::F1 => TermKey::F1,
        Key::F2 => TermKey::F2,
        Key::F3 => TermKey::F3,
        Key::F4 => TermKey::F4,
        Key::F5 => TermKey::F5,
        Key::F6 => TermKey::F6,
        Key::F7 => TermKey::F7,
        Key::F8 => TermKey::F8,
        Key::F9 => TermKey::F9,
        Key::F10 => TermKey::F10,
        Key::F11 => TermKey::F11,
        Key::F12 => TermKey::F12,
        Key::Copy | Key::Cut | Key::Paste => return None,
        other => {
            // Letters, digits and punctuation: plain presses arrive as
            // `Event::Text`, so only Ctrl and Alt need encoding here.
            let ch = egui_key_char(other)?;
            if !mods.ctrl && !mods.alt {
                return None;
            }
            TermKey::Char(if mods.shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            })
        }
    };
    let bytes = velink_term::encode_key_mode(term_key, mods, app_cursor_keys);
    if bytes.is_empty() { None } else { Some(bytes) }
}

/// The character a printable egui key stands for, without shift applied.
fn egui_key_char(key: Key) -> Option<char> {
    use Key::*;
    Some(match key {
        A => 'a',
        B => 'b',
        C => 'c',
        D => 'd',
        E => 'e',
        F => 'f',
        G => 'g',
        H => 'h',
        I => 'i',
        J => 'j',
        K => 'k',
        L => 'l',
        M => 'm',
        N => 'n',
        O => 'o',
        P => 'p',
        Q => 'q',
        R => 'r',
        S => 's',
        T => 't',
        U => 'u',
        V => 'v',
        W => 'w',
        X => 'x',
        Y => 'y',
        Z => 'z',
        Num0 => '0',
        Num1 => '1',
        Num2 => '2',
        Num3 => '3',
        Num4 => '4',
        Num5 => '5',
        Num6 => '6',
        Num7 => '7',
        Num8 => '8',
        Num9 => '9',
        Space => ' ',
        Colon => ':',
        Comma => ',',
        Minus => '-',
        Period => '.',
        Plus => '+',
        Equals => '=',
        Semicolon => ';',
        Backslash => '\\',
        Slash => '/',
        Pipe => '|',
        Questionmark => '?',
        Exclamationmark => '!',
        OpenBracket => '[',
        CloseBracket => ']',
        OpenCurlyBracket => '{',
        CloseCurlyBracket => '}',
        Backtick => '`',
        Quote => '\'',
        _ => return None,
    })
}

/// Map an egui IME event to compositor text-input requests.
/// Pure function so the forwarding rules stay unit-testable.
fn ime_requests(window: u64, event: &egui::ImeEvent) -> Vec<velink_ipc::Request> {
    match event {
        egui::ImeEvent::Commit(text) if !text.is_empty() => {
            vec![velink_ipc::Request::Text {
                window,
                text: text.clone(),
            }]
        }
        egui::ImeEvent::Preedit(text) if !text.is_empty() => {
            vec![velink_ipc::Request::Preedit {
                window,
                text: text.clone(),
                cursor: text.len() as u32,
            }]
        }
        // Empty preedit clears a stale composition; enable/disable and empty
        // commits carry no text.
        egui::ImeEvent::Preedit(_) => vec![velink_ipc::Request::Preedit {
            window,
            text: String::new(),
            cursor: 0,
        }],
        _ => Vec::new(),
    }
}

/// Track whether physical keys currently belong to an IME composition.
fn ime_composing(event: &egui::ImeEvent, was: bool) -> bool {
    match event {
        egui::ImeEvent::Preedit(text) => !text.is_empty(),
        egui::ImeEvent::Commit(_) | egui::ImeEvent::Disabled => false,
        egui::ImeEvent::Enabled => was,
    }
}

/// Keep at most one queued motion in a row; the latest position is enough.
fn push_motion(requests: &mut Vec<velink_ipc::Request>, window: u64, x: f64, y: f64) {
    if matches!(
        requests.last(),
        Some(velink_ipc::Request::PointerMotion { .. })
    ) {
        requests.pop();
    }
    requests.push(velink_ipc::Request::PointerMotion { window, x, y });
}

/// eframe converts clipboard shortcuts into Copy/Cut/Paste events instead of
/// key events, so the browser never sees them. Synthesize Ctrl+<key>.
fn queue_ctrl_shortcut(requests: &mut Vec<velink_ipc::Request>, window: u64, keycode: u32) {
    for (keycode, pressed) in [(29, true), (keycode, true), (keycode, false), (29, false)] {
        requests.push(velink_ipc::Request::Key {
            window,
            keycode,
            pressed,
        });
    }
}

/// Ctrl+L, type the URL, Enter. Returns `None` for characters that cannot be
/// typed on a US layout.
fn navigation_requests(window: u64, url: &str) -> Option<Vec<velink_ipc::Request>> {
    let mut requests = Vec::new();
    queue_ctrl_shortcut(&mut requests, window, 38);
    for ch in url.chars() {
        let (keycode, shift) = typing::key_for_char(ch)?;
        if shift {
            requests.push(velink_ipc::Request::Key {
                window,
                keycode: 42,
                pressed: true,
            });
        }
        requests.push(velink_ipc::Request::Key {
            window,
            keycode,
            pressed: true,
        });
        requests.push(velink_ipc::Request::Key {
            window,
            keycode,
            pressed: false,
        });
        if shift {
            requests.push(velink_ipc::Request::Key {
                window,
                keycode: 42,
                pressed: false,
            });
        }
    }
    for pressed in [true, false] {
        requests.push(velink_ipc::Request::Key {
            window,
            keycode: 28,
            pressed,
        });
    }
    Some(requests)
}

/// Screen-reader label for a pane drawn as one custom surface.
fn pane_accessible_label(title: &str, content: &PaneContent) -> String {
    match content {
        PaneContent::Terminal { .. } => format!("Terminal: {title}"),
        PaneContent::Internal { .. } => format!("Page: {title}"),
        PaneContent::External { .. } => format!("Application: {title}"),
    }
}

/// Screen-reader info for a tab: a selected button carrying the tab title.
fn tab_accessible_info(title: &str, selected: bool) -> WidgetInfo {
    WidgetInfo::selected(WidgetType::Button, true, selected, title)
}

/// Label for the palette text field, which egui otherwise exposes unnamed.
fn palette_input_label(mode: PaletteMode) -> &'static str {
    match mode {
        PaletteMode::Command => "Command",
        PaletteMode::Url => "URL",
        PaletteMode::WorkspaceName => "Workspace name",
        PaletteMode::HostApp => "Host program",
        PaletteMode::EnvironmentPath => "Environment directory",
    }
}

/// Pick the pane edge nearest to the pointer for a tab drop.
/// Every window drawn by showing `roots`: the roots themselves plus
/// popups/dialogs whose parent chain reaches one of them.
fn shown_windows(windows: &[velink_ipc::WindowInfo], roots: &HashSet<u64>) -> HashSet<u64> {
    let parents: HashMap<u64, Option<u64>> = windows
        .iter()
        .map(|window| (window.id, window.parent))
        .collect();
    windows
        .iter()
        .filter(|window| {
            let mut cursor = Some(window.id);
            let mut steps = 0;
            while let Some(id) = cursor {
                if roots.contains(&id) {
                    return true;
                }
                steps += 1;
                if steps > 64 {
                    break;
                }
                cursor = parents.get(&id).copied().flatten();
            }
            false
        })
        .map(|window| window.id)
        .collect()
}

/// Windows whose textures to drop so their total pixel count fits `budget`.
///
/// Least recently used hidden windows go first. If the visible windows alone
/// exceed the budget, everything hidden is evicted and the rest is kept.
fn texture_evictions(
    sizes: &HashMap<u64, (u64, f64)>,
    visible: &HashSet<u64>,
    budget: u64,
) -> Vec<u64> {
    let mut total: u64 = sizes.values().map(|(pixels, _)| *pixels).sum();
    let mut hidden: Vec<(u64, u64, f64)> = sizes
        .iter()
        .filter(|(id, _)| !visible.contains(id))
        .map(|(id, (pixels, used))| (*id, *pixels, *used))
        .collect();
    hidden.sort_by(|a, b| a.2.total_cmp(&b.2));
    let mut evicted = Vec::new();
    for (id, pixels, _) in hidden {
        if total <= budget {
            break;
        }
        evicted.push(id);
        total = total.saturating_sub(pixels);
    }
    evicted
}

/// Whether an environment application is declared with `placement: remote`.
/// Unreadable manifests are treated as "not remote" so the existing launch
/// path reports the error.
fn is_remote_application(root: &Path, application: &str) -> bool {
    velink_env::Environment::load(root)
        .and_then(|environment| environment.resolve(application))
        .map(|resolved| resolved.runtime == velink_env::RuntimePlacement::Remote)
        .unwrap_or(false)
}

/// Open a terminal session on a deployed exkes runtime.
///
/// Mirrors `velink remote shell`: resolve the application's `runtime.remote`,
/// find the live workspace/runtime, issue a single-use token, then connect to
/// the gateway. Only the environment root and app name are persisted.
fn environment_remote_terminal(
    root: &Path,
    application: &str,
) -> Result<velink_runtime::TerminalConnection, String> {
    use velink_runtime::remote::{ExkesClient, RemoteConfig};

    let environment =
        velink_env::Environment::load(root).map_err(|error| format!("{application}: {error}"))?;
    let resolved = environment
        .resolve(application)
        .map_err(|error| format!("{application}: {error}"))?;
    if resolved.runtime != velink_env::RuntimePlacement::Remote {
        return Err(format!(
            "{application}: not a remote application (placement: {})",
            resolved.runtime.as_str()
        ));
    }
    let Some(remote) = resolved.remote else {
        return Err(format!(
            "{application}: runtime.remote is not set; add endpoint and template"
        ));
    };
    let workspace_name = remote
        .workspace
        .clone()
        .unwrap_or_else(|| environment.workspace().metadata.name.clone());
    let client = ExkesClient::new(
        RemoteConfig::new(&remote.endpoint),
        velink_runtime::remote::CurlTransport::from_env(),
    );
    let workspaces = client
        .find_workspaces(&workspace_name)
        .map_err(|error| format!("{application}: {error}"))?;
    let Some(workspace) = workspaces
        .into_iter()
        .find(|workspace| workspace.reusable())
    else {
        return Err(format!(
            "{application}: no exkes workspace {workspace_name} at {}",
            remote.endpoint
        ));
    };
    let runtimes = client
        .list_runtimes(&workspace.id)
        .map_err(|error| format!("{application}: {error}"))?;
    let Some(runtime) = runtimes.iter().find(|runtime| {
        runtime
            .labels
            .get("velink.application")
            .is_some_and(|value| value == application)
            && !matches!(
                runtime.status.as_str(),
                "FAILED" | "EXPIRED" | "DELETING" | "DELETED"
            )
    }) else {
        return Err(format!(
            "{application}: no runtime in exkes workspace {}; run `velink deploy {application}`",
            workspace.name
        ));
    };
    if runtime.status != "RUNNING" {
        return Err(format!(
            "{application}: runtime is {}; wait for RUNNING (velink remote status {application})",
            runtime.status
        ));
    }
    let gateway = velink_runtime::remote::terminal_gateway_url(&remote.endpoint);
    // Admission opens once the controller records a Ready observation for a
    // runtime that just started. That window closes by itself, so mint a new
    // token per attempt rather than failing the tab outright.
    velink_runtime::terminal::connect_admitting(
        || {
            client
                .create_terminal_session(&runtime.id)
                .map(|issued| velink_runtime::TerminalSession {
                    token: issued.token,
                    expires_in_secs: None,
                })
                .map_err(|error| velink_runtime::TerminalError::Connect(error.to_string()))
        },
        &gateway,
        (80, 24),
        8,
        std::time::Duration::from_secs(2),
    )
    .map_err(|error| format!("{application}: {error}"))
}

/// A terminal command for a CLI-only container application, if the manifest
/// describes one. `Ok(None)` leaves the app to the GUI launch path.
fn environment_terminal_command(
    root: &Path,
    application: &str,
    runtime: &ContainerRuntime,
) -> Result<Option<Vec<String>>, String> {
    let environment =
        velink_env::Environment::load(root).map_err(|error| format!("{application}: {error}"))?;
    let resolved = environment
        .resolve(application)
        .map_err(|error| format!("{application}: {error}"))?;
    if resolved.runtime != velink_env::RuntimePlacement::LocalContainer
        || resolved.gui.is_some()
        || resolved.browser.is_some()
    {
        return Ok(None);
    }
    let env = environment
        .resolve_env(application)
        .map_err(|error| format!("{application}: {error}"))?;
    environment
        .apply()
        .map_err(|error| format!("{application}: {error}"))?;
    if !runtime.cli_available() {
        return Err(format!(
            "{} is not installed: cannot start {application}",
            runtime.binary_name()
        ));
    }
    terminal_argv(runtime, &resolved, &env).map(Some)
}

/// `docker/podman run -it` command for a CLI application, sharing the same
/// mounts, env, network policy and root filesystem rules as GUI containers.
fn terminal_argv(
    runtime: &ContainerRuntime,
    resolved: &velink_env::ResolvedApp,
    env: &[(String, String)],
) -> Result<Vec<String>, String> {
    let mut spec = LaunchSpec::from_resolved(resolved)
        .map_err(|error| error.to_string())?
        .with_env("TERM", "xterm-256color");
    for (key, value) in env {
        spec = spec.with_env(key, value);
    }
    let mut argv = vec![runtime.binary_name().to_owned()];
    argv.extend(
        runtime
            .interactive_arguments(&spec)
            .map_err(|error| error.to_string())?,
    );
    Ok(argv)
}

fn drop_zone(rect: Rect, position: egui::Pos2) -> (SplitAxis, bool) {
    let left = position.x - rect.left();
    let right = rect.right() - position.x;
    let top = position.y - rect.top();
    let bottom = rect.bottom() - position.y;
    let nearest = left.min(right).min(top).min(bottom);
    if nearest == left {
        (SplitAxis::Horizontal, true)
    } else if nearest == right {
        (SplitAxis::Horizontal, false)
    } else if nearest == top {
        (SplitAxis::Vertical, true)
    } else {
        (SplitAxis::Vertical, false)
    }
}

/// The half of a pane highlighted for a drop on `axis`.
fn drop_rect(rect: Rect, axis: SplitAxis, first: bool) -> Rect {
    match (axis, first) {
        (SplitAxis::Horizontal, true) => {
            Rect::from_min_max(rect.min, pos2(rect.center().x, rect.bottom()))
        }
        (SplitAxis::Horizontal, false) => {
            Rect::from_min_max(pos2(rect.center().x, rect.top()), rect.max)
        }
        (SplitAxis::Vertical, true) => {
            Rect::from_min_max(rect.min, pos2(rect.right(), rect.center().y))
        }
        (SplitAxis::Vertical, false) => {
            Rect::from_min_max(pos2(rect.left(), rect.center().y), rect.max)
        }
    }
}

fn draw_page(
    ui: &mut Ui,
    tab_id: TabId,
    rect: Rect,
    title: &str,
    content: &PaneContent,
    focused: bool,
    pending: &mut Option<Action>,
) {
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, theme::page_bg());

    match content {
        PaneContent::Internal { url } if url == START_URL => {
            draw_start_page(ui, rect, pending);
        }
        PaneContent::Internal { url } => {
            draw_unconnected_page(ui, rect, title, url, pending);
        }
        PaneContent::External {
            url: _,
            texture: Some(texture),
            size,
            closed: false,
            popups,
            dialogs,
            ..
        } => draw_texture_page(ui, rect, *texture, *size, popups, dialogs),
        PaneContent::External {
            url,
            closed: true,
            browser,
            environment_app,
            ..
        } => draw_closed_page(
            ui,
            rect,
            title,
            url,
            tab_id,
            *browser,
            *environment_app,
            pending,
        ),
        PaneContent::Terminal { .. } => {
            // Terminals are drawn by `draw_terminal_pane`, which needs the
            // shell for PTY pumping and resizing.
            unreachable!("terminal panes never reach draw_page");
        }
        PaneContent::External {
            url, texture: None, ..
        } => draw_starting_page(ui, rect, title, url, tab_id, pending),
    }

    if focused {
        ui.painter().rect_stroke(
            rect.shrink(0.5),
            CornerRadius::ZERO,
            Stroke::new(1.0_f32, theme::accent().gamma_multiply(0.7)),
            egui::StrokeKind::Inside,
        );
    }
}

fn draw_texture_page(
    ui: &mut Ui,
    rect: Rect,
    texture: egui::TextureId,
    size: (u32, u32),
    popups: &[PopupView],
    dialogs: &[DialogView],
) {
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, Color32::BLACK);
    let (width, height) = size;
    if width == 0 || height == 0 {
        return;
    }
    let scale = (rect.width() / width as f32).min(rect.height() / height as f32);
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }
    let image_size = vec2(width as f32 * scale, height as f32 * scale);
    let image_rect = Rect::from_center_size(rect.center(), image_size);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    ui.painter().image(texture, image_rect, uv, Color32::WHITE);
    draw_popups(ui, image_rect, scale, popups);
    for dialog in dialogs {
        if dialog.size.0 == 0 || dialog.size.1 == 0 {
            continue;
        }
        let dialog_rect = Rect::from_center_size(
            image_rect.center(),
            vec2(dialog.size.0 as f32 * scale, dialog.size.1 as f32 * scale),
        );
        if dialog.modal {
            ui.painter().rect_filled(
                image_rect,
                CornerRadius::ZERO,
                Color32::from_black_alpha(110),
            );
        }
        ui.painter()
            .rect_filled(dialog_rect, CornerRadius::ZERO, theme::panel());
        ui.painter()
            .image(dialog.texture, dialog_rect, uv, Color32::WHITE);
        draw_popups(ui, dialog_rect, scale, &dialog.popups);
    }
}

fn draw_popups(ui: &mut Ui, image_rect: Rect, scale: f32, popups: &[PopupView]) {
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    for popup in popups {
        if popup.size.0 == 0 || popup.size.1 == 0 {
            continue;
        }
        let popup_rect = Rect::from_min_size(
            pos2(
                image_rect.left() + popup.offset.0 as f32 * scale,
                image_rect.top() + popup.offset.1 as f32 * scale,
            ),
            vec2(popup.size.0 as f32 * scale, popup.size.1 as f32 * scale),
        );
        ui.painter()
            .image(popup.texture, popup_rect, uv, Color32::WHITE);
    }
}

fn draw_starting_page(
    ui: &mut Ui,
    rect: Rect,
    title: &str,
    url: &str,
    tab_id: TabId,
    pending: &mut Option<Action>,
) {
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width((rect.width() - 96.0).clamp(240.0, 720.0));
        ui.label(
            RichText::new(title)
                .size(26.0)
                .strong()
                .color(theme::text()),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(if url.starts_with("velink://app/") {
                "Host application"
            } else if url.starts_with("velink://env/") {
                "Environment application"
            } else {
                url
            })
            .size(11.0)
            .color(theme::dim()),
        );
        ui.add_space(18.0);
        Frame::new()
            .fill(Color32::from_rgb(30, 33, 45))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(if url.starts_with("velink://env/") {
                        "STARTING ENVIRONMENT APPLICATION"
                    } else if url.starts_with("velink://app/") {
                        "STARTING HOST APPLICATION"
                    } else {
                        "STARTING VIRTUAL BROWSER"
                    })
                    .size(10.0)
                    .color(theme::accent()),
                );
            });
        ui.add_space(14.0);
        ui.label(
            RichText::new(if url.starts_with("velink://env/") {
                "The application is being built from the workspace definition and \
                 will appear in this pane."
            } else if url.starts_with("velink://app/") {
                "The application is running on Velink's virtual Wayland display. \
                 Its first committed frame will appear in this pane."
            } else {
                "The browser is running on Velink's virtual Wayland display. \
                 Its first committed frame will appear in this pane."
            })
            .size(12.0)
            .color(theme::dim()),
        );
        ui.add_space(18.0);
        if ui.button("Close tab").clicked() {
            *pending = Some(Action::CloseTab(tab_id));
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_closed_page(
    ui: &mut Ui,
    rect: Rect,
    title: &str,
    url: &str,
    tab_id: TabId,
    browser: Option<BrowserKind>,
    environment_app: bool,
    pending: &mut Option<Action>,
) {
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width((rect.width() - 96.0).clamp(240.0, 720.0));
        ui.label(
            RichText::new(title)
                .size(26.0)
                .strong()
                .color(theme::text()),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(if url.starts_with("velink://app/") {
                "Host application"
            } else if url.starts_with("velink://env/") {
                "Environment application"
            } else {
                url
            })
            .size(11.0)
            .color(theme::dim()),
        );
        ui.add_space(18.0);
        ui.label(
            RichText::new(if environment_app {
                "The environment application window was closed. Relaunch it below."
            } else if browser.is_some() {
                "The browser window was closed. This tab keeps the last known URL."
            } else {
                "The application window was closed. Relaunch it below."
            })
            .size(12.0)
            .color(theme::dim()),
        );
        if let Some(browser) = browser {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Last browser: {}", browser_name(browser)))
                    .size(10.0)
                    .color(theme::faint()),
            );
        }
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            if environment_app && ui.button("Relaunch").clicked() {
                *pending = Some(Action::RelaunchEnvironmentApp(tab_id));
            }
            if browser.is_none()
                && !environment_app
                && url.starts_with("velink://app/")
                && ui.button("Relaunch").clicked()
            {
                *pending = Some(Action::RelaunchHostApp(tab_id));
            }
            if ui.button("Reopen in Firefox").clicked() {
                *pending = Some(Action::ReopenTab {
                    tab: tab_id,
                    browser: BrowserKind::Firefox,
                });
            }
            if ui.button("Reopen in Chromium").clicked() {
                *pending = Some(Action::ReopenTab {
                    tab: tab_id,
                    browser: BrowserKind::Chromium,
                });
            }
            if ui.button("Close tab").clicked() {
                *pending = Some(Action::CloseTab(tab_id));
            }
        });
    });
}

fn draw_start_page(ui: &mut Ui, rect: Rect, pending: &mut Option<Action>) {
    ui.add_space((rect.height() * 0.2).min(180.0));
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new("Velink")
                .size(44.0)
                .strong()
                .color(theme::text()),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new("Content first. Chrome on demand.")
                .size(12.0)
                .color(theme::dim()),
        );
        ui.add_space(22.0);
        if ui
            .add(
                Button::new(RichText::new("Open a URL").size(14.0))
                    .min_size(vec2(190.0, 34.0))
                    .corner_radius(CornerRadius::same(8)),
            )
            .clicked()
        {
            *pending = Some(Action::FocusUrl);
        }
        ui.add_space(20.0);
        ui.label(
            RichText::new("Ctrl+K   Command palette")
                .size(11.0)
                .color(theme::faint()),
        );
        ui.label(
            RichText::new("Ctrl+L   Open URL      Ctrl+T   New tab")
                .size(11.0)
                .color(theme::faint()),
        );
        ui.label(
            RichText::new("Ctrl+D   Split right   Ctrl+Shift+D   Split down")
                .size(11.0)
                .color(theme::faint()),
        );
    });
}

fn draw_unconnected_page(
    ui: &mut Ui,
    rect: Rect,
    title: &str,
    url: &str,
    pending: &mut Option<Action>,
) {
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width((rect.width() - 96.0).clamp(240.0, 720.0));
        ui.label(
            RichText::new(title)
                .size(28.0)
                .strong()
                .color(theme::text()),
        );
        ui.add_space(4.0);
        ui.label(RichText::new(url).size(11.0).color(theme::dim()));
        ui.add_space(18.0);
        Frame::new()
            .fill(Color32::from_rgb(30, 33, 45))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("WEB ENGINE NOT CONNECTED")
                        .size(10.0)
                        .color(theme::accent()),
                );
            });
        ui.add_space(14.0);
        ui.label(
            RichText::new(
                "This tab remembers the requested origin. The Velink web engine (phase 05) \
                 will render page content here; external browsers will be embedded as surfaces \
                 in phase 02.",
            )
            .size(12.0)
            .color(theme::dim()),
        );
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            if ui.button("Edit address  Ctrl+L").clicked() {
                *pending = Some(Action::FocusUrl);
            }
            if ui.button("Copy URL").clicked() {
                ui.ctx().copy_text(url.to_owned());
            }
        });
    });
}

fn draw_palette(
    ctx: &egui::Context,
    palette: &mut Palette,
    items: &[PaletteItem],
    search_engine: SearchEngine,
) -> Option<Action> {
    let down = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowDown));
    let up = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowUp));
    let submit = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));

    let filtered = commands::filter_items(items, &palette.query);
    if down {
        palette.selected = palette
            .selected
            .saturating_add(1)
            .min(filtered.len().saturating_sub(1));
    }
    if up {
        palette.selected = palette.selected.saturating_sub(1);
    }
    if palette.selected >= filtered.len() {
        palette.selected = filtered.len().saturating_sub(1);
    }

    let mut clicked = None;
    egui::Area::new(Id::new("velink-palette"))
        .anchor(Align2::CENTER_TOP, [0.0, 96.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            Frame::new()
                .fill(theme::panel())
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(58, 63, 82)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 12))
                .show(ui, |ui| {
                    let width = (ctx.screen_rect().width() - 48.0).clamp(360.0, 560.0);
                    ui.set_width(width);
                    let hint = match palette.mode {
                        PaletteMode::Command => "Type a command...",
                        PaletteMode::Url => "Enter a URL or hostname...",
                        PaletteMode::WorkspaceName => "Workspace name...",
                        PaletteMode::HostApp => "Host program and arguments...",
                        PaletteMode::EnvironmentPath => "Environment directory (workspace.yaml)...",
                    };
                    let response = ui.add(
                        TextEdit::singleline(&mut palette.query)
                            .hint_text(hint)
                            .desired_width(f32::INFINITY),
                    );
                    if palette.focus_pending {
                        response.request_focus();
                        palette.focus_pending = false;
                    }
                    let input_label = palette_input_label(palette.mode);
                    let query = palette.query.clone();
                    response.widget_info(|| {
                        let mut info = WidgetInfo::text_edit(true, query.clone(), query.clone());
                        info.label = Some(input_label.to_owned());
                        info
                    });

                    match palette.mode {
                        PaletteMode::Command => {
                            ui.add_space(6.0);
                            if filtered.is_empty() {
                                ui.label(
                                    RichText::new("No matching command")
                                        .size(11.0)
                                        .color(theme::faint()),
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .max_height(320.0)
                                    .show(ui, |ui| {
                                        for (index, item) in filtered.iter().enumerate() {
                                            let text = if item.detail.is_empty() {
                                                item.label.clone()
                                            } else {
                                                format!("{}    {}", item.label, item.detail)
                                            };
                                            let response = ui.add_sized(
                                                [ui.available_width(), 26.0],
                                                egui::SelectableLabel::new(
                                                    index == palette.selected,
                                                    text,
                                                ),
                                            );
                                            if response.clicked() {
                                                clicked = Some(item.action.clone());
                                            }
                                        }
                                    });
                            }
                        }
                        PaletteMode::Url => {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Enter  open     Esc  cancel")
                                    .size(10.0)
                                    .color(theme::faint()),
                            );
                            if !palette.query.trim().is_empty() {
                                ui.label(
                                    RichText::new(format!(
                                        "Target: {}",
                                        navigation::normalize_with(&palette.query, search_engine)
                                            .unwrap_or_else(|error| format!("invalid ({error})"))
                                    ))
                                    .size(10.0)
                                    .color(theme::dim()),
                                );
                            }
                        }
                        PaletteMode::WorkspaceName => {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Enter  rename     Esc  cancel")
                                    .size(10.0)
                                    .color(theme::faint()),
                            );
                        }
                        PaletteMode::HostApp => {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Enter  start     Esc  cancel")
                                    .size(10.0)
                                    .color(theme::faint()),
                            );
                            if !palette.query.trim().is_empty() {
                                let detail = match commands::split_command(palette.query.trim()) {
                                    Some((program, args)) => {
                                        format!("Command: {program} ({} args)", args.len())
                                    }
                                    None => "Command: invalid quoting".to_owned(),
                                };
                                ui.label(RichText::new(detail).size(10.0).color(theme::dim()));
                            }
                        }
                        PaletteMode::EnvironmentPath => {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Enter  associate     Esc  cancel")
                                    .size(10.0)
                                    .color(theme::faint()),
                            );
                            if !palette.query.trim().is_empty() {
                                ui.label(
                                    RichText::new(format!(
                                        "Manifest: {}",
                                        Path::new(palette.query.trim())
                                            .join("workspace.yaml")
                                            .display()
                                    ))
                                    .size(10.0)
                                    .color(theme::dim()),
                                );
                            }
                        }
                    }
                });
        });

    if let Some(action) = clicked {
        return Some(action);
    }
    if submit {
        return match palette.mode {
            PaletteMode::Command => filtered
                .get(palette.selected)
                .map(|item| item.action.clone()),
            PaletteMode::Url => Some(Action::Navigate(palette.query.trim().to_owned())),
            PaletteMode::WorkspaceName => {
                Some(Action::RenameWorkspace(palette.query.trim().to_owned()))
            }
            PaletteMode::HostApp => commands::split_command(palette.query.trim())
                .map(|(program, args)| Action::OpenHostApp { program, args }),
            PaletteMode::EnvironmentPath => Some(Action::AssociateEnvironment(
                palette.query.trim().to_owned(),
            )),
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspended_tabs_keep_a_visible_mark_off_the_stored_title() {
        assert_eq!(display_title("Docs", false), "Docs");
        assert_eq!(display_title("Docs", true), "[paused] Docs");
        assert_eq!(display_title("", true), "[paused] ");
    }

    fn window(id: u64, parent: Option<u64>) -> velink_ipc::WindowInfo {
        velink_ipc::WindowInfo {
            id,
            launch: None,
            title: String::new(),
            width: 1,
            height: 1,
            generation: 1,
            mapped: true,
            parent,
            x: 0,
            y: 0,
            popup: false,
            grabbed: false,
            dialog: false,
            modal: false,
        }
    }

    #[test]
    fn remote_placement_is_detected_from_the_manifest() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(directory.path().join("applications")).unwrap();
        std::fs::write(
            directory.path().join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: tab\nspec:\n  applications:\n    - ref: applications/job.yaml\n    - ref: applications/editor.yaml\n",
        )
        .unwrap();
        std::fs::write(
            directory.path().join("applications/job.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: job\nspec:\n  runtime:\n    placement: remote\n    remote:\n      endpoint: https://exkes.test\n      template: tpl\n  image:\n    repository: x\n    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n",
        )
        .unwrap();
        std::fs::write(
            directory.path().join("applications/editor.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: editor\nspec:\n  runtime:\n    placement: local-container\n  image:\n    repository: x\n    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n",
        )
        .unwrap();

        assert!(is_remote_application(directory.path(), "job"));
        assert!(!is_remote_application(directory.path(), "editor"));
        // Unknown applications and unreadable workspaces fall through to the
        // existing launch paths, which report the real error.
        assert!(!is_remote_application(directory.path(), "missing"));
        assert!(!is_remote_application(
            &directory.path().join("nope"),
            "job"
        ));
    }

    #[test]
    fn remote_terminal_connect_fails_cleanly_when_unreachable() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(directory.path().join("applications")).unwrap();
        std::fs::write(
            directory.path().join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: tab\nspec:\n  applications:\n    - ref: applications/job.yaml\n",
        )
        .unwrap();
        std::fs::write(
            directory.path().join("applications/job.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: job\nspec:\n  runtime:\n    placement: remote\n    remote:\n      endpoint: http://127.0.0.1:1\n      template: tpl\n  image:\n    repository: x\n    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n",
        )
        .unwrap();
        // An unreachable gateway must be an error the UI can show, never a
        // panic: this runs on a worker thread inside the shell.
        let error = match environment_remote_terminal(directory.path(), "job") {
            Err(error) => error,
            Ok(_) => panic!("an unreachable gateway must not connect"),
        };
        assert!(!error.is_empty());
    }

    #[test]
    #[ignore = "requires a container daemon and VELINK_TEST_GUI_IMAGE"]
    fn container_terminal_runs_a_command_through_a_pty() {
        let Ok(image) = std::env::var("VELINK_TEST_GUI_IMAGE") else {
            return;
        };
        let Some((repository, digest)) = image.rsplit_once('@') else {
            panic!("VELINK_TEST_GUI_IMAGE must be repository@sha256:...");
        };
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(directory.path().join("applications")).unwrap();
        std::fs::write(
            directory.path().join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: term-test\nspec:\n  applications:\n    - ref: applications/term.yaml\n",
        )
        .unwrap();
        std::fs::write(
            directory.path().join("applications/term.yaml"),
            format!(
                "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: term\nspec:\n  runtime:\n    placement: local-container\n  image:\n    repository: {repository}\n    digest: {digest}\n  command: [\"/bin/sh\", \"-c\", \"echo velink-terminal-ok\"]\n"
            ),
        )
        .unwrap();

        let runtime = ContainerRuntime::from_env();
        let argv = environment_terminal_command(directory.path(), "term", &runtime)
            .expect("terminal command")
            .expect("a CLI container app");
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let mut pty = PtySession::spawn(&argv, PtySize::new(80, 24)).expect("pty starts");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut output = String::new();
        while std::time::Instant::now() < deadline {
            if let Ok(bytes) = pty.read() {
                output.push_str(&String::from_utf8_lossy(&bytes));
            }
            if output.contains("velink-terminal-ok") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            output.contains("velink-terminal-ok"),
            "container terminal output: {output:?}"
        );
    }

    #[test]
    fn terminal_argv_reuses_the_container_policy_without_a_display() {
        const DIGEST: &str =
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let resolved = velink_env::ResolvedApp {
            name: "shell".to_owned(),
            runtime: velink_env::RuntimePlacement::LocalContainer,
            image: Some(format!("docker.io/library/alpine@{DIGEST}")),
            command: vec!["/bin/sh".to_owned()],
            browser: None,
            url: String::new(),
            gui: None,
            remote: None,
            display: velink_env::DisplaySpec::default(),
            mounts: vec![velink_env::MountPlan {
                host: PathBuf::from("/tmp/work"),
                container: "/workspace".to_owned(),
            }],
            read_only_root: true,
            network: "restricted".to_owned(),
            clipboard: "ask".to_owned(),
            microphone: "deny".to_owned(),
            camera: "deny".to_owned(),
            host_filesystem: "deny".to_owned(),
        };
        let runtime = ContainerRuntime::new(velink_runtime::ContainerConfig::new("podman"));
        let argv = terminal_argv(
            &runtime,
            &resolved,
            &[("LANG".to_owned(), "C.UTF-8".to_owned())],
        )
        .unwrap();
        assert_eq!(argv.first().map(String::as_str), Some("podman"));
        assert!(argv.contains(&"-i".to_owned()));
        assert!(argv.contains(&"-t".to_owned()));
        assert!(argv.contains(&"--read-only".to_owned()));
        assert!(argv.contains(&"--network=none".to_owned()));
        assert!(argv.contains(&"/tmp/work:/workspace".to_owned()));
        assert!(argv.contains(&"LANG=C.UTF-8".to_owned()));
        assert!(argv.contains(&"/bin/sh".to_owned()));
        assert!(
            !argv
                .iter()
                .any(|arg| arg.contains("WAYLAND_DISPLAY") || arg.contains("/run/velink")),
            "CLI terminals do not get the compositor socket"
        );
    }

    #[test]
    fn texture_budget_evicts_the_oldest_hidden_windows() {
        let sizes = HashMap::from([
            (1_u64, (10_u64, 1.0)),
            (2, (10, 2.0)),
            (3, (10, 3.0)),
            (4, (10, 4.0)),
        ]);
        let visible = HashSet::from([4_u64]);
        assert!(texture_evictions(&sizes, &visible, 40).is_empty());
        assert_eq!(texture_evictions(&sizes, &visible, 25), vec![1, 2]);
        // The visible window is over budget on its own: keep it and drop
        // every hidden texture.
        assert_eq!(texture_evictions(&sizes, &visible, 0), vec![1, 2, 3]);
    }

    #[test]
    fn shown_windows_follow_tab_roots_and_their_children() {
        let windows = vec![
            window(1, None),
            window(2, None),
            window(3, Some(1)),
            window(4, Some(3)),
            window(5, Some(2)),
        ];
        let roots = HashSet::from([1_u64]);
        let shown = shown_windows(&windows, &roots);
        assert_eq!(shown, HashSet::from([1, 3, 4]));
        assert!(!shown.contains(&2));
        assert!(!shown.contains(&5));
    }

    #[test]
    fn tab_drop_zones_follow_the_nearest_pane_edge() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
        assert_eq!(
            drop_zone(rect, pos2(5.0, 50.0)),
            (SplitAxis::Horizontal, true)
        );
        assert_eq!(
            drop_zone(rect, pos2(95.0, 50.0)),
            (SplitAxis::Horizontal, false)
        );
        assert_eq!(
            drop_zone(rect, pos2(50.0, 5.0)),
            (SplitAxis::Vertical, true)
        );
        assert_eq!(
            drop_zone(rect, pos2(50.0, 95.0)),
            (SplitAxis::Vertical, false)
        );
        let left = drop_rect(rect, SplitAxis::Horizontal, true);
        assert_eq!(left.max.x, 50.0);
        let bottom = drop_rect(rect, SplitAxis::Vertical, false);
        assert_eq!(bottom.min.y, 50.0);
    }

    #[test]
    fn accessibility_labels_name_panes_tabs_and_palette() {
        let page = PaneContent::Internal {
            url: START_URL.to_owned(),
        };
        assert_eq!(pane_accessible_label("Docs", &page), "Page: Docs");
        assert_eq!(
            pane_accessible_label("Shell", &PaneContent::Terminal { closed: false }),
            "Terminal: Shell"
        );
        let info = tab_accessible_info("Docs", true);
        assert_eq!(info.typ, WidgetType::Button);
        assert_eq!(info.label.as_deref(), Some("Docs"));
        assert_eq!(info.selected, Some(true));
        assert_eq!(palette_input_label(PaletteMode::Command), "Command");
        assert_eq!(palette_input_label(PaletteMode::Url), "URL");
    }

    #[test]
    fn terminal_keys_map_to_bytes() {
        assert_eq!(
            terminal_key_bytes(Key::Enter, Modifiers::NONE, false, false),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(Key::ArrowUp, Modifiers::NONE, false, false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(Key::Delete, Modifiers::NONE, false, false),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(Key::PageUp, Modifiers::NONE, false, false),
            Some(b"\x1b[5~".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(Key::PageDown, Modifiers::NONE, false, false),
            Some(b"\x1b[6~".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(Key::C, Modifiers::CTRL, false, false),
            Some(vec![3])
        );
        assert_eq!(
            terminal_key_bytes(Key::A, Modifiers::NONE, false, false),
            None
        );
        // Composing keystrokes belong to the IME, not the PTY.
        assert_eq!(
            terminal_key_bytes(Key::Enter, Modifiers::NONE, true, false),
            None
        );
        // Shift-modified control keys stay with the shell.
        assert_eq!(
            terminal_key_bytes(Key::C, Modifiers::CTRL | Modifiers::SHIFT, false, false),
            None
        );
    }

    #[test]
    fn terminal_keys_carry_modifiers() {
        // Alt+letter is ESC-prefixed so readline/vim word motions work.
        assert_eq!(
            terminal_key_bytes(Key::F, Modifiers::ALT, false, false),
            Some(b"\x1bf".to_vec())
        );
        // Ctrl+arrow reaches the application as a modified CSI.
        assert_eq!(
            terminal_key_bytes(Key::ArrowLeft, Modifiers::CTRL, false, false),
            Some(b"\x1b[1;5D".to_vec())
        );
        // Function keys and Insert now reach the PTY.
        assert_eq!(
            terminal_key_bytes(Key::F5, Modifiers::NONE, false, false),
            Some(b"\x1b[15~".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(Key::Insert, Modifiers::NONE, false, false),
            Some(b"\x1b[2~".to_vec())
        );
        // Plain letters still come from Event::Text, and Cmd stays out.
        assert_eq!(
            terminal_key_bytes(Key::A, Modifiers::NONE, false, false),
            None
        );
        assert_eq!(
            terminal_key_bytes(Key::A, Modifiers::COMMAND, false, false),
            None
        );
    }

    #[test]
    fn pointer_positions_map_to_terminal_cells() {
        let geom = TermGeometry {
            origin: pos2(10.0, 20.0),
            char_width: 8.0,
            row_height: 16.0,
            cols: 4,
            rows: 2,
        };
        assert_eq!(geom.cell(pos2(10.0, 20.0)), Some((0, 0)));
        assert_eq!(geom.cell(pos2(17.9, 35.9)), Some((0, 0)));
        assert_eq!(geom.cell(pos2(18.0, 36.0)), Some((1, 1)));
        // Outside the grid is not reported at all.
        assert_eq!(geom.cell(pos2(9.0, 20.0)), None);
        assert_eq!(geom.cell(pos2(42.0, 20.0)), None);
        assert_eq!(geom.cell(pos2(10.0, 52.0)), None);
    }

    #[test]
    fn mouse_reports_follow_the_enabled_mode() {
        let geom = TermGeometry {
            origin: pos2(0.0, 0.0),
            char_width: 10.0,
            row_height: 10.0,
            cols: 10,
            rows: 10,
        };
        let press = Event::PointerButton {
            pos: pos2(15.0, 25.0),
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        let release = Event::PointerButton {
            pos: pos2(15.0, 25.0),
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        };
        let motion = Event::PointerMoved(pos2(35.0, 45.0));
        let wheel = Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, 3.0),
            modifiers: Modifiers::NONE,
        };
        let events = [press, release, motion, wheel.clone()];
        // Tracking off: the pointer stays a UI pointer.
        assert!(
            terminal_mouse_reports(MouseMode::Off, false, geom, None, None, &events).is_empty()
        );
        // 1000 reports buttons only, no motion: cell (1, 2) in legacy bytes.
        let reports = terminal_mouse_reports(MouseMode::Press, false, geom, None, None, &events);
        assert_eq!(reports, b"\x1b[M \"#\x1b[M#\"#");
        // 1002 adds motion while a button is held, carrying that button.
        let reports = terminal_mouse_reports(MouseMode::Drag, false, geom, None, Some(0), &events);
        assert_eq!(reports.len(), 18);
        assert_eq!(&reports[12..18], b"\x1b[M@$%");
        // 1003 reports motion with no button held as code 35.
        let reports = terminal_mouse_reports(MouseMode::Motion, false, geom, None, None, &events);
        assert_eq!(&reports[12..18], b"\x1b[MC$%");
        // The wheel needs a hover position to know which cell it hits.
        assert_eq!(
            terminal_mouse_reports(
                MouseMode::Press,
                true,
                geom,
                None,
                None,
                std::slice::from_ref(&wheel),
            ),
            Vec::<u8>::new()
        );
        assert_eq!(
            terminal_mouse_reports(
                MouseMode::Press,
                true,
                geom,
                Some(pos2(5.0, 5.0)),
                None,
                &[wheel]
            ),
            b"\x1b[<64;1;1M"
        );
        // SGR keeps button and cell numbers readable.
        let reports =
            terminal_mouse_reports(MouseMode::Press, true, geom, None, None, &events[..2]);
        assert_eq!(reports, b"\x1b[<0;2;3M\x1b[<0;2;3m");
    }

    #[test]
    fn terminal_keys_honor_application_cursor_keys() {
        // DECCKM off: normal CSI arrows.
        assert_eq!(
            terminal_key_bytes(Key::ArrowUp, Modifiers::NONE, false, false),
            Some(b"\x1b[A".to_vec())
        );
        // DECCKM on: SS3 arrows, which vim and less expect.
        assert_eq!(
            terminal_key_bytes(Key::ArrowUp, Modifiers::NONE, false, true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(Key::End, Modifiers::NONE, false, true),
            Some(b"\x1bOF".to_vec())
        );
    }

    #[test]
    fn ime_events_map_to_text_input_requests() {
        let commit = ime_requests(7, &egui::ImeEvent::Commit("こんにちは".into()));
        assert_eq!(
            commit,
            vec![velink_ipc::Request::Text {
                window: 7,
                text: "こんにちは".into()
            }]
        );

        let preedit = ime_requests(7, &egui::ImeEvent::Preedit("こん".into()));
        assert_eq!(
            preedit,
            vec![velink_ipc::Request::Preedit {
                window: 7,
                text: "こん".into(),
                cursor: "こん".len() as u32,
            }]
        );

        // Empty preedit clears a stale composition instead of vanishing.
        let clear = ime_requests(7, &egui::ImeEvent::Preedit(String::new()));
        assert_eq!(
            clear,
            vec![velink_ipc::Request::Preedit {
                window: 7,
                text: String::new(),
                cursor: 0,
            }]
        );

        assert!(ime_requests(7, &egui::ImeEvent::Enabled).is_empty());
        assert!(ime_requests(7, &egui::ImeEvent::Commit(String::new())).is_empty());
    }

    #[test]
    fn ime_composition_state_tracks_preedit() {
        assert!(ime_composing(&egui::ImeEvent::Preedit("あ".into()), false));
        assert!(!ime_composing(
            &egui::ImeEvent::Preedit(String::new()),
            true
        ));
        assert!(!ime_composing(&egui::ImeEvent::Commit("あ".into()), true));
        assert!(!ime_composing(&egui::ImeEvent::Disabled, true));
        assert!(ime_composing(&egui::ImeEvent::Enabled, true));
        assert!(!ime_composing(&egui::ImeEvent::Enabled, false));
    }

    #[test]
    fn cursor_rect_matches_shape() {
        let at = egui::pos2(10.0, 20.0);
        let block = cursor_rect(at, 8.0, 16.0, TermCursorShape::Block);
        assert_eq!(block.size(), egui::vec2(8.0, 16.0));
        let underline = cursor_rect(at, 8.0, 16.0, TermCursorShape::Underline);
        assert_eq!(underline.size(), egui::vec2(8.0, 2.0));
        assert_eq!(underline.bottom(), block.bottom());
        let bar = cursor_rect(at, 8.0, 16.0, TermCursorShape::Bar);
        assert_eq!(bar.size(), egui::vec2(2.0, 16.0));
        assert_eq!(bar.min, at);
    }

    #[test]
    fn text_area_size_reply_reports_rows_and_cols() {
        assert_eq!(text_area_size_reply(24, 80), "\x1b[8;24;80t");
        assert_eq!(text_area_size_reply(1, 2), "\x1b[8;1;2t");
    }

    #[test]
    fn device_attributes_replies_identify_the_terminal() {
        assert_eq!(device_attributes_reply(false), "\x1b[?6c");
        assert_eq!(device_attributes_reply(true), "\x1b[>0;10;1c");
    }

    #[test]
    fn mode_state_replies_carry_state_and_scope() {
        assert_eq!(mode_state_reply(true, 25, 1), "\x1b[?25;1$y");
        assert_eq!(mode_state_reply(true, 2004, 2), "\x1b[?2004;2$y");
        assert_eq!(mode_state_reply(true, 47, 0), "\x1b[?47;0$y");
        assert_eq!(mode_state_reply(false, 4, 1), "\x1b[4;1$y");
    }

    #[test]
    fn cursor_position_reply_is_one_based() {
        assert_eq!(cursor_position_reply(0, 0), "\x1b[1;1R");
        assert_eq!(cursor_position_reply(4, 11), "\x1b[5;12R");
    }

    #[test]
    fn dim_reduces_opacity_only_when_set() {
        let solid = Color32::from_rgb(200, 200, 200);
        assert_eq!(apply_dim(solid, false), solid);
        let dimmed = apply_dim(solid, true);
        assert!(dimmed.a() < solid.a() || dimmed.r() < solid.r());
    }

    #[test]
    fn inverse_swaps_foreground_and_background() {
        use velink_term::Color as TermColor;
        assert_eq!(
            resolve_inverse(TermColor::Indexed(1), TermColor::Indexed(2), true),
            (TermColor::Indexed(2), TermColor::Indexed(1))
        );
        assert_eq!(
            resolve_inverse(TermColor::Indexed(1), TermColor::Indexed(2), false),
            (TermColor::Indexed(1), TermColor::Indexed(2))
        );
        assert_eq!(
            resolve_inverse(TermColor::Default, TermColor::Default, true),
            (TermColor::Default, TermColor::Default)
        );
    }

    #[test]
    fn ansi_palette_mapping_covers_all_ranges() {
        use velink_term::Color as TermColor;
        let screen = TermScreen::new(80, 24);
        // Defaults and the classic 16 preserve the old behavior.
        assert_eq!(
            ansi_color(TermColor::Default, false, &screen),
            Color32::from_rgb(220, 220, 220)
        );
        assert_eq!(
            ansi_color(TermColor::Default, true, &screen),
            Color32::WHITE
        );
        assert_eq!(
            ansi_color(TermColor::Indexed(1), false, &screen),
            Color32::from_rgb(205, 49, 49)
        );
        assert_eq!(
            ansi_color(TermColor::Indexed(1), true, &screen),
            Color32::from_rgb(241, 76, 76)
        );
        assert_eq!(
            ansi_color(TermColor::Indexed(9), false, &screen),
            Color32::from_rgb(241, 76, 76)
        );
        // 6x6x6 cube corners: 16 is black, 231 is white, 21 is pure blue.
        assert_eq!(
            ansi_color(TermColor::Indexed(16), false, &screen),
            Color32::from_rgb(0, 0, 0)
        );
        assert_eq!(
            ansi_color(TermColor::Indexed(231), false, &screen),
            Color32::from_rgb(255, 255, 255)
        );
        assert_eq!(
            ansi_color(TermColor::Indexed(21), false, &screen),
            Color32::from_rgb(0, 0, 255)
        );
        // Grayscale ramp ends: 232 is near-black, 255 is near-white.
        assert_eq!(
            ansi_color(TermColor::Indexed(232), false, &screen),
            Color32::from_rgb(8, 8, 8)
        );
        assert_eq!(
            ansi_color(TermColor::Indexed(255), false, &screen),
            Color32::from_rgb(238, 238, 238)
        );
        // Truecolor passes through untouched.
        assert_eq!(
            ansi_color(TermColor::Rgb(10, 20, 30), false, &screen),
            Color32::from_rgb(10, 20, 30)
        );
    }

    #[test]
    fn dynamic_colors_override_the_builtin_palette() {
        use velink_term::Color as TermColor;
        let mut screen = TermScreen::new(80, 24);
        screen.apply_all(
            &velink_term::Parser::new().feed(b"\x1b]4;1;rgb:ff/00/00\x07\x1b]10;#00ff00\x07"),
        );
        // An OSC 4 override wins, bold or not.
        assert_eq!(
            ansi_color(TermColor::Indexed(1), false, &screen),
            Color32::from_rgb(255, 0, 0)
        );
        assert_eq!(
            ansi_color(TermColor::Indexed(1), true, &screen),
            Color32::from_rgb(255, 0, 0)
        );
        // Untouched entries keep the built-in color.
        assert_eq!(
            ansi_color(TermColor::Indexed(2), false, &screen),
            Color32::from_rgb(13, 188, 121)
        );
        // OSC 10 replaces the default foreground.
        assert_eq!(
            ansi_color(TermColor::Default, false, &screen),
            Color32::from_rgb(0, 255, 0)
        );
        // Bold default still means white; OSC 10 does not change that.
        assert_eq!(
            ansi_color(TermColor::Default, true, &screen),
            Color32::WHITE
        );
        // A full reset drops every override.
        screen.apply(&velink_term::Op::Reset);
        assert_eq!(
            ansi_color(TermColor::Indexed(1), false, &screen),
            Color32::from_rgb(205, 49, 49)
        );
        assert_eq!(
            ansi_color(TermColor::Default, false, &screen),
            Color32::from_rgb(220, 220, 220)
        );
    }

    #[test]
    fn x11_color_formatting_and_builtin_entries() {
        assert_eq!(format_x11_color([255, 0, 0]), "rgb:ffff/0000/0000");
        assert_eq!(format_x11_color([0, 0, 0]), "rgb:0000/0000/0000");
        assert_eq!(builtin_palette_rgb(1), [205, 49, 49]);
        assert_eq!(builtin_palette_rgb(9), [241, 76, 76]);
        assert_eq!(builtin_palette_rgb(16), [0, 0, 0]);
        assert_eq!(builtin_palette_rgb(231), [255, 255, 255]);
        assert_eq!(builtin_palette_rgb(232), [8, 8, 8]);
    }

    #[test]
    fn underline_follows_text_color_without_sgr_58() {
        let screen = TermScreen::new(80, 24);
        let text = Color32::from_rgb(10, 20, 30);
        assert_eq!(underline_color(TermColor::Default, text, &screen), text);
        assert_eq!(
            underline_color(TermColor::Indexed(1), text, &screen),
            ansi_color(TermColor::Indexed(1), false, &screen)
        );
    }

    #[test]
    fn glyphs_hide_for_conceal_and_blink_off() {
        assert!(glyph_visible(false, true, false));
        assert!(glyph_visible(true, true, false));
        assert!(!glyph_visible(true, false, false));
        assert!(!glyph_visible(false, true, true));
        assert!(!glyph_visible(false, false, true));
    }

    #[test]
    fn zoom_keys_step_in_out_and_reset() {
        assert_eq!(zoom_step(Key::Plus, Modifiers::CTRL), Some(1));
        assert_eq!(
            zoom_step(Key::Equals, Modifiers::CTRL | Modifiers::SHIFT),
            Some(1)
        );
        assert_eq!(zoom_step(Key::Minus, Modifiers::CTRL), Some(-1));
        assert_eq!(zoom_step(Key::Num0, Modifiers::CTRL), Some(0));
        assert_eq!(zoom_step(Key::Num0, Modifiers::COMMAND), Some(0));
        // No modifier, Alt held, or other keys fall through to the app.
        assert_eq!(zoom_step(Key::Plus, Modifiers::NONE), None);
        assert_eq!(zoom_step(Key::Plus, Modifiers::CTRL | Modifiers::ALT), None);
        assert_eq!(zoom_step(Key::Equals, Modifiers::CTRL), None);
        assert_eq!(zoom_step(Key::C, Modifiers::CTRL), None);
    }

    #[test]
    fn zoom_scale_clamps_and_resets() {
        assert_eq!(zoom_scale(1.0, 1), 1.1);
        assert_eq!(zoom_scale(1.0, 0), 1.0);
        assert_eq!(zoom_scale(2.0, 0), 1.0);
        assert_eq!(zoom_scale(3.0, 1), 3.0);
        assert_eq!(zoom_scale(0.5, -1), 0.5);
        assert!((zoom_scale(1.0, -1) - 1.0 / 1.1).abs() < 1e-6);
    }

    #[test]
    fn find_bar_counts_hits_one_based() {
        assert_eq!(
            find_bar_text("main", 0, 3),
            "Find: main  1/3  (Enter next, Esc close)"
        );
        assert_eq!(
            find_bar_text("main", 2, 3),
            "Find: main  3/3  (Enter next, Esc close)"
        );
        assert_eq!(
            find_bar_text("zzz", 0, 0),
            "Find: zzz  (no matches — Esc to close)"
        );
    }

    #[test]
    fn selection_copy_key_is_ctrl_shift_c_only() {
        assert!(is_selection_copy(
            Key::C,
            Modifiers::CTRL | Modifiers::SHIFT
        ));
        // Plain Ctrl+C still interrupts; anything else types.
        assert!(!is_selection_copy(Key::C, Modifiers::CTRL));
        assert!(!is_selection_copy(Key::C, Modifiers::NONE));
        assert!(!is_selection_copy(
            Key::V,
            Modifiers::CTRL | Modifiers::SHIFT
        ));
    }

    #[test]
    fn blink_phase_toggles_each_half_second() {
        assert!(blink_visible(0.0));
        assert!(blink_visible(0.49));
        assert!(!blink_visible(0.5));
        assert!(!blink_visible(0.99));
        assert!(blink_visible(1.0));
        assert!(blink_visible(123.25));
        assert!(!blink_visible(123.75));
    }

    #[test]
    fn link_open_allows_only_local_safe_schemes() {
        assert!(link_open_allowed("https://example.com/a"));
        assert!(link_open_allowed("http://localhost:8080/"));
        assert!(link_open_allowed("mailto:nobody@example.com"));
        assert!(link_open_allowed("file:///home/user/doc.pdf"));
        assert!(link_open_allowed("HTTPS://EXAMPLE.COM"));
        assert!(!link_open_allowed("javascript:alert(1)"));
        assert!(!link_open_allowed("data:text/html,<b>x</b>"));
        assert!(!link_open_allowed("no-scheme-at-all"));
        assert!(!link_open_allowed(""));
    }

    #[test]
    fn cursor_names_map_to_egui() {
        assert_eq!(egui_cursor("pointer"), egui::CursorIcon::PointingHand);
        assert_eq!(egui_cursor("text"), egui::CursorIcon::Text);
        assert_eq!(
            egui_cursor("col-resize"),
            egui::CursorIcon::ResizeHorizontal
        );
        assert_eq!(egui_cursor("unknown-name"), egui::CursorIcon::Default);
    }

    #[test]
    fn navigation_sequence_types_the_url() {
        let requests = navigation_requests(5, "a:").unwrap();
        assert_eq!(requests.len(), 12);
        assert!(matches!(
            requests[0],
            velink_ipc::Request::Key {
                keycode: 29,
                pressed: true,
                ..
            }
        ));
        assert!(matches!(
            requests.last(),
            Some(velink_ipc::Request::Key {
                keycode: 28,
                pressed: false,
                ..
            })
        ));
        assert!(navigation_requests(5, "https://例え.jp").is_none());
    }
}
