mod app;
mod audit;
mod bookmarks;
mod browser;
mod commands;
mod history;
mod keymap;
mod layout;
mod navigation;
mod session;
mod settings;
mod shortcuts;
mod theme;
mod typing;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([720.0, 480.0])
            .with_title("Velink"),
        ..Default::default()
    };
    eframe::run_native(
        "Velink",
        options,
        Box::new(|cc| Ok(Box::new(app::Shell::new(cc)))),
    )
}
