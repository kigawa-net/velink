//! Velink Shell: tabs, workspaces, split view and the command palette.
//!
//! Phase 1 keeps the shell independent of the runtime adapters. Content is an
//! internal page until the compositor and web engine land; the model, layout
//! and input rules are the parts that later phases plug into.

use std::time::Duration;

use eframe::egui::{
    self, Align2, Button, Color32, CornerRadius, Frame, Id, Key, Label, Margin, Modifiers, Order,
    Rect, RichText, Sense, Stroke, TextEdit, Ui, UiBuilder, ViewportCommand, vec2,
};
use velink_core::{
    ContentId, ContentTarget, SplitAxis, Tab, TabId, Workspace, WorkspaceId, WorkspaceSet,
};

use crate::commands::{self, Action, Palette, PaletteItem, PaletteMode};
use crate::layout;
use crate::navigation::{self, START_URL};

const BG: Color32 = Color32::from_rgb(15, 17, 23);
const PAGE_BG: Color32 = Color32::from_rgb(18, 20, 27);
const PANEL: Color32 = Color32::from_rgb(25, 27, 36);
const CHROME_BG: Color32 = Color32::from_rgb(21, 23, 31);
const TAB_ACTIVE: Color32 = Color32::from_rgb(41, 44, 58);
const TEXT: Color32 = Color32::from_rgb(226, 230, 240);
const DIM: Color32 = Color32::from_rgb(152, 158, 176);
const FAINT: Color32 = Color32::from_rgb(98, 104, 122);
const ACCENT: Color32 = Color32::from_rgb(122, 162, 247);
const DANGER: Color32 = Color32::from_rgb(247, 118, 142);

struct Toast {
    text: String,
    until: f64,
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
}

impl Shell {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_theme(&cc.egui_ctx);
        let mut shell = Self {
            workspaces: WorkspaceSet::with_default(),
            focused: None,
            next_tab_id: 0,
            next_content_id: 0,
            palette: None,
            chrome_open: false,
            chrome_hold_until: 0.0,
            switcher_until: 0.0,
            show_security: false,
            toast: None,
            now: 0.0,
            last_window_title: String::new(),
        };
        shell.open_internal_tab(START_URL);
        shell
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
        match self.workspaces.remove(id) {
            Ok(_) => {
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
        let url = match navigation::normalize(input) {
            Ok(url) => url,
            Err(error) => {
                self.toast(format!("Cannot open: {error}"));
                return;
            }
        };
        let Some(focused) = self.focused else {
            self.open_internal_tab(&url);
            self.toast(format!("Opened {url}"));
            return;
        };
        let browser = &mut self
            .workspaces
            .active_mut()
            .expect("the shell always has an active workspace")
            .browser;
        if let Some(tab) = browser.tab_mut(focused) {
            tab.title = navigation::title_for(&url);
            tab.target = ContentTarget::InternalPage { url: url.clone() };
        }
        self.toast(format!("Requested {url} (web engine not connected)"));
    }

    fn open_palette(&mut self, mode: PaletteMode) {
        self.palette = Some(match mode {
            PaletteMode::Command => Palette::command(),
            PaletteMode::Url => {
                let prefill = self
                    .focused_url()
                    .filter(|url| url != START_URL)
                    .unwrap_or_default();
                Palette::url(prefill)
            }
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
            Action::CloseFocusedTab => {
                if let Some(focused) = self.focused {
                    self.close_tab(focused);
                }
            }
            Action::CloseTab(id) => self.close_tab(id),
            Action::ActivateTab(id) => self.activate_tab(id),
            Action::NextTab => self.cycle_tab(1),
            Action::PreviousTab => self.cycle_tab(-1),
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
            Action::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let palette_open = self.palette.is_some();
        if pressed(ctx, Modifiers::NONE, Key::Escape) {
            if palette_open {
                self.palette = None;
            } else {
                self.chrome_open = false;
            }
            return;
        }
        if pressed(ctx, Modifiers::CTRL, Key::K) {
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

        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        if pressed(ctx, ctrl_shift, Key::N) {
            self.new_workspace();
        } else if pressed(ctx, ctrl_shift, Key::D) {
            self.split(SplitAxis::Vertical);
        } else if pressed(ctx, ctrl_shift, Key::S) {
            self.show_security = !self.show_security;
        } else if pressed(ctx, ctrl_shift, Key::Tab) {
            self.cycle_tab(-1);
        } else if pressed(ctx, Modifiers::CTRL, Key::T) {
            self.open_internal_tab(START_URL);
            self.chrome_hold_until = self.now + 1.2;
        } else if pressed(ctx, Modifiers::CTRL, Key::W) {
            if let Some(focused) = self.focused {
                self.close_tab(focused);
            }
        } else if pressed(ctx, Modifiers::CTRL, Key::L) {
            self.open_palette(PaletteMode::Url);
        } else if pressed(ctx, Modifiers::CTRL, Key::D) {
            self.split(SplitAxis::Horizontal);
        } else if pressed(ctx, Modifiers::CTRL, Key::Tab) {
            self.cycle_tab(1);
        } else if pressed(ctx, Modifiers::CTRL, Key::Q) {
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

    fn panes(&self, area: Rect) -> Vec<(TabId, Rect, String, String)> {
        let Some(layout) = self.active_browser().layout() else {
            return Vec::new();
        };
        layout::panes(layout, area)
            .into_iter()
            .filter_map(|pane| {
                let tab = self.active_browser().tab(pane.tab_id)?;
                Some((
                    pane.tab_id,
                    pane.rect,
                    tab.title.clone(),
                    tab.target.url().unwrap_or_default().to_owned(),
                ))
            })
            .collect()
    }

    fn draw_content(&mut self, ctx: &egui::Context) {
        let area = ctx.screen_rect();
        let panes = self.panes(area);
        let focused = self.focused;
        let mut pending: Option<Action> = None;

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG))
            .show(ctx, |ui| {
                for (tab_id, rect, title, url) in &panes {
                    if rect.width() < 2.0 || rect.height() < 2.0 {
                        continue;
                    }
                    let is_focused = focused == Some(*tab_id);
                    ui.scope_builder(UiBuilder::new().max_rect(*rect), |ui| {
                        ui.set_clip_rect(*rect);
                        draw_page(ui, *rect, title, url, is_focused, &mut pending);
                    });
                }
            });

        if let Some(action) = pending {
            self.execute(action, ctx);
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
            .map(|tab| (tab.id, tab.title.clone(), Some(tab.id) == self.focused))
            .collect();
        let mut pending: Option<Action> = None;

        egui::Area::new(Id::new("velink-chrome"))
            .order(Order::Foreground)
            .fixed_pos(area.left_top())
            .show(ctx, |ui| {
                ui.set_width(area.width());
                Frame::new()
                    .fill(CHROME_BG)
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_min_width((area.width() - 20.0).max(0.0));
                        ui.horizontal(|ui| {
                            ui.menu_button(
                                RichText::new(format!("Workspace: {workspace_name}"))
                                    .size(12.0)
                                    .color(DIM),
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
                                        for (id, title, selected) in &tabs {
                                            let frame = Frame::new()
                                                .fill(if *selected {
                                                    TAB_ACTIVE
                                                } else {
                                                    Color32::TRANSPARENT
                                                })
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::symmetric(8, 3));
                                            frame.show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    if ui
                                                        .add(
                                                            Label::new(
                                                                RichText::new(title)
                                                                    .size(12.0)
                                                                    .color(TEXT),
                                                            )
                                                            .sense(Sense::click()),
                                                        )
                                                        .clicked()
                                                    {
                                                        pending = Some(Action::ActivateTab(*id));
                                                    }
                                                    if ui
                                                        .add(
                                                            Button::new(
                                                                RichText::new("x").size(9.0),
                                                            )
                                                            .frame(false),
                                                        )
                                                        .clicked()
                                                    {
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

        if let Some(action) = pending {
            self.execute(action, ctx);
        }
    }

    fn draw_security(&mut self, ctx: &egui::Context) {
        let Some(url) = self.focused_url() else {
            return;
        };
        let (label, host) = navigation::security_label(&url);
        let expanded = self.show_security;
        let color = match label {
            "VELINK" => ACCENT,
            "NOT SECURE" => DANGER,
            _ => DIM,
        };
        let mut clicked = false;

        egui::Area::new(Id::new("velink-security"))
            .anchor(Align2::RIGHT_BOTTOM, [-14.0, -14.0])
            .order(Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(PANEL)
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
                                    .color(FAINT),
                                );
                                ui.label(
                                    RichText::new("Velink Engine: phase 05 (not connected)")
                                        .size(10.0)
                                        .color(FAINT),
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
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 52, 66)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 7))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&toast.text).size(11.0).color(TEXT));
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
            .map(|tab| (tab.title.clone(), Some(tab.id) == self.focused))
            .collect();
        egui::Area::new(Id::new("velink-switcher"))
            .anchor(Align2::CENTER_TOP, [0.0, 64.0])
            .order(Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 52, 66)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (title, selected) in &tabs {
                                Frame::new()
                                    .fill(if *selected {
                                        TAB_ACTIVE
                                    } else {
                                        Color32::TRANSPARENT
                                    })
                                    .corner_radius(CornerRadius::same(5))
                                    .inner_margin(Margin::symmetric(7, 3))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(title).size(11.0).color(if *selected {
                                                TEXT
                                            } else {
                                                DIM
                                            }),
                                        );
                                    });
                            }
                        });
                    });
            });
    }

    fn draw_palette(&mut self, ctx: &egui::Context) {
        let mut items = commands::static_items();
        items.extend(commands::dynamic_items(
            self.workspaces.iter().map(|workspace| {
                (
                    workspace.id,
                    workspace.name.clone(),
                    Some(workspace.id) == self.workspaces.active_id(),
                )
            }),
            self.active_browser()
                .tabs_in_order()
                .iter()
                .map(|tab| (tab.id, tab.title.clone(), Some(tab.id) == self.focused)),
        ));
        let Some(palette) = &mut self.palette else {
            return;
        };
        let outcome = draw_palette(ctx, palette, &items);
        if let Some(action) = outcome {
            self.execute(action, ctx);
        }
    }

    fn update_window_title(&mut self, ctx: &egui::Context) {
        let title = self
            .focused_tab()
            .map(|tab| format!("{} - Velink", tab.title))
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
        self.draw_content(ctx);
        self.draw_security(ctx);
        if self.chrome_visible(ctx) {
            self.draw_chrome(ctx);
        }
        self.draw_toast(ctx);
        self.draw_switcher(ctx);
        self.draw_palette(ctx);
        self.update_window_title(ctx);

        if self.toast.is_some()
            || self.now < self.switcher_until
            || self.now < self.chrome_hold_until
        {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}

fn install_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = Color32::from_rgb(12, 14, 19);
    visuals.override_text_color = Some(TEXT);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(33, 36, 48);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(45, 49, 64);
    visuals.widgets.active.bg_fill = Color32::from_rgb(52, 57, 74);
    visuals.selection.bg_fill = ACCENT.gamma_multiply(0.35);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = vec2(6.0, 6.0);
    style.spacing.button_padding = vec2(8.0, 4.0);
    ctx.set_style(style);
}

fn pressed(ctx: &egui::Context, modifiers: Modifiers, key: Key) -> bool {
    ctx.input_mut(|input| input.consume_key(modifiers, key))
}

fn draw_page(
    ui: &mut Ui,
    rect: Rect,
    title: &str,
    url: &str,
    focused: bool,
    pending: &mut Option<Action>,
) {
    ui.painter().rect_filled(rect, CornerRadius::ZERO, PAGE_BG);

    if url == START_URL {
        draw_start_page(ui, rect, pending);
    } else {
        draw_unconnected_page(ui, rect, title, url, pending);
    }

    if focused {
        ui.painter().rect_stroke(
            rect.shrink(0.5),
            CornerRadius::ZERO,
            Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.7)),
            egui::StrokeKind::Inside,
        );
    }
}

fn draw_start_page(ui: &mut Ui, rect: Rect, pending: &mut Option<Action>) {
    ui.add_space((rect.height() * 0.2).min(180.0));
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("Velink").size(44.0).strong().color(TEXT));
        ui.add_space(2.0);
        ui.label(
            RichText::new("Content first. Chrome on demand.")
                .size(12.0)
                .color(DIM),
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
                .color(FAINT),
        );
        ui.label(
            RichText::new("Ctrl+L   Open URL      Ctrl+T   New tab")
                .size(11.0)
                .color(FAINT),
        );
        ui.label(
            RichText::new("Ctrl+D   Split right   Ctrl+Shift+D   Split down")
                .size(11.0)
                .color(FAINT),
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
        ui.label(RichText::new(title).size(28.0).strong().color(TEXT));
        ui.add_space(4.0);
        ui.label(RichText::new(url).size(11.0).color(DIM));
        ui.add_space(18.0);
        Frame::new()
            .fill(Color32::from_rgb(30, 33, 45))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("WEB ENGINE NOT CONNECTED")
                        .size(10.0)
                        .color(ACCENT),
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
            .color(DIM),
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
                .fill(PANEL)
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(58, 63, 82)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 12))
                .show(ui, |ui| {
                    let width = (ctx.screen_rect().width() - 48.0).clamp(360.0, 560.0);
                    ui.set_width(width);
                    let hint = match palette.mode {
                        PaletteMode::Command => "Type a command...",
                        PaletteMode::Url => "Enter a URL or hostname...",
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

                    match palette.mode {
                        PaletteMode::Command => {
                            ui.add_space(6.0);
                            if filtered.is_empty() {
                                ui.label(
                                    RichText::new("No matching command").size(11.0).color(FAINT),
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
                                    .color(FAINT),
                            );
                            if !palette.query.trim().is_empty() {
                                ui.label(
                                    RichText::new(format!(
                                        "Target: {}",
                                        navigation::normalize(&palette.query)
                                            .unwrap_or_else(|error| format!("invalid ({error})"))
                                    ))
                                    .size(10.0)
                                    .color(DIM),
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
        };
    }
    None
}
