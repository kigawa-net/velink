//! Default launcher window: bare `velink-desktop` opens this instead of
//! demanding an endpoint up front.
use std::{cell::Cell, rc::Rc};

use eframe::egui;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LauncherChoice {
    Remote,
    Containers,
    Settings,
}

struct LauncherWindow {
    choice: Rc<Cell<Option<LauncherChoice>>>,
}

impl eframe::App for LauncherWindow {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("velink");
            ui.add_space(8.0);
            ui.label("What would you like to do?");
            ui.add_space(8.0);
            for (label, choice) in [
                ("Remote desktop", LauncherChoice::Remote),
                ("Containers", LauncherChoice::Containers),
                ("Settings", LauncherChoice::Settings),
            ] {
                if ui
                    .add_sized(
                        egui::vec2(ui.available_width(), 28.0),
                        egui::Button::new(label),
                    )
                    .clicked()
                {
                    self.choice.set(Some(choice));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        });
    }
}

/// Show the launcher and return the choice, or `None` when the window is
/// closed without choosing.
pub fn open() -> Result<Option<LauncherChoice>, String> {
    let choice = Rc::new(Cell::new(None));
    let window = LauncherWindow {
        choice: Rc::clone(&choice),
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([300.0, 250.0])
            .with_min_inner_size([260.0, 220.0])
            .with_resizable(false),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "velink",
        options,
        Box::new(|_| Ok(Box::new(window))),
    )
    .map_err(|error| error.to_string())?;
    Ok(choice.take())
}
