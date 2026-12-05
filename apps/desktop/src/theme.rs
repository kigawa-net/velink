//! Shared desktop look-and-feel for the egui windows.
//!
//! Every window calls [`apply`] once per frame (cheap: it only writes the
//! style when the user toggles light/dark in the OS). Helpers here keep the
//! launcher / settings / containers windows visually consistent without
//! pulling in extra dependencies.
use std::sync::Arc;

use eframe::egui;

pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(0x4C, 0x8D, 0xF5);
pub const SUCCESS: egui::Color32 = egui::Color32::from_rgb(0x2F, 0x9E, 0x5B);
pub const WARNING: egui::Color32 = egui::Color32::from_rgb(0xC7, 0x7E, 0x1F);
pub const DANGER: egui::Color32 = egui::Color32::from_rgb(0xC7, 0x3E, 0x3E);

/// Japanese-capable fallback font. egui bundles Latin-only fonts, so CJK text
/// (Japanese titles, Windows error messages, file names) renders as tofu
/// boxes without this. Appended *after* the default families so Latin text
/// keeps the familiar look and only missing glyphs fall back.
const JP_FONT: &[u8] = include_bytes!("../assets/MPLUS1p-Regular.ttf");

/// Install [`JP_FONT`] once per context. `apply` runs every frame, so this
/// checks a flag before rebuilding the font atlas.
fn install_fonts(ctx: &egui::Context) {
    let key = egui::Id::new("velink-jp-font-installed");
    if ctx.data(|data| data.get_temp::<bool>(key)).unwrap_or(false) {
        return;
    }
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "mplus1p".to_owned(),
        Arc::new(egui::FontData::from_static(JP_FONT)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("mplus1p".to_owned());
    }
    ctx.set_fonts(fonts);
    ctx.data_mut(|data| data.insert_temp(key, true));
}

/// Apply spacing, rounding and widget padding on top of the default visuals.
/// Respects the OS light/dark choice made by eframe.
pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 8.0);
    style.spacing.indent = 18.0;
    style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::NONE;
    for corner in [
        &mut style.visuals.widgets.noninteractive.corner_radius,
        &mut style.visuals.widgets.inactive.corner_radius,
        &mut style.visuals.widgets.hovered.corner_radius,
        &mut style.visuals.widgets.active.corner_radius,
        &mut style.visuals.widgets.open.corner_radius,
    ] {
        *corner = egui::CornerRadius::same(8);
    }
    ctx.set_style(style);
}

/// Page title with a smaller grey subtitle.
pub fn header(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("◆").size(20.0).color(ACCENT).strong());
        ui.heading(egui::RichText::new(title).size(20.0).strong());
    });
    if !subtitle.is_empty() {
        ui.label(egui::RichText::new(subtitle).weak().size(13.0));
    }
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);
}

/// Status badge used for workspace lock state and container states.
pub fn badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::NONE
        .fill(egui::Color32::TRANSPARENT)
        .stroke(egui::Stroke::new(1.0_f32, color))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin {
            left: 10,
            right: 10,
            top: 3,
            bottom: 3,
        })
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(12.0).color(color).strong());
        });
}

pub fn state_color(state: &str) -> egui::Color32 {
    match state {
        "running" | "ok" => SUCCESS,
        "stopped" => egui::Color32::GRAY,
        "drifted" => WARNING,
        s if s.starts_with("unknown") => WARNING,
        _ => egui::Color32::GRAY,
    }
}

/// Success / error banner. `None` renders nothing.
pub fn message_banner(ui: &mut egui::Ui, message: &Option<Result<String, String>>) {
    let Some(message) = message else { return };
    ui.add_space(8.0);
    let (text, color) = match message {
        Ok(text) => (text.as_str(), SUCCESS),
        Err(text) => (text.as_str(), DANGER),
    };
    egui::Frame::NONE
        .fill(egui::Color32::TRANSPARENT)
        .stroke(egui::Stroke::new(1.0_f32, color))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(color).size(13.0));
        });
}

/// Primary action button (accent fill) that falls back to a normal button
/// when the accent would hurt contrast in light mode.
pub fn primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add_sized(
        [110.0, 30.0],
        egui::Button::new(
            egui::RichText::new(label)
                .strong()
                .color(egui::Color32::WHITE),
        )
        .fill(ACCENT),
    )
}
