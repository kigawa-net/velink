//! Container platform window: workspace status plus run/stop/logs/lock/apply.
//!
//! This is the desktop edition's standalone access to the Velink container
//! execution platform: no terminal or separate CLI install is required.
//! Long operations run on worker threads; the window polls their results
//! every frame. Environment values are never displayed (EC-12).
use std::{path::PathBuf, sync::mpsc, thread};

use eframe::egui;
use velink_cli::{StatusApp, StatusReport};
use velink_runtime::ContainerRuntime;

use crate::endpoint;

/// One worker job. Results come back as [`Outcome`] on the next frame.
enum Job {
    Refresh,
    Lock,
    Apply,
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
    reproducibility: Option<usize>,
    applications: Vec<AppRow>,
    stray: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct AppRow {
    name: String,
    runtime: String,
    state: String,
    running: Vec<String>,
    is_container: bool,
}

/// Mirror the CLI status states: drifted wins, then container
/// running/stopped/unknown, anything else is ok.
fn summarize(report: &StatusReport) -> StatusSnapshot {
    use velink_env::{LevelState, ReproducibilityLevel};

    fn achieved(levels: &[ReproducibilityLevel]) -> usize {
        levels
            .iter()
            .take_while(|level| level.state == LevelState::Pass)
            .count()
    }
    StatusSnapshot {
        workspace: report.workspace.clone(),
        locked: report.locked,
        reproducibility: report.levels.as_ref().map(|levels| achieved(levels)),
        applications: report
            .applications
            .iter()
            .map(|application| {
                let is_container = application.runtime == "local-container";
                let state = if !application.verified {
                    "drifted".to_owned()
                } else if is_container {
                    if !application.running_known {
                        "unknown (no container CLI)".to_owned()
                    } else if application.running.is_empty() {
                        "stopped".to_owned()
                    } else {
                        "running".to_owned()
                    }
                } else {
                    "ok".to_owned()
                };
                AppRow {
                    name: application.name.clone(),
                    runtime: application.runtime.clone(),
                    state,
                    running: application.running.clone(),
                    is_container,
                }
            })
            .collect(),
        stray: report.stray.clone(),
    }
}

fn spawn_job(dir: PathBuf, job: Job, sender: mpsc::Sender<Outcome>) {
    thread::spawn(move || {
        let outcome = match job {
            Job::Refresh => match velink_cli::collect_status(&dir) {
                Ok(report) => Outcome::Status(Ok(summarize(&report))),
                Err(error) => Outcome::Status(Err(error.to_string())),
            },
            Job::Lock => Outcome::Done(
                "lock".into(),
                velink_cli::lock(&dir)
                    .map(|()| "locked".into())
                    .map_err(|error| error.to_string()),
            ),
            Job::Apply => Outcome::Done(
                "apply".into(),
                velink_cli::apply(&dir, false)
                    .map(|()| "environment is ready".into())
                    .map_err(|error| error.to_string()),
            ),
            Job::Run(application) => {
                let label = format!("run {application}");
                Outcome::Done(
                    label,
                    velink_cli::run(&dir, &application, true, false)
                        .map(|()| format!("started {application}"))
                        .map_err(|error| error.to_string()),
                )
            }
            Job::Stop(application) => {
                let label = format!("stop {application}");
                Outcome::Done(
                    label,
                    velink_cli::stop(&dir, Some(&application), false, false)
                        .map(|()| format!("stopped {application}"))
                        .map_err(|error| error.to_string()),
                )
            }
            Job::Logs(application) => {
                let text = velink_cli::logs_with(
                    &dir,
                    &application,
                    Some(200),
                    &ContainerRuntime::from_env(),
                )
                .map(|entries| {
                    entries
                        .iter()
                        .map(|(name, output)| format!("== {name} ==\n{output}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .map_err(|error| error.to_string());
                Outcome::Logs(application, text)
            }
        };
        let _ = sender.send(outcome);
    });
}

struct ContainersWindow {
    dir: String,
    config: Option<PathBuf>,
    snapshot: Option<StatusSnapshot>,
    log_title: String,
    log_text: String,
    message: Option<Result<String, String>>,
    pending: usize,
    sender: mpsc::Sender<Outcome>,
    receiver: mpsc::Receiver<Outcome>,
}

impl ContainersWindow {
    fn submit(&mut self, job: Job) {
        self.pending += 1;
        spawn_job(PathBuf::from(&self.dir), job, self.sender.clone());
    }

    fn drain(&mut self) {
        while let Ok(outcome) = self.receiver.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            match outcome {
                Outcome::Status(Ok(snapshot)) => {
                    self.snapshot = Some(snapshot);
                    self.message = None;
                    self.save_dir();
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
                            || label == "lock")
                    {
                        self.submit(Job::Refresh);
                    }
                    self.message = Some(result.map(|text| format!("{label}: {text}")));
                }
                Outcome::Logs(application, result) => match result {
                    Ok(text) => {
                        self.log_title = format!("logs: {application}");
                        self.log_text = text;
                        self.message = None;
                    }
                    Err(error) => self.message = Some(Err(error)),
                },
            }
        }
    }

    /// Remember the working directory for the next launch. A failure here
    /// must not hide the status itself.
    fn save_dir(&self) {
        let Some(config) = self.config.as_deref() else {
            return;
        };
        if let Err(error) = endpoint::write_config(config, &[("containers_dir", &self.dir)]) {
            eprintln!(
                "velink: warning: cannot save containers_dir to {}: {error}",
                config.display()
            );
        }
    }
}

impl eframe::App for ContainersWindow {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("velink Containers");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("Workspace");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.dir)
                        .desired_width(ui.available_width() - 170.0),
                );
                let enter =
                    field.has_focus() && ui.input(|state| state.key_pressed(egui::Key::Enter));
                if ui.button("Refresh").clicked() || enter {
                    self.snapshot = None;
                    self.submit(Job::Refresh);
                }
                if ui.button("Lock").clicked() {
                    self.submit(Job::Lock);
                }
                if ui.button("Apply").clicked() {
                    self.submit(Job::Apply);
                }
            });
            if self.pending > 0 {
                ui.label("working…");
            }
            ui.add_space(8.0);
            if let Some(snapshot) = self.snapshot.clone() {
                ui.label(format!(
                    "{} ({})",
                    snapshot.workspace,
                    if snapshot.locked {
                        "locked"
                    } else {
                        "unlocked (run Lock)"
                    }
                ));
                if let Some(level) = snapshot.reproducibility {
                    ui.label(format!("reproducibility: Level {level}"));
                }
                egui::Grid::new("containers_grid")
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        for app in &snapshot.applications {
                            ui.label(&app.name);
                            ui.label(&app.runtime);
                            ui.label(&app.state);
                            if ui.button("Run").clicked() {
                                self.submit(Job::Run(app.name.clone()));
                            }
                            if app.is_container {
                                if ui.button("Stop").clicked() {
                                    self.submit(Job::Stop(app.name.clone()));
                                }
                                if ui.button("Logs").clicked() {
                                    self.submit(Job::Logs(app.name.clone()));
                                }
                            }
                            ui.end_row();
                            for running in &app.running {
                                ui.label("");
                                ui.label(running);
                                ui.end_row();
                            }
                        }
                    });
                if !snapshot.stray.is_empty() {
                    ui.add_space(4.0);
                    ui.label(format!("stray: {}", snapshot.stray.join(", ")));
                }
            } else {
                ui.label("No workspace loaded. Enter the directory and press Refresh.");
            }
            if !self.log_text.is_empty() {
                ui.add_space(8.0);
                ui.label(&self.log_title);
                ui.add(
                    egui::TextEdit::multiline(&mut self.log_text)
                        .desired_width(f32::INFINITY)
                        .desired_rows(12),
                );
            }
            if let Some(message) = &self.message {
                ui.add_space(8.0);
                match message {
                    Ok(text) => ui.label(text),
                    Err(text) => ui.colored_label(ui.visuals().error_fg_color, text),
                };
            }
        });
        if self.pending > 0 {
            ctx.request_repaint();
        }
    }
}

/// Open the container platform window. `initial_dir` wins, then the saved
/// `containers_dir` config value, then the current directory.
pub fn open(config: Option<PathBuf>, initial_dir: Option<String>) -> Result<Option<()>, String> {
    let dir = initial_dir
        .or_else(|| {
            config.as_deref().and_then(|path| {
                endpoint::read_config(path)
                    .ok()
                    .and_then(|text| endpoint::config_string(&text, "containers_dir"))
            })
        })
        .unwrap_or_else(|| ".".to_owned());
    let (sender, receiver) = mpsc::channel();
    let mut window = ContainersWindow {
        dir,
        config,
        snapshot: None,
        log_title: String::new(),
        log_text: String::new(),
        message: None,
        pending: 0,
        sender,
        receiver,
    };
    window.submit(Job::Refresh);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([680.0, 560.0])
            .with_min_inner_size([520.0, 380.0]),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "velink Containers",
        options,
        Box::new(|_| Ok(Box::new(window))),
    )
    .map_err(|error| error.to_string())?;
    Ok(Some(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, runtime: &str, verified: bool, running: Vec<String>, known: bool) -> StatusApp {
        StatusApp {
            name: name.into(),
            runtime: runtime.into(),
            manifest_digest: String::new(),
            image_digest: None,
            verified,
            running,
            running_known: known,
            env: Vec::new(),
            gui: None,
        }
    }

    fn report(apps: Vec<StatusApp>) -> StatusReport {
        StatusReport {
            workspace: "ws".into(),
            locked: true,
            applications: apps,
            stray: Vec::new(),
            levels: None,
        }
    }

    #[test]
    fn summarize_mirrors_cli_status_states() {
        let snapshot = summarize(&report(vec![
            app("editor", "local-container", true, vec!["velink-editor-1 (abc)".into()], true),
            app("idle", "local-container", true, Vec::new(), true),
            app("browser", "local-native", true, Vec::new(), true),
            app("drifted", "local-container", false, Vec::new(), true),
            app("nocli", "local-container", true, Vec::new(), false),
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
        let snapshot = summarize(&velink_cli::collect_status(root).unwrap());
        assert_eq!(snapshot.workspace, "gui");
        assert!(!snapshot.locked);
        assert_eq!(snapshot.applications.len(), 1);
        assert_eq!(snapshot.applications[0].state, "ok");
        velink_cli::lock(root).unwrap();
        let snapshot = summarize(&velink_cli::collect_status(root).unwrap());
        assert!(snapshot.locked);
    }
}
