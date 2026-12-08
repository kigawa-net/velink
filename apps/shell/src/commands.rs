//! Command palette entries and filtering.
//!
//! Items are rebuilt every frame from the current workspaces and tabs, so the
//! palette never holds stale IDs.

use velink_core::{BrowserKind, SplitAxis, TabId, WorkspaceId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    NewTab,
    NewTerminal,
    CloseFocusedTab,
    CloseTab(TabId),
    ActivateTab(TabId),
    ReopenTab {
        tab: TabId,
        browser: BrowserKind,
    },
    OpenBrowser(BrowserKind),
    OpenPrivateBrowser(BrowserKind),
    OpenKioskBrowser(BrowserKind),
    PromptHostApp,
    OpenHostApp {
        program: String,
        args: Vec<String>,
    },
    RelaunchHostApp(TabId),
    OpenWorkspaceBrowser,
    SetWorkspaceBrowser(Option<BrowserKind>),
    NextTab,
    PreviousTab,
    MoveTabLeft,
    MoveTabRight,
    ReorderTab {
        tab: TabId,
        index: usize,
    },
    MoveTabToWorkspace {
        tab: TabId,
        workspace: WorkspaceId,
    },
    MoveTabToPane {
        tab: TabId,
        target: TabId,
        axis: SplitAxis,
        new_first: bool,
    },
    RestoreClosedTab,
    FocusUrl,
    Navigate(String),
    Split(SplitAxis),
    NewWorkspace,
    SwitchWorkspace(WorkspaceId),
    CloseWorkspace(WorkspaceId),
    NextWorkspace,
    PreviousWorkspace,
    ToggleSecurity,
    ToggleBookmark,
    RenameWorkspacePrompt,
    RenameWorkspace(String),
    OpenSettings,
    AssociateEnvironmentPrompt,
    AssociateEnvironment(String),
    ClearEnvironment,
    LaunchEnvironmentApp {
        environment: String,
        application: String,
    },
    RelaunchEnvironmentApp(TabId),
    ToggleFullscreen,
    ClearHistory,
    ClearBookmarks,
    Suspend,
    Resume,
    Detach,
    Quit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaletteItem {
    pub label: String,
    pub detail: String,
    pub action: Action,
}

impl PaletteItem {
    fn new(label: impl Into<String>, detail: impl Into<String>, action: Action) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            action,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaletteMode {
    Command,
    Url,
    WorkspaceName,
    HostApp,
    EnvironmentPath,
}

#[derive(Clone, Debug)]
pub struct Palette {
    pub mode: PaletteMode,
    pub query: String,
    pub selected: usize,
    pub focus_pending: bool,
}

impl Palette {
    pub fn command() -> Self {
        Self {
            mode: PaletteMode::Command,
            query: String::new(),
            selected: 0,
            focus_pending: true,
        }
    }

    pub fn url(prefill: String) -> Self {
        Self {
            mode: PaletteMode::Url,
            query: prefill,
            selected: 0,
            focus_pending: true,
        }
    }

    pub fn workspace_name(prefill: String) -> Self {
        Self {
            mode: PaletteMode::WorkspaceName,
            query: prefill,
            selected: 0,
            focus_pending: true,
        }
    }

    pub fn host_app() -> Self {
        Self {
            mode: PaletteMode::HostApp,
            query: String::new(),
            selected: 0,
            focus_pending: true,
        }
    }

    pub fn environment_path(prefill: String) -> Self {
        Self {
            mode: PaletteMode::EnvironmentPath,
            query: prefill,
            selected: 0,
            focus_pending: true,
        }
    }
}

/// Static commands. Workspace and tab entries are appended by the shell.
pub fn static_items() -> Vec<PaletteItem> {
    vec![
        PaletteItem::new("New Tab", "Ctrl+T", Action::NewTab),
        PaletteItem::new("New Terminal", "", Action::NewTerminal),
        PaletteItem::new(
            "Open in Firefox",
            "virtual Wayland",
            Action::OpenBrowser(BrowserKind::Firefox),
        ),
        PaletteItem::new(
            "Open in Chromium",
            "virtual Wayland",
            Action::OpenBrowser(BrowserKind::Chromium),
        ),
        PaletteItem::new(
            "Open Private in Firefox",
            "incognito",
            Action::OpenPrivateBrowser(BrowserKind::Firefox),
        ),
        PaletteItem::new(
            "Open Private in Chromium",
            "incognito",
            Action::OpenPrivateBrowser(BrowserKind::Chromium),
        ),
        PaletteItem::new(
            "Open Kiosk in Firefox",
            "chromeless fullscreen",
            Action::OpenKioskBrowser(BrowserKind::Firefox),
        ),
        PaletteItem::new(
            "Open Kiosk in Chromium",
            "chromeless fullscreen",
            Action::OpenKioskBrowser(BrowserKind::Chromium),
        ),
        PaletteItem::new(
            "Open Host App",
            "trusted Wayland GUI",
            Action::PromptHostApp,
        ),
        PaletteItem::new(
            "Open Workspace Browser",
            "uses workspace preference",
            Action::OpenWorkspaceBrowser,
        ),
        PaletteItem::new(
            "Workspace Browser: Firefox",
            "",
            Action::SetWorkspaceBrowser(Some(BrowserKind::Firefox)),
        ),
        PaletteItem::new(
            "Workspace Browser: Chromium",
            "",
            Action::SetWorkspaceBrowser(Some(BrowserKind::Chromium)),
        ),
        PaletteItem::new(
            "Workspace Browser: Automatic",
            "",
            Action::SetWorkspaceBrowser(None),
        ),
        PaletteItem::new("Close Tab", "Ctrl+W", Action::CloseFocusedTab),
        PaletteItem::new(
            "Reopen Closed Tab",
            "Ctrl+Shift+T",
            Action::RestoreClosedTab,
        ),
        PaletteItem::new("Open URL", "Ctrl+L", Action::FocusUrl),
        PaletteItem::new("Next Tab", "Ctrl+Tab", Action::NextTab),
        PaletteItem::new("Previous Tab", "Ctrl+Shift+Tab", Action::PreviousTab),
        PaletteItem::new("Move Tab Left", "Ctrl+Shift+Left", Action::MoveTabLeft),
        PaletteItem::new("Move Tab Right", "Ctrl+Shift+Right", Action::MoveTabRight),
        PaletteItem::new(
            "Split Right",
            "Ctrl+D",
            Action::Split(SplitAxis::Horizontal),
        ),
        PaletteItem::new(
            "Split Down",
            "Ctrl+Shift+D",
            Action::Split(SplitAxis::Vertical),
        ),
        PaletteItem::new("New Workspace", "Ctrl+Shift+N", Action::NewWorkspace),
        PaletteItem::new("Next Workspace", "", Action::NextWorkspace),
        PaletteItem::new("Previous Workspace", "", Action::PreviousWorkspace),
        PaletteItem::new("Security Details", "Ctrl+Shift+S", Action::ToggleSecurity),
        PaletteItem::new("Toggle Bookmark", "Ctrl+Shift+B", Action::ToggleBookmark),
        PaletteItem::new(
            "Rename Workspace",
            "Ctrl+Shift+R",
            Action::RenameWorkspacePrompt,
        ),
        PaletteItem::new("Settings", "Ctrl+,", Action::OpenSettings),
        PaletteItem::new("Toggle Fullscreen", "F11", Action::ToggleFullscreen),
        PaletteItem::new("Clear History", "", Action::ClearHistory),
        PaletteItem::new("Clear Bookmarks", "", Action::ClearBookmarks),
        PaletteItem::new("Suspend Focused App", "pause its process", Action::Suspend),
        PaletteItem::new("Resume Focused App", "continue its process", Action::Resume),
        PaletteItem::new(
            "Detach (Leave Windows Running)",
            "Ctrl+Shift+Q",
            Action::Detach,
        ),
        PaletteItem::new("Quit Velink", "Ctrl+Q", Action::Quit),
    ]
}

/// Environment association entries (WS-07).
pub fn environment_items(current: Option<(&str, &str)>) -> Vec<PaletteItem> {
    let detail = current
        .map(|(name, _)| format!("current: {name}"))
        .unwrap_or_else(|| "none".to_owned());
    vec![
        PaletteItem::new(
            "Associate Environment",
            detail,
            Action::AssociateEnvironmentPrompt,
        ),
        PaletteItem::new(
            "Clear Environment Association",
            "",
            Action::ClearEnvironment,
        ),
    ]
}

/// Applications declared by the workspace's associated environment.
pub fn environment_app_items<'a>(
    environment: &str,
    name: &str,
    applications: impl Iterator<Item = &'a str>,
) -> Vec<PaletteItem> {
    applications
        .map(|application| {
            PaletteItem::new(
                format!("Environment App: {application}"),
                name.to_owned(),
                Action::LaunchEnvironmentApp {
                    environment: environment.to_owned(),
                    application: application.to_owned(),
                },
            )
        })
        .collect()
}

/// Case-insensitive subsequence/word-aware filtering, best matches first.
pub fn filter_items<'a>(items: &'a [PaletteItem], query: &str) -> Vec<&'a PaletteItem> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return items.iter().collect();
    }
    let mut scored: Vec<(u32, usize, &PaletteItem)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let score = score(&item.label, &query)
                .or_else(|| score(&item.detail, &query).map(|s| s + 3))?;
            Some((score, index, item))
        })
        .collect();
    scored.sort_by_key(|(score, index, _)| (*score, *index));
    scored.into_iter().map(|(_, _, item)| item).collect()
}

/// Split a command line into a program and its arguments.
///
/// Surrounding single/double quotes are removed and backslash escapes the
/// next character. Returns `None` for empty input or an unterminated quote.
pub fn split_command(input: &str) -> Option<(String, Vec<String>)> {
    let mut tokens: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(character) = chars.next() {
        match quote {
            Some(delimiter) => {
                if character == delimiter {
                    quote = None;
                } else if character == '\\' && delimiter == '"' {
                    token.push(chars.next()?);
                } else {
                    token.push(character);
                }
            }
            None => match character {
                '\'' | '"' => {
                    quote = Some(character);
                    in_token = true;
                }
                '\\' => {
                    token.push(chars.next()?);
                    in_token = true;
                }
                character if character.is_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut token));
                        in_token = false;
                    }
                }
                character => {
                    token.push(character);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_token {
        tokens.push(token);
    }
    let mut tokens = tokens.into_iter();
    let program = tokens.next()?;
    if program.trim().is_empty() {
        return None;
    }
    Some((program, tokens.collect()))
}

fn score(haystack: &str, query: &str) -> Option<u32> {
    let haystack = haystack.to_lowercase();
    if haystack.starts_with(query) {
        return Some(0);
    }
    if haystack
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && word.starts_with(query))
    {
        return Some(1);
    }
    if haystack.contains(query) {
        return Some(2);
    }
    // Subsequence match for abbreviated queries such as "nt" -> "New Tab".
    let mut chars = haystack.chars();
    for wanted in query.chars() {
        if !chars.any(|candidate| candidate == wanted) {
            return None;
        }
    }
    Some(4)
}

/// Tab and workspace entries for the current shell state.
pub fn dynamic_items(
    workspaces: impl Iterator<Item = (WorkspaceId, String, bool)>,
    tabs: impl Iterator<Item = (TabId, String, bool)>,
) -> Vec<PaletteItem> {
    let mut items = Vec::new();
    for (id, name, active) in workspaces {
        items.push(PaletteItem::new(
            format!("Workspace: {name}"),
            if active { "current" } else { "switch" },
            Action::SwitchWorkspace(id),
        ));
    }
    for (id, title, active) in tabs {
        items.push(PaletteItem::new(
            format!("Tab: {title}"),
            if active { "current" } else { "activate" },
            Action::ActivateTab(id),
        ));
    }
    items
}

/// Entries that move the focused tab into another workspace (WS-09).
/// Workspaces already active are skipped: moving there is a no-op.
pub fn move_tab_items(
    focused: Option<(TabId, String)>,
    workspaces: impl Iterator<Item = (WorkspaceId, String, bool)>,
) -> Vec<PaletteItem> {
    let Some((tab, title)) = focused else {
        return Vec::new();
    };
    workspaces
        .filter(|(_, _, active)| !active)
        .map(|(id, name, _)| {
            PaletteItem::new(
                format!("Move Tab to Workspace: {name}"),
                title.clone(),
                Action::MoveTabToWorkspace { tab, workspace: id },
            )
        })
        .collect()
}

/// History entries, newest first.
pub fn history_items(entries: impl Iterator<Item = (String, String)>) -> Vec<PaletteItem> {
    entries
        .map(|(title, url)| {
            PaletteItem::new(
                format!("History: {title}"),
                url.clone(),
                Action::Navigate(url),
            )
        })
        .collect()
}

/// Bookmark entries, newest first.
pub fn bookmark_items(entries: impl Iterator<Item = (String, String)>) -> Vec<PaletteItem> {
    entries
        .map(|(title, url)| {
            PaletteItem::new(
                format!("Bookmark: {title}"),
                url.clone(),
                Action::Navigate(url),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<PaletteItem> {
        vec![
            PaletteItem::new("New Tab", "Ctrl+T", Action::NewTab),
            PaletteItem::new("New Workspace", "Ctrl+Shift+N", Action::NewWorkspace),
            PaletteItem::new("Split Right", "Ctrl+D", Action::NewTab),
        ]
    }

    #[test]
    fn empty_query_preserves_order() {
        let items = items();
        assert_eq!(filter_items(&items, "").len(), 3);
    }

    #[test]
    fn prefix_matches_rank_before_substring() {
        let items = items();
        let found = filter_items(&items, "new");
        assert_eq!(found[0].label, "New Tab");
        assert_eq!(found[1].label, "New Workspace");
    }

    #[test]
    fn word_and_subsequence_matches_work() {
        let items = items();
        let found = filter_items(&items, "workspace");
        assert_eq!(found[0].label, "New Workspace");
        let found = filter_items(&items, "sr");
        assert_eq!(found[0].label, "Split Right");
    }

    #[test]
    fn unmatched_queries_return_nothing() {
        let items = items();
        assert!(filter_items(&items, "zzz").is_empty());
    }

    #[test]
    fn suspend_and_resume_are_offered_for_the_focused_tab() {
        let items = static_items();
        let suspend = items
            .iter()
            .find(|item| item.action == Action::Suspend)
            .expect("a suspend entry");
        assert_eq!(suspend.label, "Suspend Focused App");
        let resume = items
            .iter()
            .find(|item| item.action == Action::Resume)
            .expect("a resume entry");
        assert_eq!(resume.label, "Resume Focused App");
        // Detach keeps running, suspend freezes: they are different actions.
        assert_ne!(suspend.action, resume.action);
    }

    #[test]
    fn kiosk_entries_are_offered_for_both_browsers() {
        let items = static_items();
        for (browser, label) in [
            (BrowserKind::Firefox, "Open Kiosk in Firefox"),
            (BrowserKind::Chromium, "Open Kiosk in Chromium"),
        ] {
            let found = items
                .iter()
                .find(|item| item.action == Action::OpenKioskBrowser(browser))
                .unwrap_or_else(|| panic!("a kiosk entry for {label}"));
            assert_eq!(found.label, label);
            assert_eq!(found.detail, "chromeless fullscreen");
        }
    }

    #[test]
    fn move_tab_entries_skip_the_active_workspace() {
        let first = WorkspaceId(1);
        let second = WorkspaceId(2);
        let workspaces = vec![
            (first, "Main".to_owned(), true),
            (second, "Dev".to_owned(), false),
        ];
        let items = move_tab_items(Some((TabId(7), "Docs".to_owned())), workspaces.into_iter());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "Move Tab to Workspace: Dev");
        assert_eq!(items[0].detail, "Docs");
        assert_eq!(
            items[0].action,
            Action::MoveTabToWorkspace {
                tab: TabId(7),
                workspace: second,
            }
        );
        // Without a focused tab there is nothing to move.
        let workspaces = vec![
            (first, "Main".to_owned(), true),
            (second, "Dev".to_owned(), false),
        ];
        assert!(move_tab_items(None, workspaces.into_iter()).is_empty());
    }

    #[test]
    fn environment_app_items_carry_the_environment_path() {
        let items = environment_app_items("/tmp/env", "dev", ["editor", "browser"].into_iter());
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "Environment App: editor");
        assert_eq!(items[0].detail, "dev");
        assert_eq!(
            items[0].action,
            Action::LaunchEnvironmentApp {
                environment: "/tmp/env".into(),
                application: "editor".into(),
            }
        );
    }

    #[test]
    fn command_lines_split_on_whitespace_and_quotes() {
        assert_eq!(
            split_command("weston-terminal --font-size=12"),
            Some((
                "weston-terminal".to_owned(),
                vec!["--font-size=12".to_owned()]
            ))
        );
        assert_eq!(
            split_command(r#"gtk4-demo --title "Hello world" 'two words'"#),
            Some((
                "gtk4-demo".to_owned(),
                vec![
                    "--title".to_owned(),
                    "Hello world".to_owned(),
                    "two words".to_owned()
                ]
            ))
        );
        assert_eq!(
            split_command(r#"app "say \"hi\"""#),
            Some(("app".to_owned(), vec![r#"say "hi""#.to_owned()]))
        );
    }

    #[test]
    fn incomplete_command_lines_are_rejected() {
        assert_eq!(split_command("   "), None);
        assert_eq!(split_command("''"), None);
        assert_eq!(split_command("app 'unterminated"), None);
        assert_eq!(split_command("app trailing\\"), None);
    }
}
