//! Session persistence: workspaces, tabs and split layouts.
//!
//! Only logical state is stored. Live processes, window IDs and sockets are
//! intentionally excluded; restored browser tabs open as "closed" so the shell
//! never pretends a process is still attached.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use velink_core::{
    BrowserKind, ContentId, ContentTarget, EnvironmentRef, LaunchRequestId, LayoutNode,
    RuntimeInstanceId, SplitAxis, Tab, TabId, WorkspaceSet,
};

pub const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub version: u32,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceSnapshot>,
    #[serde(default)]
    pub active: Option<usize>,
    #[serde(default)]
    pub focused: Option<u64>,
    #[serde(default)]
    pub next_tab_id: u64,
    #[serde(default)]
    pub next_content_id: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub name: String,
    #[serde(default)]
    pub tabs: Vec<TabSnapshot>,
    #[serde(default)]
    pub layout: Option<LayoutSnapshot>,
    #[serde(default)]
    pub browser: Option<BrowserSnapshot>,
    #[serde(default)]
    pub environment: Option<EnvironmentSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentSnapshot {
    pub path: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabKind {
    Internal,
    Browser,
    Terminal,
    /// A terminal relayed from an exkes runtime.
    RemoteTerminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSnapshot {
    Firefox,
    Chromium,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabSnapshot {
    pub id: u64,
    pub title: String,
    pub kind: TabKind,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub launch: Option<u64>,
    #[serde(default)]
    pub browser: Option<BrowserSnapshot>,
    /// Terminal command line. Only meaningful for `TabKind::Terminal`.
    #[serde(default)]
    pub command: Vec<String>,
    /// Associated environment root and application name for environment apps.
    #[serde(default)]
    pub environment_app: Option<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxisSnapshot {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayoutSnapshot {
    Leaf {
        tab: u64,
    },
    Split {
        axis: AxisSnapshot,
        ratio: f32,
        first: Box<LayoutSnapshot>,
        second: Box<LayoutSnapshot>,
    },
}

impl LayoutSnapshot {
    fn from_layout(layout: &LayoutNode) -> Self {
        match layout {
            LayoutNode::Leaf { tab_id } => Self::Leaf { tab: tab_id.0 },
            LayoutNode::Split {
                axis,
                ratio,
                first,
                second,
            } => Self::Split {
                axis: match axis {
                    SplitAxis::Horizontal => AxisSnapshot::Horizontal,
                    SplitAxis::Vertical => AxisSnapshot::Vertical,
                },
                ratio: *ratio,
                first: Box::new(Self::from_layout(first)),
                second: Box::new(Self::from_layout(second)),
            },
        }
    }

    fn to_layout(&self, known: &HashSet<TabId>) -> Option<LayoutNode> {
        match self {
            Self::Leaf { tab } => {
                let tab = TabId(*tab);
                known
                    .contains(&tab)
                    .then_some(LayoutNode::Leaf { tab_id: tab })
            }
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let first = first.to_layout(known)?;
                let second = second.to_layout(known)?;
                let layout = LayoutNode::Split {
                    axis: match axis {
                        AxisSnapshot::Horizontal => SplitAxis::Horizontal,
                        AxisSnapshot::Vertical => SplitAxis::Vertical,
                    },
                    ratio: ratio.clamp(0.1, 0.9),
                    first: Box::new(first),
                    second: Box::new(second),
                };
                let leaves = layout.leaves();
                let unique: HashSet<_> = leaves.iter().copied().collect();
                (unique.len() == leaves.len()).then_some(layout)
            }
        }
    }
}

pub fn snapshot(
    workspaces: &WorkspaceSet,
    focused: Option<TabId>,
    next_tab_id: u64,
    next_content_id: u64,
) -> SessionSnapshot {
    let active = workspaces
        .active_id()
        .and_then(|id| workspaces.iter().position(|workspace| workspace.id == id));
    let workspaces = workspaces
        .iter()
        .map(|workspace| {
            let tabs = workspace
                .browser
                .tabs_in_order()
                .into_iter()
                .map(|tab| {
                    let (kind, url, launch, browser, command, environment_app) = match &tab.target {
                        ContentTarget::InternalPage { url } => {
                            (TabKind::Internal, url.clone(), None, None, Vec::new(), None)
                        }
                        ContentTarget::ExternalBrowser {
                            launch_request_id,
                            url,
                            browser,
                            host_command,
                            environment_app,
                            ..
                        } => (
                            TabKind::Browser,
                            url.clone(),
                            (launch_request_id.0 != 0).then_some(launch_request_id.0),
                            browser.map(|browser| match browser {
                                BrowserKind::Firefox => BrowserSnapshot::Firefox,
                                BrowserKind::Chromium => BrowserSnapshot::Chromium,
                            }),
                            host_command.clone().unwrap_or_default(),
                            environment_app.clone(),
                        ),
                        ContentTarget::Terminal { command } => (
                            TabKind::Terminal,
                            String::new(),
                            None,
                            None,
                            command.clone(),
                            None,
                        ),
                        ContentTarget::RemoteTerminal {
                            environment,
                            application,
                        } => (
                            TabKind::RemoteTerminal,
                            format!("velink://remote/{application}"),
                            None,
                            None,
                            Vec::new(),
                            Some((environment.clone(), application.clone())),
                        ),
                    };
                    TabSnapshot {
                        id: tab.id.0,
                        title: tab.title.clone(),
                        kind,
                        url,
                        launch,
                        browser,
                        command,
                        environment_app,
                    }
                })
                .collect();
            WorkspaceSnapshot {
                name: workspace.name.clone(),
                tabs,
                layout: workspace.browser.layout().map(LayoutSnapshot::from_layout),
                browser: workspace.preferred_browser.map(|browser| match browser {
                    BrowserKind::Firefox => BrowserSnapshot::Firefox,
                    BrowserKind::Chromium => BrowserSnapshot::Chromium,
                }),
                environment: workspace.environment.as_ref().map(|environment| {
                    EnvironmentSnapshot {
                        path: environment.path.clone(),
                        name: environment.name.clone(),
                    }
                }),
            }
        })
        .collect();
    SessionSnapshot {
        version: VERSION,
        workspaces,
        active,
        focused: focused.map(|tab| tab.0),
        next_tab_id,
        next_content_id,
    }
}

pub struct Restored {
    pub workspaces: WorkspaceSet,
    pub focused: Option<TabId>,
    pub closed: HashSet<TabId>,
    pub next_tab_id: u64,
    pub next_content_id: u64,
}

pub fn restore(snapshot: &SessionSnapshot) -> Option<Restored> {
    if snapshot.version != VERSION || snapshot.workspaces.is_empty() {
        return None;
    }
    let mut set = WorkspaceSet::default();
    let mut closed = HashSet::new();
    let mut max_tab = 0_u64;

    for (index, workspace) in snapshot.workspaces.iter().enumerate() {
        let name = if workspace.name.trim().is_empty() {
            format!("Workspace {}", index + 1)
        } else {
            workspace.name.clone()
        };
        let id = set.create(name).ok()?;
        if let Some(restored) = set.get_mut(id) {
            restored.preferred_browser = workspace.browser.map(|browser| match browser {
                BrowserSnapshot::Firefox => BrowserKind::Firefox,
                BrowserSnapshot::Chromium => BrowserKind::Chromium,
            });
            restored.environment =
                workspace
                    .environment
                    .as_ref()
                    .map(|environment| EnvironmentRef {
                        path: environment.path.clone(),
                        name: environment.name.clone(),
                    });
        }
        let browser = &mut set.get_mut(id)?.browser;
        for tab in &workspace.tabs {
            max_tab = max_tab.max(tab.id);
            let tab_id = TabId(tab.id);
            let target = match tab.kind {
                TabKind::Internal => ContentTarget::InternalPage {
                    url: tab.url.clone(),
                },
                TabKind::Browser => {
                    closed.insert(tab_id);
                    ContentTarget::ExternalBrowser {
                        launch_request_id: LaunchRequestId(tab.launch.unwrap_or(0)),
                        runtime_instance_id: RuntimeInstanceId(0),
                        session_id: None,
                        window_id: None,
                        surface_id: None,
                        url: tab.url.clone(),
                        browser: tab.browser.map(|browser| match browser {
                            BrowserSnapshot::Firefox => BrowserKind::Firefox,
                            BrowserSnapshot::Chromium => BrowserKind::Chromium,
                        }),
                        host_command: if tab.command.is_empty() {
                            None
                        } else {
                            Some(tab.command.clone())
                        },
                        environment_app: tab.environment_app.clone(),
                    }
                }
                TabKind::Terminal => {
                    // Terminals respawn on restart with the same command; the
                    // shell (not the session file) decides which ones to
                    // relaunch by skipping tabs in `closed`.
                    ContentTarget::Terminal {
                        command: if tab.command.is_empty() {
                            vec!["sh".to_owned()]
                        } else {
                            tab.command.clone()
                        },
                    }
                }
                TabKind::RemoteTerminal => {
                    let (environment, application) = tab
                        .environment_app
                        .clone()
                        .unwrap_or_else(|| (String::new(), "remote".to_owned()));
                    ContentTarget::RemoteTerminal {
                        environment,
                        application,
                    }
                }
            };
            let _ = browser.add_tab(Tab {
                id: tab_id,
                content_id: ContentId(tab.id),
                title: tab.title.clone(),
                target,
            });
        }
        if let Some(layout) = &workspace.layout {
            let known: HashSet<TabId> = browser.tabs().map(|tab| tab.id).collect();
            if let Some(layout) = layout.to_layout(&known) {
                let _ = browser.set_layout(layout);
            }
        }
    }

    let active = snapshot
        .active
        .and_then(|index| set.iter().nth(index).map(|workspace| workspace.id));
    if let Some(active) = active {
        let _ = set.switch(active);
    }

    let focused = snapshot
        .focused
        .map(TabId)
        .filter(|tab| {
            set.active()
                .is_some_and(|workspace| workspace.browser.tab(*tab).is_some())
        })
        .or_else(|| {
            set.active()
                .and_then(|workspace| workspace.browser.layout())
                .and_then(|layout| layout.leaves().first().copied())
        });

    Some(Restored {
        workspaces: set,
        focused,
        closed,
        next_tab_id: snapshot.next_tab_id.max(max_tab + 1),
        next_content_id: snapshot.next_content_id.max(max_tab + 1),
    })
}

pub fn path() -> PathBuf {
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(config).join("velink/session.json");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config/velink/session.json");
    }
    std::env::temp_dir().join("velink-session.json")
}

pub fn load(path: &Path) -> Option<SessionSnapshot> {
    let text = std::fs::read_to_string(path).ok()?;
    let snapshot: SessionSnapshot = serde_json::from_str(&text).ok()?;
    (snapshot.version == VERSION).then_some(snapshot)
}

pub fn save(path: &Path, json: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, json)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use velink_core::{ManagedWindowId, SurfaceId};

    fn sample() -> WorkspaceSet {
        let mut set = WorkspaceSet::with_default();
        let active = set.active_id().unwrap();
        {
            let workspace = set.get_mut(active).unwrap();
            workspace.name = "Work".into();
            workspace.preferred_browser = Some(BrowserKind::Chromium);
            workspace
                .browser
                .add_tab(Tab {
                    id: TabId(1),
                    content_id: ContentId(1),
                    title: "New Tab".into(),
                    target: ContentTarget::InternalPage {
                        url: "velink://start".into(),
                    },
                })
                .unwrap();
            workspace
                .browser
                .add_tab(Tab {
                    id: TabId(2),
                    content_id: ContentId(2),
                    title: "example.com".into(),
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
            workspace
                .browser
                .split_tab(TabId(1), TabId(2), SplitAxis::Horizontal, 0.4)
                .unwrap();
        }
        let _ = set.create("Second").unwrap();
        let _ = set.switch(active);
        set
    }

    #[test]
    fn terminal_tabs_round_trip_with_their_command() {
        let mut set = WorkspaceSet::with_default();
        set.active_mut()
            .unwrap()
            .browser
            .add_tab(Tab {
                id: TabId(9),
                content_id: ContentId(9),
                title: "Terminal".into(),
                target: ContentTarget::Terminal {
                    command: vec!["fish".into(), "-l".into()],
                },
            })
            .unwrap();
        let snapshot = snapshot(&set, Some(TabId(9)), 10, 10);
        let json = serde_json::to_string(&snapshot).unwrap();
        let decoded: SessionSnapshot = serde_json::from_str(&json).unwrap();
        let restored = restore(&decoded).unwrap();
        let tab = restored
            .workspaces
            .active()
            .unwrap()
            .browser
            .tab(TabId(9))
            .unwrap();
        assert!(matches!(
            &tab.target,
            ContentTarget::Terminal { command }
            if command == &vec!["fish".to_owned(), "-l".to_owned()]
        ));
    }

    #[test]
    fn remote_terminal_tabs_round_trip_with_their_environment() {
        let mut set = WorkspaceSet::with_default();
        set.active_mut()
            .unwrap()
            .browser
            .add_tab(Tab {
                id: TabId(11),
                content_id: ContentId(11),
                title: "remote-job".into(),
                target: ContentTarget::RemoteTerminal {
                    environment: "/tmp/env".into(),
                    application: "remote-job".into(),
                },
            })
            .unwrap();
        let snapshot = snapshot(&set, Some(TabId(11)), 12, 12);
        let json = serde_json::to_string(&snapshot).unwrap();
        let decoded: SessionSnapshot = serde_json::from_str(&json).unwrap();
        let restored = restore(&decoded).unwrap();
        let tab = restored
            .workspaces
            .active()
            .unwrap()
            .browser
            .tab(TabId(11))
            .unwrap();
        // The runtime and its token are never persisted; only the pair used
        // to resolve them again.
        assert!(matches!(
            &tab.target,
            ContentTarget::RemoteTerminal { environment, application }
            if environment == "/tmp/env" && application == "remote-job"
        ));
    }

    #[test]
    fn environment_app_tabs_round_trip() {
        let mut set = sample();
        let workspace = set.active_mut().unwrap();
        workspace
            .browser
            .add_tab(Tab {
                id: TabId(10),
                content_id: ContentId(10),
                title: "editor: starting".into(),
                target: ContentTarget::ExternalBrowser {
                    launch_request_id: LaunchRequestId(4),
                    runtime_instance_id: RuntimeInstanceId(1),
                    session_id: None,
                    window_id: None,
                    surface_id: None,
                    url: "velink://env/editor".into(),
                    browser: None,
                    host_command: None,
                    environment_app: Some(("/tmp/env".into(), "editor".into())),
                },
            })
            .unwrap();
        let snapshot = snapshot(&set, None, 11, 11);
        let restored = restore(&snapshot).unwrap();
        assert!(restored.closed.contains(&TabId(10)));
        let tab = restored
            .workspaces
            .active()
            .unwrap()
            .browser
            .tab(TabId(10))
            .unwrap();
        assert!(matches!(
            &tab.target,
            ContentTarget::ExternalBrowser {
                environment_app: Some((environment, application)),
                ..
            } if environment == "/tmp/env" && application == "editor"
        ));
    }

    #[test]
    fn workspace_environment_round_trips() {
        let mut set = sample();
        set.active_mut().unwrap().environment = Some(EnvironmentRef {
            path: "/tmp/env".to_owned(),
            name: "development".to_owned(),
        });
        let snapshot = snapshot(&set, None, 5, 6);
        let restored = restore(&snapshot).unwrap();
        let environment = restored
            .workspaces
            .active()
            .unwrap()
            .environment
            .as_ref()
            .unwrap();
        assert_eq!(environment.path, "/tmp/env");
        assert_eq!(environment.name, "development");
    }

    #[test]
    fn host_app_commands_round_trip_and_restore_closed() {
        let mut set = sample();
        let workspace = set.active_mut().unwrap();
        workspace
            .browser
            .add_tab(Tab {
                id: TabId(9),
                content_id: ContentId(9),
                title: "gtk4-demo: starting".into(),
                target: ContentTarget::ExternalBrowser {
                    launch_request_id: LaunchRequestId(3),
                    runtime_instance_id: RuntimeInstanceId(1),
                    session_id: None,
                    window_id: None,
                    surface_id: None,
                    url: "velink://app/gtk4-demo".into(),
                    browser: None,
                    host_command: Some(vec!["gtk4-demo".to_owned(), "--title=Demo".to_owned()]),
                    environment_app: None,
                },
            })
            .unwrap();
        let snapshot = snapshot(&set, None, 10, 10);
        let host = snapshot.workspaces[0]
            .tabs
            .iter()
            .find(|tab| tab.id == 9)
            .unwrap();
        assert_eq!(host.kind, TabKind::Browser);
        assert_eq!(host.command, vec!["gtk4-demo", "--title=Demo"]);

        let restored = restore(&snapshot).unwrap();
        assert!(restored.closed.contains(&TabId(9)));
        let tab = restored
            .workspaces
            .active()
            .unwrap()
            .browser
            .tab(TabId(9))
            .unwrap();
        assert!(matches!(
            &tab.target,
            ContentTarget::ExternalBrowser {
                host_command: Some(command),
                browser: None,
                ..
            } if command == &vec!["gtk4-demo".to_owned(), "--title=Demo".to_owned()]
        ));
    }

    #[test]
    fn snapshot_round_trips_through_json() {
        let set = sample();
        let snapshot = snapshot(&set, Some(TabId(2)), 5, 6);
        let json = serde_json::to_string(&snapshot).unwrap();
        let decoded: SessionSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn restore_rebuilds_tabs_and_layout() {
        let set = sample();
        let snapshot = snapshot(&set, Some(TabId(2)), 5, 6);
        let restored = restore(&snapshot).unwrap();
        assert_eq!(restored.workspaces.len(), 2);
        assert_eq!(restored.focused, Some(TabId(2)));
        assert!(restored.closed.contains(&TabId(2)));
        let workspace = restored.workspaces.active().unwrap();
        assert_eq!(workspace.name, "Work");
        assert_eq!(workspace.preferred_browser, Some(BrowserKind::Chromium));
        assert_eq!(workspace.browser.tabs().count(), 2);
        assert_eq!(
            workspace.browser.layout(),
            Some(&LayoutNode::Split {
                axis: SplitAxis::Horizontal,
                ratio: 0.4,
                first: Box::new(LayoutNode::Leaf { tab_id: TabId(1) }),
                second: Box::new(LayoutNode::Leaf { tab_id: TabId(2) }),
            })
        );
        assert_eq!(restored.next_tab_id, 5);
        assert_eq!(restored.next_content_id, 6);
        let tab = workspace.browser.tab(TabId(2)).unwrap();
        match &tab.target {
            ContentTarget::ExternalBrowser { browser, .. } => {
                assert_eq!(*browser, Some(BrowserKind::Firefox));
            }
            _ => panic!("expected an external browser tab"),
        }
    }

    #[test]
    fn unknown_versions_are_rejected() {
        let mut snapshot = snapshot(&sample(), None, 5, 6);
        snapshot.version = 99;
        assert!(restore(&snapshot).is_none());
    }

    #[test]
    fn invalid_layouts_fall_back_to_the_first_tab() {
        let mut snapshot = snapshot(&sample(), None, 5, 6);
        snapshot.workspaces[0].layout = Some(LayoutSnapshot::Split {
            axis: AxisSnapshot::Vertical,
            ratio: 0.5,
            first: Box::new(LayoutSnapshot::Leaf { tab: 999 }),
            second: Box::new(LayoutSnapshot::Leaf { tab: 1 }),
        });
        let restored = restore(&snapshot).unwrap();
        let layout = restored.workspaces.active().unwrap().browser.layout();
        assert!(layout.is_some());
        assert!(!layout.unwrap().contains(TabId(999)));
    }

    #[test]
    fn empty_workspace_names_get_a_default() {
        let mut snapshot = snapshot(&sample(), None, 5, 6);
        snapshot.workspaces[0].name = "   ".into();
        let restored = restore(&snapshot).unwrap();
        assert_eq!(
            restored.workspaces.iter().next().unwrap().name,
            "Workspace 1"
        );
    }

    #[test]
    fn save_and_load_round_trip_through_a_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.json");
        let snapshot = snapshot(&sample(), Some(TabId(2)), 5, 6);
        let json = serde_json::to_string(&snapshot).unwrap();
        save(&path, &json).unwrap();
        assert_eq!(load(&path), Some(snapshot));
    }

    #[test]
    fn corrupt_files_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(load(&path).is_none());
    }
}
