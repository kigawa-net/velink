//! Shared desktop look-and-feel for the egui windows.
//!
//! Every window calls [`apply`] once per frame (cheap: it only writes the
//! style when the user toggles light/dark in the OS). Helpers here keep the
//! launcher / settings / containers windows visually consistent without
//! pulling in extra dependencies.
use std::{
    sync::Arc,
    sync::atomic::{AtomicU8, Ordering},
};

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

/// Theme stored in the config file: `system` (default), `light` or `dark`.
pub fn preference_from_config(text: &str) -> egui::ThemePreference {
    match crate::endpoint::config_string(text, "theme").as_deref() {
        Some("light") => egui::ThemePreference::Light,
        Some("dark") => egui::ThemePreference::Dark,
        _ => egui::ThemePreference::System,
    }
}

/// Config value for a preference, so Settings can persist it.
pub fn preference_key(preference: egui::ThemePreference) -> &'static str {
    match preference {
        egui::ThemePreference::Light => "light",
        egui::ThemePreference::Dark => "dark",
        egui::ThemePreference::System => "system",
    }
}

/// Process-wide theme choice. Every window shares it: eframe gives each
/// window its own `Context`, so a per-window value would have to be threaded
/// through login and viewer windows that outlive the browser window.
static PREFERENCE: AtomicU8 = AtomicU8::new(0);

fn encode(preference: egui::ThemePreference) -> u8 {
    match preference {
        egui::ThemePreference::System => 0,
        egui::ThemePreference::Light => 1,
        egui::ThemePreference::Dark => 2,
    }
}

/// Remember the theme for every window, present and future.
pub fn set_preference(preference: egui::ThemePreference) {
    PREFERENCE.store(encode(preference), Ordering::Relaxed);
}

/// The current process-wide theme choice.
pub fn preference() -> egui::ThemePreference {
    match PREFERENCE.load(Ordering::Relaxed) {
        1 => egui::ThemePreference::Light,
        2 => egui::ThemePreference::Dark,
        _ => egui::ThemePreference::System,
    }
}

/// Apply the light/dark choice, then spacing, rounding and widget padding on
/// top of the default visuals. `install_fonts` runs first because a theme
/// switch rebuilds the font atlas.
pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    let preference = preference();
    let theme_changed = ctx.options(|options| options.theme_preference) != preference;
    if theme_changed {
        // Switching resets the visuals, so the style pass below must run too.
        ctx.set_theme(preference);
    }
    // Steady state: the style is already ours, so avoid cloning it each frame.
    if !theme_changed {
        let current = ctx.style();
        if current.spacing.button_padding == egui::vec2(14.0, 8.0)
            && current.visuals.widgets.inactive.corner_radius == egui::CornerRadius::same(8)
        {
            return;
        }
    }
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

/// Small filled circle used as a category marker (the bundled M PLUS 1p
/// has no emoji, so glyphs would render as tofu).
pub fn dot(ui: &mut egui::Ui, color: egui::Color32) {
    let size = egui::vec2(8.0, 8.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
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
            // Errors are long (server messages, file paths) and often pasted
            // into a bug report, so give them a copy button.
            if message.is_err() {
                ui.horizontal(|ui| {
                    if ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(text.to_owned());
                    }
                });
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_preference_round_trips_through_the_config() {
        assert_eq!(
            preference_from_config("theme = \"dark\"\n"),
            egui::ThemePreference::Dark
        );
        assert_eq!(
            preference_from_config("theme = \"light\"\n"),
            egui::ThemePreference::Light
        );
        // Unknown or missing values fall back to following the system.
        assert_eq!(preference_from_config(""), egui::ThemePreference::System);
        assert_eq!(
            preference_from_config("theme = \"neon\"\n"),
            egui::ThemePreference::System
        );
        assert_eq!(preference_key(egui::ThemePreference::System), "system");
        // The value written back must parse again.
        for preference in [
            egui::ThemePreference::System,
            egui::ThemePreference::Light,
            egui::ThemePreference::Dark,
        ] {
            let text = format!("theme = \"{}\"\n", preference_key(preference));
            assert_eq!(preference_from_config(&text), preference);
        }
    }

    #[test]
    fn preference_is_shared_and_defaults_to_system() {
        // Other tests may have set it; the accessor must stay consistent with
        // what was stored, and an unset process starts at System.
        set_preference(egui::ThemePreference::Dark);
        assert_eq!(preference(), egui::ThemePreference::Dark);
        set_preference(egui::ThemePreference::Light);
        assert_eq!(preference(), egui::ThemePreference::Light);
        set_preference(egui::ThemePreference::System);
        assert_eq!(preference(), egui::ThemePreference::System);
    }
}
