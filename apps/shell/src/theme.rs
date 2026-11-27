//! Runtime color palette.

use std::sync::{OnceLock, RwLock};

use eframe::egui::Color32;

use crate::settings::Theme;

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: Color32,
    pub page_bg: Color32,
    pub panel: Color32,
    pub chrome_bg: Color32,
    pub tab_active: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub danger: Color32,
}

impl Palette {
    pub const DARK: Self = Self {
        bg: Color32::from_rgb(15, 17, 23),
        page_bg: Color32::from_rgb(18, 20, 27),
        panel: Color32::from_rgb(25, 27, 36),
        chrome_bg: Color32::from_rgb(21, 23, 31),
        tab_active: Color32::from_rgb(41, 44, 58),
        text: Color32::from_rgb(226, 230, 240),
        dim: Color32::from_rgb(152, 158, 176),
        faint: Color32::from_rgb(98, 104, 122),
        accent: Color32::from_rgb(122, 162, 247),
        danger: Color32::from_rgb(247, 118, 142),
    };

    pub const LIGHT: Self = Self {
        bg: Color32::from_rgb(242, 243, 246),
        page_bg: Color32::from_rgb(255, 255, 255),
        panel: Color32::from_rgb(255, 255, 255),
        chrome_bg: Color32::from_rgb(232, 234, 239),
        tab_active: Color32::from_rgb(211, 216, 226),
        text: Color32::from_rgb(28, 31, 38),
        dim: Color32::from_rgb(91, 98, 112),
        faint: Color32::from_rgb(140, 147, 160),
        accent: Color32::from_rgb(47, 111, 218),
        danger: Color32::from_rgb(192, 57, 43),
    };
}

static PALETTE: OnceLock<RwLock<Palette>> = OnceLock::new();

fn cell() -> &'static RwLock<Palette> {
    PALETTE.get_or_init(|| RwLock::new(Palette::DARK))
}

pub fn set(theme: Theme) {
    if let Ok(mut palette) = cell().write() {
        *palette = palette_for(theme);
    }
}

pub fn palette_for(theme: Theme) -> Palette {
    match theme {
        Theme::Dark => Palette::DARK,
        Theme::Light => Palette::LIGHT,
    }
}

pub fn palette() -> Palette {
    cell()
        .read()
        .map(|palette| *palette)
        .unwrap_or(Palette::DARK)
}

pub fn bg() -> Color32 {
    palette().bg
}
pub fn page_bg() -> Color32 {
    palette().page_bg
}
pub fn panel() -> Color32 {
    palette().panel
}
pub fn chrome_bg() -> Color32 {
    palette().chrome_bg
}
pub fn tab_active() -> Color32 {
    palette().tab_active
}
pub fn text() -> Color32 {
    palette().text
}
pub fn dim() -> Color32 {
    palette().dim
}
pub fn faint() -> Color32 {
    palette().faint
}
pub fn accent() -> Color32 {
    palette().accent
}
pub fn danger() -> Color32 {
    palette().danger
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palettes_differ() {
        assert_ne!(Palette::DARK.bg, Palette::LIGHT.bg);
        assert_ne!(Palette::DARK.text, Palette::LIGHT.text);
    }
}
