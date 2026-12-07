//! Shared, UI-independent state model for the Velink desktop MVP.
//!
//! This crate intentionally has no GUI or runtime dependencies so the IDs,
//! tab ownership, split layout, and launch lifecycle can be used by the UI
//! and runtime adapters without coupling them together.

pub mod remote;

use std::collections::BTreeMap;
use std::process::{Child, Command, Stdio};

macro_rules! id_type {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name(pub u64);
    };
}

id_type!(WorkspaceId);
id_type!(TabId);
id_type!(ContentId);
id_type!(LaunchRequestId);
id_type!(RuntimeInstanceId);
id_type!(GuiSessionId);
id_type!(ManagedWindowId);
id_type!(SurfaceId);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserKind {
    Firefox,
    Chromium,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserLaunch {
    pub kind: BrowserKind,
    pub url: String,
}

impl BrowserLaunch {
    pub fn validate(&self) -> Result<(), ModelError> {
        let url = self.url.trim();
        if url.is_empty() {
            return Err(ModelError::EmptyUrl);
        }
        if url.starts_with("velink:") {
            return Err(ModelError::InternalSchemeNotAllowed);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContentTarget {
    ExternalBrowser {
        launch_request_id: LaunchRequestId,
        runtime_instance_id: RuntimeInstanceId,
        session_id: Option<GuiSessionId>,
        window_id: Option<ManagedWindowId>,
        surface_id: Option<SurfaceId>,
        /// Requested URL. The browser itself owns the live address after launch.
        url: String,
        /// Browser used for this tab, when known.
        browser: Option<BrowserKind>,
        /// Trusted host GUI command when this tab runs a native app.
        /// `None` for browser tabs.
        host_command: Option<Vec<String>>,
        /// Associated environment and application when launched from a
        /// `workspace.yaml` definition (WS-07), used for relaunch.
        environment_app: Option<(String, String)>,
    },
    /// A page rendered by the shell itself. The Velink web engine is not wired
    /// up yet, so these tabs currently show the internal start page or a
    /// placeholder for the requested URL.
    InternalPage { url: String },
    /// A local terminal backed by a PTY. The shell owns the process; only the
    /// command line is persisted, so restarts respawn a fresh shell.
    Terminal { command: Vec<String> },
    /// A terminal on an exkes runtime, relayed over the terminal gateway. Only
    /// the environment root and application name are persisted; the runtime
    /// and its single-use token are resolved at (re)connect time.
    RemoteTerminal {
        environment: String,
        application: String,
    },
}

impl ContentTarget {
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::InternalPage { url } => Some(url),
            Self::ExternalBrowser { url, .. } => Some(url),
            Self::Terminal { .. } | Self::RemoteTerminal { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tab {
    pub id: TabId,
    pub content_id: ContentId,
    pub title: String,
    pub target: ContentTarget,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LayoutNode {
    Leaf {
        tab_id: TabId,
    },
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

impl LayoutNode {
    pub fn split(self, other: Self, axis: SplitAxis, ratio: f32) -> Result<Self, ModelError> {
        if !ratio.is_finite() || !(0.1..=0.9).contains(&ratio) {
            return Err(ModelError::InvalidSplitRatio);
        }
        Ok(Self::Split {
            axis,
            ratio,
            first: Box::new(self),
            second: Box::new(other),
        })
    }

    pub fn contains(&self, target: TabId) -> bool {
        match self {
            Self::Leaf { tab_id } => *tab_id == target,
            Self::Split { first, second, .. } => first.contains(target) || second.contains(target),
        }
    }

    /// Replace the leaf holding `target` with a split of `target` and `new_tab`.
    pub fn split_leaf(
        &mut self,
        target: TabId,
        new_tab: TabId,
        axis: SplitAxis,
        ratio: f32,
    ) -> Result<(), ModelError> {
        self.split_leaf_at(target, new_tab, axis, ratio, false)
    }

    /// Like [`Self::split_leaf`], but the new tab can take the first half.
    pub fn split_leaf_at(
        &mut self,
        target: TabId,
        new_tab: TabId,
        axis: SplitAxis,
        ratio: f32,
        new_first: bool,
    ) -> Result<(), ModelError> {
        if !ratio.is_finite() || !(0.1..=0.9).contains(&ratio) {
            return Err(ModelError::InvalidSplitRatio);
        }
        match self {
            Self::Leaf { tab_id } if *tab_id == target => {
                let existing = *tab_id;
                let (first, second) = if new_first {
                    (new_tab, existing)
                } else {
                    (existing, new_tab)
                };
                *self = Self::Split {
                    axis,
                    ratio,
                    first: Box::new(Self::Leaf { tab_id: first }),
                    second: Box::new(Self::Leaf { tab_id: second }),
                };
                Ok(())
            }
            Self::Leaf { .. } => Err(ModelError::UnknownTab),
            Self::Split { first, second, .. } => {
                if first.contains(target) {
                    first.split_leaf_at(target, new_tab, axis, ratio, new_first)
                } else if second.contains(target) {
                    second.split_leaf_at(target, new_tab, axis, ratio, new_first)
                } else {
                    Err(ModelError::UnknownTab)
                }
            }
        }
    }

    /// Show `new_tab` in the pane currently showing `old`.
    pub fn replace_leaf(&mut self, old: TabId, new_tab: TabId) -> Result<(), ModelError> {
        match self {
            Self::Leaf { tab_id } if *tab_id == old => {
                *tab_id = new_tab;
                Ok(())
            }
            Self::Leaf { .. } => Err(ModelError::UnknownTab),
            Self::Split { first, second, .. } => {
                if first.contains(old) {
                    first.replace_leaf(old, new_tab)
                } else if second.contains(old) {
                    second.replace_leaf(old, new_tab)
                } else {
                    Err(ModelError::UnknownTab)
                }
            }
        }
    }

    /// Tab IDs in display order (left to right, top to bottom).
    pub fn leaves(&self) -> Vec<TabId> {
        let mut ids = Vec::new();
        self.collect_leaves(&mut ids);
        ids
    }

    fn collect_leaves(&self, ids: &mut Vec<TabId>) {
        match self {
            Self::Leaf { tab_id } => ids.push(*tab_id),
            Self::Split { first, second, .. } => {
                first.collect_leaves(ids);
                second.collect_leaves(ids);
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelError {
    EmptyUrl,
    InternalSchemeNotAllowed,
    InvalidSplitRatio,
    DuplicateTab,
    UnknownTab,
    InvalidMove,
    LayoutReferencesUnknownTab,
    UnknownWorkspace,
    EmptyWorkspaceName,
    LastWorkspace,
    WorkspaceIdExhausted,
}

#[derive(Debug)]
pub enum LaunchError {
    InvalidRequest(ModelError),
    ExecutableNotFound(Vec<String>),
    SnapBrowser(std::path::PathBuf),
    Spawn(std::io::Error),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRequest(error) => write!(f, "invalid launch request: {error:?}"),
            Self::ExecutableNotFound(candidates) => {
                write!(
                    f,
                    "browser executable not found (tried {})",
                    candidates.join(", ")
                )
            }
            Self::SnapBrowser(path) => write!(
                f,
                "{} is a snap-packaged browser and cannot access Velink's Wayland socket; \
                 install a deb/official build or set VELINK_FIREFOX_BIN / VELINK_CHROMIUM_BIN",
                path.display()
            ),
            Self::Spawn(error) => write!(f, "failed to launch browser: {error}"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Handle to a browser process started by the Local Native runtime adapter.
///
/// This adapter does not claim to isolate the browser or capture its windows;
/// it only owns the child process lifecycle. A future Wayland runtime can
/// replace it while preserving the BrowserLaunch request type.
pub struct BrowserProcess {
    child: Child,
}

impl BrowserProcess {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>, std::io::Error> {
        self.child.try_wait()
    }

    pub fn terminate(&mut self) -> Result<(), std::io::Error> {
        self.child.kill()
    }
}

pub fn launch_local_browser(request: &BrowserLaunch) -> Result<BrowserProcess, LaunchError> {
    launch_local_browser_with(request, &[], &[])
}

/// Launch a browser with extra environment variables and arguments.
///
/// The compositor adapter uses this to point the browser at its virtual
/// Wayland display without duplicating executable discovery.
pub fn launch_local_browser_with(
    request: &BrowserLaunch,
    envs: &[(&str, &str)],
    extra_args: &[&str],
) -> Result<BrowserProcess, LaunchError> {
    request.validate().map_err(LaunchError::InvalidRequest)?;
    let candidates: &[&str] = match request.kind {
        BrowserKind::Firefox => &["firefox", "firefox.exe"],
        BrowserKind::Chromium => &[
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "chrome.exe",
            "msedge.exe",
        ],
    };
    let override_variable = match request.kind {
        BrowserKind::Firefox => "VELINK_FIREFOX_BIN",
        BrowserKind::Chromium => "VELINK_CHROMIUM_BIN",
    };
    let executable = std::env::var_os(override_variable)
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            candidates
                .iter()
                .find_map(|candidate| executable_on_path(candidate))
        })
        .or_else(|| executable_in_macos_bundle(request.kind))
        .ok_or_else(|| {
            LaunchError::ExecutableNotFound(candidates.iter().map(|s| (*s).to_owned()).collect())
        })?;
    if is_snap_wrapper(&executable) {
        return Err(LaunchError::SnapBrowser(executable));
    }

    let mut command = Command::new(executable);
    command.envs(envs.iter().copied());
    command.args(extra_args);
    if std::env::var_os("VELINK_BROWSER_LOG").is_some() {
        eprintln!("velink: launching browser {command:?} args={extra_args:?}");
    }
    if request.kind == BrowserKind::Firefox {
        command.arg("--new-window");
    }
    let browser_stderr = if std::env::var_os("VELINK_BROWSER_LOG").is_some() {
        Stdio::inherit()
    } else {
        Stdio::null()
    };
    command
        .arg(request.url.trim())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(browser_stderr);
    let child = command.spawn().map_err(LaunchError::Spawn)?;
    Ok(BrowserProcess { child })
}

/// macOS application bundles for each browser kind, relative to an
/// Applications directory. Browsers on macOS rarely sit on PATH, so the
/// desktop app probes `/Applications` (and `~/Applications`) as a fallback.
fn macos_bundle_candidates(kind: BrowserKind) -> Vec<String> {
    match kind {
        BrowserKind::Firefox => vec!["Firefox.app/Contents/MacOS/firefox".to_string()],
        BrowserKind::Chromium => vec![
            "Google Chrome.app/Contents/MacOS/Google Chrome".to_string(),
            "Chromium.app/Contents/MacOS/Chromium".to_string(),
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge".to_string(),
            "Brave Browser.app/Contents/MacOS/Brave Browser".to_string(),
        ],
    }
}

fn executable_in_macos_bundle(kind: BrowserKind) -> Option<std::path::PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut roots = vec![std::path::PathBuf::from("/Applications")];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(std::path::Path::new(&home).join("Applications"));
    }
    for root in roots {
        for candidate in macos_bundle_candidates(kind) {
            let path = root.join(&candidate);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn is_snap_wrapper(path: &std::path::Path) -> bool {
    use std::io::Read;

    let text = path.to_string_lossy();
    if text.starts_with("/snap/") || text.contains("/snap/bin/") {
        return true;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buffer = [0_u8; 8192];
    let Ok(read) = file.read(&mut buffer) else {
        return false;
    };
    String::from_utf8_lossy(&buffer[..read])
        .lines()
        .any(|line| line.contains("/snap/bin/"))
}

fn executable_on_path(name: &str) -> Option<std::path::PathBuf> {
    let path_exts: Vec<String> = if cfg!(windows) {
        std::env::var_os("PATHEXT")
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into())
            .to_string_lossy()
            .split(';')
            .map(str::to_owned)
            .collect()
    } else {
        vec![String::new()]
    };
    let directories: Vec<_> = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .collect();
    for directory in directories {
        let direct = directory.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        if cfg!(windows) && std::path::Path::new(name).extension().is_none() {
            for ext in &path_exts {
                let candidate = directory.join(format!("{name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowserState {
    tabs: BTreeMap<TabId, Tab>,
    order: Vec<TabId>,
    layout: Option<LayoutNode>,
}

impl BrowserState {
    pub fn tabs(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.values()
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.get(&id)
    }

    pub fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.get_mut(&id)
    }

    pub fn tabs_in_order(&self) -> Vec<&Tab> {
        self.order
            .iter()
            .filter_map(|id| self.tabs.get(id))
            .chain(
                self.tabs
                    .values()
                    .filter(|tab| !self.order.contains(&tab.id)),
            )
            .collect()
    }

    pub fn tab_index(&self, id: TabId) -> Option<usize> {
        self.order.iter().position(|candidate| *candidate == id)
    }

    /// Move a tab to a new index in the tab strip.
    pub fn move_tab(&mut self, id: TabId, index: usize) -> Result<(), ModelError> {
        let current = self.tab_index(id).ok_or(ModelError::UnknownTab)?;
        self.order.remove(current);
        let index = index.min(self.order.len());
        self.order.insert(index, id);
        Ok(())
    }

    pub fn visible_tabs(&self) -> Vec<&Tab> {
        match &self.layout {
            Some(layout) => layout
                .leaves()
                .into_iter()
                .filter_map(|id| self.tabs.get(&id))
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn layout(&self) -> Option<&LayoutNode> {
        self.layout.as_ref()
    }

    /// Drop every runtime binding (window/surface IDs) without closing tabs.
    ///
    /// Window numbers belong to the dead compositor session: a replacement
    /// session restarts numbering from 1, so a stale ID could address an
    /// unrelated window. Returns the affected tab IDs so the UI can mark
    /// them closed until the user relaunches them.
    pub fn invalidate_runtime_bindings(&mut self) -> Vec<TabId> {
        let mut invalidated = Vec::new();
        for tab in self.tabs.values_mut() {
            if let ContentTarget::ExternalBrowser {
                window_id,
                surface_id,
                ..
            } = &mut tab.target
            {
                if window_id.is_some() || surface_id.is_some() {
                    *window_id = None;
                    *surface_id = None;
                    invalidated.push(tab.id);
                }
            }
        }
        invalidated
    }

    pub fn add_tab(&mut self, tab: Tab) -> Result<(), ModelError> {
        if self.tabs.contains_key(&tab.id) {
            return Err(ModelError::DuplicateTab);
        }
        let id = tab.id;
        self.tabs.insert(id, tab);
        self.order.push(id);
        if self.layout.is_none() {
            self.layout = Some(LayoutNode::Leaf { tab_id: id });
        }
        Ok(())
    }

    pub fn set_layout(&mut self, layout: LayoutNode) -> Result<(), ModelError> {
        if layout_tab_ids(&layout)
            .iter()
            .any(|id| !self.tabs.contains_key(id))
        {
            return Err(ModelError::LayoutReferencesUnknownTab);
        }
        self.layout = Some(layout);
        Ok(())
    }

    /// Display `new_tab` next to `target` (both must already be registered).
    pub fn split_tab(
        &mut self,
        target: TabId,
        new_tab: TabId,
        axis: SplitAxis,
        ratio: f32,
    ) -> Result<(), ModelError> {
        if !self.tabs.contains_key(&target) || !self.tabs.contains_key(&new_tab) {
            return Err(ModelError::UnknownTab);
        }
        match self.layout.as_mut() {
            Some(layout) => layout.split_leaf(target, new_tab, axis, ratio),
            None => Err(ModelError::UnknownTab),
        }
    }

    /// Insert a tab at a specific position in the tab strip.
    pub fn insert_tab_at(&mut self, tab: Tab, index: usize) -> Result<(), ModelError> {
        if self.tabs.contains_key(&tab.id) {
            return Err(ModelError::DuplicateTab);
        }
        let id = tab.id;
        self.tabs.insert(id, tab);
        let index = index.min(self.order.len());
        self.order.insert(index, id);
        if self.layout.is_none() {
            self.layout = Some(LayoutNode::Leaf { tab_id: id });
        }
        Ok(())
    }

    /// Show an existing background tab in the pane currently showing `current`.
    pub fn show_tab(&mut self, current: TabId, target: TabId) -> Result<(), ModelError> {
        if !self.tabs.contains_key(&target) {
            return Err(ModelError::UnknownTab);
        }
        let layout = self.layout.as_mut().ok_or(ModelError::UnknownTab)?;
        if layout.contains(target) {
            return Ok(());
        }
        layout.replace_leaf(current, target)
    }

    /// Move a visible tab into a pane split next to `target`.
    ///
    /// The dragged tab leaves its current pane (collapsing that split) and is
    /// placed in a new split on `axis`. `new_first` puts it left/above.
    pub fn move_tab_to_pane(
        &mut self,
        tab: TabId,
        target: TabId,
        axis: SplitAxis,
        ratio: f32,
        new_first: bool,
    ) -> Result<(), ModelError> {
        if tab == target {
            return Err(ModelError::InvalidMove);
        }
        let Some(layout) = self.layout.clone() else {
            return Err(ModelError::UnknownTab);
        };
        if !layout.contains(tab) || !layout.contains(target) {
            return Err(ModelError::InvalidMove);
        }
        let Some(mut next) = prune_layout(layout, tab) else {
            return Err(ModelError::InvalidMove);
        };
        next.split_leaf_at(target, tab, axis, ratio, new_first)?;
        self.layout = Some(next);
        Ok(())
    }

    pub fn close_tab(&mut self, id: TabId) -> Result<Tab, ModelError> {
        let tab = self.tabs.remove(&id).ok_or(ModelError::UnknownTab)?;
        self.order.retain(|candidate| *candidate != id);
        self.layout = self
            .layout
            .take()
            .and_then(|layout| prune_layout(layout, id));
        Ok(tab)
    }
}

fn layout_tab_ids(node: &LayoutNode) -> Vec<TabId> {
    match node {
        LayoutNode::Leaf { tab_id } => vec![*tab_id],
        LayoutNode::Split { first, second, .. } => {
            let mut ids = layout_tab_ids(first);
            ids.extend(layout_tab_ids(second));
            ids
        }
    }
}

fn prune_layout(node: LayoutNode, removed: TabId) -> Option<LayoutNode> {
    match node {
        LayoutNode::Leaf { tab_id } if tab_id == removed => None,
        leaf @ LayoutNode::Leaf { .. } => Some(leaf),
        LayoutNode::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            match (
                prune_layout(*first, removed),
                prune_layout(*second, removed),
            ) {
                (Some(first), Some(second)) => Some(LayoutNode::Split {
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            }
        }
    }
}

/// A logical work area: its own tabs, split layout and (in later phases)
/// runtime and browser policies.
#[derive(Clone, Debug, PartialEq)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub browser: BrowserState,
    /// Browser used by "Open Workspace Browser"; `None` means no preference.
    pub preferred_browser: Option<BrowserKind>,
    /// Environment definition associated with this workspace (WS-07).
    pub environment: Option<EnvironmentRef>,
}

/// A validated `workspace.yaml` directory associated with a UI workspace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnvironmentRef {
    pub path: String,
    pub name: String,
}

impl Workspace {
    pub fn new(id: WorkspaceId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            browser: BrowserState::default(),
            preferred_browser: None,
            environment: None,
        }
    }
}

/// Ordered collection of workspaces with a single active workspace.
#[derive(Default)]
pub struct WorkspaceSet {
    workspaces: BTreeMap<WorkspaceId, Workspace>,
    order: Vec<WorkspaceId>,
    active: Option<WorkspaceId>,
    next_id: u64,
}

impl WorkspaceSet {
    pub fn with_default() -> Self {
        let mut set = Self::default();
        set.create("Workspace 1")
            .expect("default workspace name is valid");
        set
    }

    pub fn create(&mut self, name: impl AsRef<str>) -> Result<WorkspaceId, ModelError> {
        let name = name.as_ref().trim();
        if name.is_empty() {
            return Err(ModelError::EmptyWorkspaceName);
        }
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(ModelError::WorkspaceIdExhausted)?;
        let id = WorkspaceId(self.next_id);
        self.workspaces
            .insert(id, Workspace::new(id, name.to_owned()));
        self.order.push(id);
        self.active.get_or_insert(id);
        Ok(id)
    }

    pub fn remove(&mut self, id: WorkspaceId) -> Result<Workspace, ModelError> {
        if self.workspaces.len() <= 1 {
            return Err(ModelError::LastWorkspace);
        }
        let index = self
            .order
            .iter()
            .position(|candidate| *candidate == id)
            .ok_or(ModelError::UnknownWorkspace)?;
        let workspace = self
            .workspaces
            .remove(&id)
            .ok_or(ModelError::UnknownWorkspace)?;
        self.order.remove(index);
        if self.active == Some(id) {
            let next_index = index.min(self.order.len() - 1);
            self.active = self.order.get(next_index).copied();
        }
        Ok(workspace)
    }

    pub fn switch(&mut self, id: WorkspaceId) -> Result<(), ModelError> {
        if !self.workspaces.contains_key(&id) {
            return Err(ModelError::UnknownWorkspace);
        }
        self.active = Some(id);
        Ok(())
    }

    pub fn active_id(&self) -> Option<WorkspaceId> {
        self.active
    }

    pub fn active(&self) -> Option<&Workspace> {
        self.active.and_then(|id| self.workspaces.get(&id))
    }

    pub fn active_mut(&mut self) -> Option<&mut Workspace> {
        self.active.and_then(|id| self.workspaces.get_mut(&id))
    }

    pub fn get(&self, id: WorkspaceId) -> Option<&Workspace> {
        self.workspaces.get(&id)
    }

    pub fn get_mut(&mut self, id: WorkspaceId) -> Option<&mut Workspace> {
        self.workspaces.get_mut(&id)
    }

    pub fn rename(&mut self, id: WorkspaceId, name: impl AsRef<str>) -> Result<(), ModelError> {
        let name = name.as_ref().trim();
        if name.is_empty() {
            return Err(ModelError::EmptyWorkspaceName);
        }
        let workspace = self
            .workspaces
            .get_mut(&id)
            .ok_or(ModelError::UnknownWorkspace)?;
        workspace.name = name.to_owned();
        Ok(())
    }

    /// Move `tab` into another workspace (WS-09). Layouts on both sides are
    /// repaired by `close_tab` / `add_tab`: the source split collapses and
    /// the tab starts as a background tab in the target. Moving within the
    /// same workspace is rejected so callers notice the no-op.
    pub fn move_tab_to_workspace(
        &mut self,
        tab: TabId,
        target: WorkspaceId,
    ) -> Result<(), ModelError> {
        if !self.workspaces.contains_key(&target) {
            return Err(ModelError::UnknownWorkspace);
        }
        let source = self
            .iter()
            .find(|workspace| workspace.browser.tab(tab).is_some())
            .map(|workspace| workspace.id)
            .ok_or(ModelError::UnknownTab)?;
        if source == target {
            return Err(ModelError::InvalidMove);
        }
        let moved = self
            .workspaces
            .get_mut(&source)
            .expect("source workspace exists")
            .browser
            .close_tab(tab)?;
        self.workspaces
            .get_mut(&target)
            .expect("target workspace exists")
            .browser
            .add_tab(moved)
            .expect("a moved tab ID cannot collide");
        Ok(())
    }

    /// Workspaces in creation order.
    pub fn iter(&self) -> impl Iterator<Item = &Workspace> {
        self.order.iter().filter_map(|id| self.workspaces.get(id))
    }

    pub fn len(&self) -> usize {
        self.workspaces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.workspaces.is_empty()
    }

    /// Switch to the workspace after `current` in creation order.
    pub fn next_workspace(&mut self) -> Option<WorkspaceId> {
        self.cycle(1)
    }

    pub fn previous_workspace(&mut self) -> Option<WorkspaceId> {
        self.cycle(-1)
    }

    fn cycle(&mut self, step: isize) -> Option<WorkspaceId> {
        let current = self.active?;
        let index = self.order.iter().position(|id| *id == current)?;
        let len = self.order.len() as isize;
        let next = (index as isize + step).rem_euclid(len) as usize;
        let id = *self.order.get(next)?;
        self.active = Some(id);
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_bundle_candidates_cover_both_browser_kinds() {
        assert_eq!(
            macos_bundle_candidates(BrowserKind::Firefox),
            vec!["Firefox.app/Contents/MacOS/firefox".to_string()]
        );
        let chromium = macos_bundle_candidates(BrowserKind::Chromium);
        assert!(chromium.len() >= 2);
        assert!(chromium.iter().all(|c| c.starts_with("Google Chrome.app")
            || c.starts_with("Chromium.app")
            || c.starts_with("Microsoft Edge.app")
            || c.starts_with("Brave Browser.app")));
        assert!(chromium.iter().all(|c| c.contains("Contents/MacOS/")));
        // The probe is a no-op off macOS so Linux/Windows keep PATH-only lookup.
        if !cfg!(target_os = "macos") {
            assert_eq!(executable_in_macos_bundle(BrowserKind::Firefox), None);
        }
    }

    #[test]
    fn snap_wrappers_are_detected() {
        assert!(is_snap_wrapper(std::path::Path::new("/snap/bin/firefox")));
        let path =
            std::env::temp_dir().join(format!("velink-snap-wrapper-{}.sh", std::process::id()));
        std::fs::write(&path, "#!/bin/sh\nexec /snap/bin/firefox \"$@\"\n").unwrap();
        assert!(is_snap_wrapper(&path));
        let _ = std::fs::remove_file(&path);
    }

    fn internal_tab(id: u64, url: &str) -> Tab {
        Tab {
            id: TabId(id),
            content_id: ContentId(id),
            title: url.to_owned(),
            target: ContentTarget::InternalPage {
                url: url.to_owned(),
            },
        }
    }

    #[test]
    fn split_leaf_replaces_only_the_target() {
        let mut layout = LayoutNode::Leaf { tab_id: TabId(1) };
        layout
            .split_leaf(TabId(1), TabId(2), SplitAxis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(layout.leaves(), vec![TabId(1), TabId(2)]);
        assert!(layout.contains(TabId(2)));
    }

    #[test]
    fn split_leaf_rejects_unknown_target() {
        let mut layout = LayoutNode::Leaf { tab_id: TabId(1) };
        assert_eq!(
            layout.split_leaf(TabId(9), TabId(2), SplitAxis::Vertical, 0.5),
            Err(ModelError::UnknownTab)
        );
    }

    #[test]
    fn invalidating_bindings_keeps_tabs_but_drops_windows() {
        let mut state = BrowserState::default();
        state.add_tab(internal_tab(1, "https://a.example")).unwrap();
        state
            .add_tab(Tab {
                id: TabId(2),
                content_id: ContentId(2),
                title: "browser".into(),
                target: ContentTarget::ExternalBrowser {
                    launch_request_id: LaunchRequestId(7),
                    runtime_instance_id: RuntimeInstanceId(1),
                    session_id: None,
                    window_id: Some(ManagedWindowId(3)),
                    surface_id: Some(SurfaceId(3)),
                    url: "https://example.com/".into(),
                    browser: Some(BrowserKind::Firefox),
                    host_command: None,
                    environment_app: None,
                },
            })
            .unwrap();
        let invalidated = state.invalidate_runtime_bindings();
        assert_eq!(invalidated, vec![TabId(2)]);
        // Tabs stay; only the dead runtime's IDs are gone.
        assert_eq!(state.tabs_in_order().len(), 2);
        let target = &state.tab(TabId(2)).unwrap().target;
        assert!(matches!(
            target,
            ContentTarget::ExternalBrowser {
                window_id: None,
                surface_id: None,
                ..
            }
        ));
        // Second call is a no-op: nothing left to invalidate.
        assert!(state.invalidate_runtime_bindings().is_empty());
    }

    #[test]
    fn closing_a_tab_prunes_its_pane() {
        let mut state = BrowserState::default();
        state.add_tab(internal_tab(1, "https://a.example")).unwrap();
        state.add_tab(internal_tab(2, "https://b.example")).unwrap();
        state
            .split_tab(TabId(1), TabId(2), SplitAxis::Horizontal, 0.5)
            .unwrap();
        state.close_tab(TabId(2)).unwrap();
        assert_eq!(state.layout(), Some(&LayoutNode::Leaf { tab_id: TabId(1) }));
    }

    #[test]
    fn tabs_can_be_reordered() {
        let mut state = BrowserState::default();
        state.add_tab(internal_tab(1, "https://a.example")).unwrap();
        state.add_tab(internal_tab(2, "https://b.example")).unwrap();
        state.add_tab(internal_tab(3, "https://c.example")).unwrap();
        let ids = |state: &BrowserState| {
            state
                .tabs_in_order()
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&state), vec![TabId(1), TabId(2), TabId(3)]);
        state.move_tab(TabId(3), 0).unwrap();
        assert_eq!(ids(&state), vec![TabId(3), TabId(1), TabId(2)]);
        state.move_tab(TabId(3), 99).unwrap();
        assert_eq!(ids(&state), vec![TabId(1), TabId(2), TabId(3)]);
        state.close_tab(TabId(1)).unwrap();
        assert_eq!(ids(&state), vec![TabId(2), TabId(3)]);
        assert_eq!(state.move_tab(TabId(9), 0), Err(ModelError::UnknownTab));
    }

    #[test]
    fn tabs_can_be_inserted_at_an_index() {
        let mut state = BrowserState::default();
        state.add_tab(internal_tab(1, "https://a.example")).unwrap();
        state.add_tab(internal_tab(2, "https://b.example")).unwrap();
        state
            .insert_tab_at(internal_tab(3, "https://c.example"), 1)
            .unwrap();
        let ids: Vec<_> = state.tabs_in_order().iter().map(|tab| tab.id).collect();
        assert_eq!(ids, vec![TabId(1), TabId(3), TabId(2)]);
        assert_eq!(
            state.insert_tab_at(internal_tab(3, "https://c.example"), 0),
            Err(ModelError::DuplicateTab)
        );
    }

    #[test]
    fn workspaces_keep_one_active_workspace() {
        let mut set = WorkspaceSet::with_default();
        let first = set.active_id().unwrap();
        let second = set.create("Development").unwrap();
        set.switch(second).unwrap();
        assert_eq!(set.active_id(), Some(second));
        assert!(set.remove(second).is_ok());
        assert_eq!(set.active_id(), Some(first));
        assert_eq!(set.remove(first), Err(ModelError::LastWorkspace));
    }

    #[test]
    fn workspace_names_must_not_be_blank() {
        let mut set = WorkspaceSet::default();
        assert_eq!(set.create("  "), Err(ModelError::EmptyWorkspaceName));
        let id = set.create("Work").unwrap();
        assert_eq!(set.rename(id, ""), Err(ModelError::EmptyWorkspaceName));
    }

    #[test]
    fn move_tab_to_pane_collapses_the_old_pane_and_splits_the_target() {
        let mut state = BrowserState::default();
        state.add_tab(internal_tab(1, "https://a.example")).unwrap();
        state.add_tab(internal_tab(2, "https://b.example")).unwrap();
        state.add_tab(internal_tab(3, "https://c.example")).unwrap();
        state.show_tab(TabId(1), TabId(2)).unwrap();
        state
            .split_tab(TabId(2), TabId(3), SplitAxis::Horizontal, 0.5)
            .unwrap();

        state
            .move_tab_to_pane(TabId(3), TabId(2), SplitAxis::Vertical, 0.5, true)
            .unwrap();
        let visible: Vec<_> = state.layout().unwrap().leaves();
        assert_eq!(visible, vec![TabId(3), TabId(2)]);
        // The strip order is independent of the pane layout.
        let all: Vec<_> = state.tabs_in_order().iter().map(|tab| tab.id).collect();
        assert_eq!(all, vec![TabId(1), TabId(2), TabId(3)]);
    }

    #[test]
    fn move_tab_to_pane_rejects_the_same_or_a_hidden_tab() {
        let mut state = BrowserState::default();
        state.add_tab(internal_tab(1, "https://a.example")).unwrap();
        state.add_tab(internal_tab(2, "https://b.example")).unwrap();
        assert_eq!(
            state.move_tab_to_pane(TabId(1), TabId(1), SplitAxis::Horizontal, 0.5, false),
            Err(ModelError::InvalidMove)
        );
        assert_eq!(
            state.move_tab_to_pane(TabId(2), TabId(1), SplitAxis::Horizontal, 0.5, false),
            Err(ModelError::InvalidMove)
        );
        assert_eq!(
            state.move_tab_to_pane(TabId(9), TabId(1), SplitAxis::Horizontal, 0.5, false),
            Err(ModelError::InvalidMove)
        );
    }

    #[test]
    fn tabs_move_between_workspaces_with_their_content() {
        let mut set = WorkspaceSet::with_default();
        let first = set.active_id().unwrap();
        let second = set.create("Development").unwrap();
        set.get_mut(first)
            .unwrap()
            .browser
            .add_tab(internal_tab(1, "https://a.example"))
            .unwrap();
        set.get_mut(first)
            .unwrap()
            .browser
            .add_tab(internal_tab(2, "https://b.example"))
            .unwrap();

        set.move_tab_to_workspace(TabId(1), second).unwrap();
        assert!(set.get(first).unwrap().browser.tab(TabId(1)).is_none());
        let moved = set.get(second).unwrap().browser.tab(TabId(1)).unwrap();
        assert_eq!(moved.title, "https://a.example");
        // The moved-out visible tab leaves no pane behind; the remaining tab
        // stays as a background tab until the shell shows it again.
        assert!(set.get(first).unwrap().browser.layout().is_none());
        assert!(set.get(first).unwrap().browser.tab(TabId(2)).is_some());
    }

    #[test]
    fn moving_a_tab_validates_both_sides() {
        let mut set = WorkspaceSet::with_default();
        let first = set.active_id().unwrap();
        let second = set.create("Development").unwrap();
        set.get_mut(first)
            .unwrap()
            .browser
            .add_tab(internal_tab(1, "https://a.example"))
            .unwrap();

        assert_eq!(
            set.move_tab_to_workspace(TabId(1), first),
            Err(ModelError::InvalidMove)
        );
        assert_eq!(
            set.move_tab_to_workspace(TabId(9), second),
            Err(ModelError::UnknownTab)
        );
        assert_eq!(
            set.move_tab_to_workspace(TabId(1), WorkspaceId(999)),
            Err(ModelError::UnknownWorkspace)
        );
        // Failed moves change nothing.
        assert!(set.get(first).unwrap().browser.tab(TabId(1)).is_some());
        assert!(set.get(second).unwrap().browser.tab(TabId(1)).is_none());
    }
}
