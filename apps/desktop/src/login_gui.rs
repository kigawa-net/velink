//! Sign-in progress window for `wss://` endpoints.
//!
//! `velink-desktop` closes the browser window and then fetches a Keycloak
//! token. A device login can take minutes (the user has to log in in a
//! browser), and before this module the process showed no window at all in
//! that time, so it looked like the app had quit. This window runs the login
//! on a worker thread, streams the instructions (URL and user code) into the
//! window, and lets the user cancel.
use std::{
    cell::RefCell,
    io::{self, Write},
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    thread,
};

use eframe::egui;

use crate::{
    auth::{self, AuthConfig},
    theme,
};

/// What the sign-in window produced.
pub enum Login {
    /// A usable access token.
    Token(String),
    /// The user closed the window before logging in.
    Cancelled,
    /// The login failed; the message is safe to show.
    Failed(String),
    /// No GUI could be opened; the caller should fall back to the console.
    NoDisplay,
}

struct LoginWindow {
    log: String,
    log_rx: mpsc::Receiver<String>,
    done_rx: mpsc::Receiver<Result<String, String>>,
    outcome: Rc<RefCell<Option<Login>>>,
}

/// Forward `Write` output (auth's console instructions) as channel messages.
struct ChannelWriter(mpsc::Sender<String>);

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.0.send(String::from_utf8_lossy(buf).into_owned());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl LoginWindow {
    /// Start the token request on a worker thread.
    fn start(cfg: AuthConfig, token_path: PathBuf, outcome: Rc<RefCell<Option<Login>>>) -> Self {
        let (log_tx, log_rx) = mpsc::channel::<String>();
        let (done_tx, done_rx) = mpsc::channel::<Result<String, String>>();
        thread::spawn(move || {
            let mut writer = ChannelWriter(log_tx);
            let result = auth::obtain_access_token(&cfg, &token_path, &mut writer);
            let _ = done_tx.send(result);
        });
        Self {
            log: String::new(),
            log_rx,
            done_rx,
            outcome,
        }
    }
}

impl eframe::App for LoginWindow {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        theme::apply(ctx);
        while let Ok(chunk) = self.log_rx.try_recv() {
            self.log.push_str(&chunk);
            if self.log.len() > 16 * 1024 {
                // Keep only the tail; the instructions are short.
                let cut = self.log.len() - 16 * 1024;
                self.log.drain(..cut);
            }
        }
        if let Ok(result) = self.done_rx.try_recv() {
            *self.outcome.borrow_mut() = Some(match result {
                Ok(token) => Login::Token(token),
                Err(error) => Login::Failed(error),
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            theme::header(ui, "Signing in", "velink");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(16.0));
                ui.label(
                    egui::RichText::new("Completing the Keycloak login…")
                        .strong()
                        .size(13.5),
                );
            });
            ui.label(
                egui::RichText::new(
                    "Your browser should open. If it does not, copy the URL and code below.",
                )
                .weak()
                .size(12.0),
            );
            ui.add_space(6.0);
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .max_height(150.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.log)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(6)
                                    .font(egui::TextStyle::Monospace),
                            );
                        });
                });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.log.is_empty(), egui::Button::new("Copy"))
                    .clicked()
                {
                    ui.ctx().copy_text(self.log.clone());
                }
                if ui.button("Cancel").clicked() {
                    *self.outcome.borrow_mut() = Some(Login::Cancelled);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
        ctx.request_repaint();
    }
}

/// Show the sign-in window until the token request finishes or the user
/// cancels. Falls back to [`Login::NoDisplay`] when a window cannot be created
/// (for example a headless terminal), so the caller can use the console.
pub fn obtain(cfg: AuthConfig, token_path: PathBuf) -> Login {
    let outcome: Rc<RefCell<Option<Login>>> = Rc::new(RefCell::new(None));
    let captured = Rc::clone(&outcome);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([480.0, 400.0])
            .with_min_inner_size([400.0, 320.0]),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let started = eframe::run_native(
        "velink — Signing in",
        options,
        Box::new(move |_| {
            Ok(Box::new(LoginWindow::start(
                cfg,
                token_path,
                Rc::clone(&captured),
            )))
        }),
    );
    match started {
        Err(_) => Login::NoDisplay,
        Ok(()) => outcome.borrow_mut().take().unwrap_or(Login::Cancelled),
    }
}
