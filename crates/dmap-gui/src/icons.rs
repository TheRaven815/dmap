//! Crisp vector icon system (backed by `egui-phosphor` Regular + Fill) and native OS font
//! configuration tuned for pixel-accurate vertical alignment with `Segoe UI`.

use std::sync::Arc;

use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId, FontTweak, RichText, TextStyle};
use egui_phosphor::regular as ph;

/// Named font family for filled Phosphor icons (`Phosphor-Fill.ttf`).
pub const PHOSPHOR_FILL_FAMILY: &str = "phosphor_fill";

// --- Toolbar & navigation icons ---
pub const PLAY: &str = ph::PLAY;
pub const STOP: &str = ph::STOP;
pub const REFRESH: &str = ph::ARROWS_CLOCKWISE;
pub const FOLDER: &str = ph::FOLDER;
pub const FOLDER_OPEN: &str = ph::FOLDER_OPEN;
pub const FILE: &str = ph::FILE;
pub const FILE_CSV: &str = ph::FILE_CSV;
pub const FILE_CODE: &str = ph::FILE_CODE;
pub const FLOPPY_DISK: &str = ph::FLOPPY_DISK;
pub const GIT_DIFF: &str = ph::GIT_DIFF;
pub const FILTER: &str = ph::FUNNEL;
pub const SETTINGS: &str = ph::GEAR_SIX;
pub const SLIDERS: &str = ph::SLIDERS_HORIZONTAL;
pub const SEARCH: &str = ph::MAGNIFYING_GLASS;
pub const ZOOM_IN: &str = ph::MAGNIFYING_GLASS_PLUS;
pub const ARROW_UP: &str = ph::ARROW_U_LEFT_UP;
pub const ARROW_RIGHT: &str = ph::ARROW_RIGHT;

// --- View / tab / panel icons ---
pub const TREE: &str = ph::TREE_STRUCTURE;
pub const TOP_FILES: &str = ph::LIST_NUMBERS;
pub const EXTENSIONS: &str = ph::CHART_PIE_SLICE;
pub const TREEMAP: &str = ph::SQUARES_FOUR;
pub const DRIVE: &str = ph::HARD_DRIVE;

// --- Directional carets & close ---
pub const DROPDOWN: &str = ph::CARET_DOWN;
pub const SORT_DESC: &str = ph::CARET_DOWN;
pub const SORT_ASC: &str = ph::CARET_UP;
pub const BREADCRUMB: &str = ph::CARET_RIGHT;
pub const CLOSE: &str = ph::X;

// --- Theme icons ---
pub const THEME_SYSTEM: &str = ph::CIRCLE_HALF;
pub const THEME_DARK: &str = ph::SUN;
pub const THEME_LIGHT: &str = ph::MOON;
pub const MONITOR: &str = ph::MONITOR;
pub const SUN: &str = ph::SUN;
pub const MOON: &str = ph::MOON;

// --- Settings & preferences icons ---
pub const PROHIBIT: &str = ph::PROHIBIT;
pub const PLUS: &str = ph::PLUS;
pub const KEYBOARD: &str = ph::KEYBOARD;
pub const RESET: &str = ph::ARROW_COUNTER_CLOCKWISE;
pub const CHECK_SIMPLE: &str = ph::CHECK;

// --- Status & file-ops icons ---
pub const WARNING: &str = ph::WARNING;
pub const SHIELD: &str = ph::SHIELD;
pub const SHIELD_CHECK: &str = ph::SHIELD_CHECK;
pub const LIGHTNING: &str = ph::LIGHTNING;
pub const CHECK: &str = ph::CHECK_CIRCLE;
pub const INFO: &str = ph::INFO;
pub const COPY: &str = ph::COPY;
pub const TERMINAL: &str = ph::TERMINAL_WINDOW;
pub const TRASH: &str = ph::TRASH;

/// Returns a `RichText` for a crisp Regular Phosphor icon at `size`.
#[inline]
pub fn regular(glyph: &'static str, size: f32) -> RichText {
    RichText::new(glyph).size(size)
}

/// Returns a tinted `RichText` for a Regular Phosphor icon at `size`.
#[inline]
pub fn tinted(glyph: &'static str, size: f32, color: Color32) -> RichText {
    RichText::new(glyph).size(size).color(color)
}

/// Returns a `RichText` for a solid **Fill** Phosphor icon at `size`.
#[inline]
pub fn fill(glyph: &'static str, size: f32) -> RichText {
    RichText::new(glyph).font(FontId::new(
        size,
        FontFamily::Name(PHOSPHOR_FILL_FAMILY.into()),
    ))
}

/// Returns a tinted `RichText` for a solid **Fill** Phosphor icon at `size`.
#[inline]
pub fn tinted_fill(glyph: &'static str, size: f32, color: Color32) -> RichText {
    fill(glyph, size).color(color)
}

/// Installs crisp OS UI/monospace fonts (on Windows: `Segoe UI` + `Cascadia Mono` / `Consolas`)
/// together with calibrated `Phosphor` Regular & Fill vector icon fonts.
pub fn configure_fonts_and_styles(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    #[cfg(windows)]
    install_windows_system_fonts(&mut fonts);

    // Calibrated for Segoe UI metrics (Baseline 1.079, CapsHeight 0.700 vs Phosphor Baseline 0.9375):
    // `y_offset_factor: 0.02` places icons dead-center on the optical midline of mixed-case UI text
    // (avoiding the downward sag caused by egui-phosphor's default 0.10 Ubuntu-Light offset).
    let icon_tweak = FontTweak {
        scale: 1.06,
        y_offset_factor: 0.02,
        ..Default::default()
    };

    // 1. Phosphor Regular (fallback for Proportional & Monospace so glyphs work anywhere in text)
    let reg_data =
        FontData::from_static(egui_phosphor::Variant::Regular.font_bytes()).tweak(icon_tweak.clone());
    fonts.font_data.insert("phosphor".to_owned(), Arc::new(reg_data));
    if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
        let idx = prop.len().min(1);
        prop.insert(idx, "phosphor".to_owned());
    }
    if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
        let idx = mono.len().min(1);
        mono.insert(idx, "phosphor".to_owned());
    }

    // 2. Phosphor Fill (dedicated named family for high-impact solid icons: Play, Stop, Shield, etc.)
    let fill_data = FontData::from_static(egui_phosphor::Variant::Fill.font_bytes()).tweak(icon_tweak);
    fonts
        .font_data
        .insert(PHOSPHOR_FILL_FAMILY.to_owned(), Arc::new(fill_data));
    let mut fill_keys = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    fill_keys.retain(|k| k != "phosphor");
    let fill_idx = fill_keys.len().min(1);
    fill_keys.insert(fill_idx, PHOSPHOR_FILL_FAMILY.to_owned());
    fonts
        .families
        .insert(FontFamily::Name(PHOSPHOR_FILL_FAMILY.into()), fill_keys);

    ctx.set_fonts(fonts);

    // Crisp integer point sizes and uniform control spacing across the desktop app.
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(TextStyle::Small, FontId::proportional(11.0));
        style.text_styles.insert(TextStyle::Body, FontId::proportional(13.0));
        style.text_styles.insert(TextStyle::Button, FontId::proportional(13.0));
        style.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.0));
        style.text_styles.insert(TextStyle::Heading, FontId::proportional(16.0));
        style.spacing.button_padding = egui::vec2(8.0, 3.0);
        style.spacing.interact_size.y = 24.0;
    });
}

#[cfg(windows)]
fn install_windows_system_fonts(fonts: &mut FontDefinitions) {
    let fonts_dir = std::env::var_os("WINDIR")
        .map(|w| std::path::PathBuf::from(w).join("Fonts"))
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows\Fonts"));

    // Primary UI proportional font: Segoe UI Regular (full Turkish glyph coverage & crisp strokes).
    if let Ok(bytes) = std::fs::read(fonts_dir.join("segoeui.ttf")) {
        fonts
            .font_data
            .insert("segoe_ui".to_owned(), Arc::new(FontData::from_owned(bytes)));
        if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
            prop.insert(0, "segoe_ui".to_owned());
        }
    }

    // Primary tabular monospace font: Cascadia Mono, falling back to Consolas.
    let mono_bytes = std::fs::read(fonts_dir.join("CascadiaMono.ttf"))
        .or_else(|_| std::fs::read(fonts_dir.join("consola.ttf")));
    if let Ok(bytes) = mono_bytes {
        fonts
            .font_data
            .insert("sys_mono".to_owned(), Arc::new(FontData::from_owned(bytes)));
        if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
            mono.insert(0, "sys_mono".to_owned());
        }
    }
}
